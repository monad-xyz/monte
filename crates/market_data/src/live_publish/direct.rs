//! The direct path behind [`BestEffortNatsPublisher`]: envelopes read by
//! strategies on the same host out of shared memory, without the hop through
//! the NATS server.
//!
//! Each subject someone subscribes to has a [`RingWriter`]. The publishing
//! thread writes an envelope there once, however many read it, and at most
//! wakes the server thread, so its cost does not grow with the readers. The
//! server thread wakes the readers, one byte each on their connections.
//!
//! A reader connects to a Unix socket and sends lines:
//!
//! ```text
//! HELLO 1 <name>
//! SUB <subject>       answered by: RING <subject> <file>
//! ```
//!
//! Anything else is answered by `ERR <reason>` and the end of the connection.
//! After that the recorder sends only empty lines, each saying that a ring
//! may hold something new. The connection is what keeps a subscription, so
//! there is nothing to renew, and a recorder that stops ends every one. The
//! reader's side is `live_consume::DirectClient`.
use super::{EnvelopeBody, now_unix_nanos};
use crate::live_ring::RingWriter;
use anyhow::{Context, Result, bail};
use std::{
    collections::HashMap,
    io::{ErrorKind, Read, Write},
    net::Shutdown,
    os::fd::{AsRawFd, RawFd},
    os::unix::{
        fs::{FileTypeExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

/// The protocol's version, which a reader's `HELLO` names.
pub(crate) const PROTOCOL_VERSION: u32 = 1;
/// How much of a subject a reader may fall behind before it loses envelopes.
/// The largest, a minute image of a deep book, is about a megabyte.
const RING_BYTES: u64 = 16 << 20;
/// The longest line a reader may send.
const MAX_LINE_BYTES: usize = 4 << 10;
/// How long to leave a failing `accept`, such as one out of file
/// descriptors, before trying again.
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);
/// What ends the name of every ring file, after the socket's own name.
const RING_SUFFIX: &str = ".ring";

/// Serves envelopes to the readers connected to one Unix socket. Dropping it
/// disconnects them and removes the socket and the rings.
pub(super) struct DirectPublisher {
    path: PathBuf,
    shared: Arc<Shared>,
    /// Wakes the server thread with a byte, and stops it by closing.
    wake: UnixStream,
    server: Option<thread::JoinHandle<()>>,
}

/// What the publishing threads and the server thread share.
#[derive(Default)]
struct Shared {
    subjects: Mutex<Subjects>,
    /// How many subjects have a ring, readable without the lock so a recorder
    /// nobody reads directly pays one load per envelope. Changed only under
    /// the lock.
    count: AtomicUsize,
    /// Whether the server thread has a wake it has not acted on yet.
    woken: AtomicBool,
}

#[derive(Default)]
struct Subjects {
    rings: HashMap<String, Arc<RingWriter>>,
    /// Scratch for an envelope's payload, kept to reuse its allocation.
    payload: Vec<u8>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Subjects> {
        self.subjects.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl DirectPublisher {
    /// The process's publisher at `path`, listening from now on. An on-chain
    /// recorder publishes finalized and proposed blocks through a publisher
    /// each, and both serve the same readers.
    pub(super) fn shared(path: &Path) -> Result<Arc<Self>> {
        static LISTENING: Mutex<Vec<Weak<DirectPublisher>>> = Mutex::new(Vec::new());
        let mut listening = LISTENING.lock().unwrap_or_else(PoisonError::into_inner);
        listening.retain(|publisher| publisher.strong_count() > 0);
        if let Some(publisher) = listening
            .iter()
            .filter_map(Weak::upgrade)
            .find(|publisher| publisher.path == path)
        {
            return Ok(publisher);
        }
        let publisher = Arc::new(Self::listen(path, RING_BYTES)?);
        listening.push(Arc::downgrade(&publisher));
        Ok(publisher)
    }

    pub(super) fn listen(path: &Path, ring_bytes: u64) -> Result<Self> {
        let socket = SocketFile::bind(path)?;
        let (wake, woken) = UnixStream::pair().context("failed to create the wake socket")?;
        wake.set_nonblocking(true)?;
        woken.set_nonblocking(true)?;
        let shared = Arc::new(Shared::default());
        let server = Server {
            socket,
            woken,
            shared: shared.clone(),
            readers: Vec::new(),
            ring_bytes,
            next_ring: 0,
        };
        let server = thread::Builder::new()
            .name("live-direct".to_owned())
            .spawn(move || {
                crate::feed_thread::leave_feed_cpu();
                server.run()
            })
            .context("failed to spawn the direct readers' thread")?;
        Ok(Self {
            path: path.to_owned(),
            shared,
            wake,
            server: Some(server),
        })
    }

    /// Whether anyone reads `subject`.
    pub(super) fn wants(&self, subject: &str) -> bool {
        self.shared.count.load(Ordering::Acquire) > 0
            && self.shared.lock().rings.contains_key(subject)
    }

    /// Write the envelope for `subject`'s readers, if it has any, stamped as
    /// it goes out.
    pub(super) fn publish(&self, subject: &str, body: &EnvelopeBody) {
        if self.shared.count.load(Ordering::Acquire) == 0 {
            return;
        }
        let written = {
            let mut subjects = self.shared.lock();
            let Subjects { rings, payload } = &mut *subjects;
            let Some(ring) = rings.get(subject) else {
                return;
            };
            let stamp = now_unix_nanos();
            payload.clear();
            body.write_payload(stamp, payload);
            ring.write(stamp, payload)
                .then_some(())
                .ok_or(payload.len())
        };
        match written {
            // A server thread already on its way will see this envelope too.
            Ok(()) => {
                if !self.shared.woken.swap(true, Ordering::AcqRel) {
                    let _ = (&self.wake).write(&[0]);
                }
            }
            // Its readers see the gap in `publisher_sequence`.
            Err(bytes) => eprintln!(
                "dropped a {bytes}-byte envelope on {subject}: too long for direct readers"
            ),
        }
    }
}

impl Drop for DirectPublisher {
    fn drop(&mut self) {
        let _ = self.wake.shutdown(Shutdown::Both);
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

/// The listening socket, whose file goes when it does.
struct SocketFile {
    listener: UnixListener,
    path: PathBuf,
    inode: u64,
}

impl SocketFile {
    /// Listen at `path`, for this user only. Replaces the socket and rings a
    /// recorder that crashed left behind, but neither a socket still in use
    /// nor a file that is not one.
    fn bind(path: &Path) -> Result<Self> {
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| path.display().to_string()),
            Ok(found) if !found.file_type().is_socket() => {
                bail!("{} exists and is not a socket", path.display())
            }
            Ok(_) => match UnixStream::connect(path) {
                Ok(_) => bail!("{} is in use by another process", path.display()),
                Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(path)
                        .with_context(|| format!("failed to replace {}", path.display()))?;
                }
                Err(error) => return Err(error).with_context(|| path.display().to_string()),
            },
        }
        let listener = UnixListener::bind(path)
            .with_context(|| format!("failed to listen at {}", path.display()))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let socket = Self {
            listener,
            path: path.to_owned(),
            inode: std::fs::symlink_metadata(path)?.ino(),
        };
        socket.remove_abandoned_rings()?;
        Ok(socket)
    }

    /// Where this socket's ring number `n` goes: beside it, under its name.
    fn ring_path(&self, n: u64) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(format!(".{n}{RING_SUFFIX}"));
        name.into()
    }

    /// Remove `<socket>.<number>.ring` files. The socket is this process's,
    /// so whoever made them is gone.
    fn remove_abandoned_rings(&self) -> Result<()> {
        let (Some(directory), Some(socket)) = (self.path.parent(), self.path.file_name()) else {
            return Ok(());
        };
        let directory = match directory.as_os_str().is_empty() {
            true => Path::new("."),
            false => directory,
        };
        let prefix = format!("{}.", socket.to_string_lossy());
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            let name = entry.file_name();
            let number = name
                .to_str()
                .and_then(|name| name.strip_prefix(&prefix)?.strip_suffix(RING_SUFFIX));
            if number.is_some_and(|number| number.parse::<u64>().is_ok()) {
                std::fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        // Leave a socket that has since replaced this one.
        if std::fs::symlink_metadata(&self.path).is_ok_and(|found| found.ino() == self.inode) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// The server thread: it accepts readers, gives them rings, and wakes them.
struct Server {
    socket: SocketFile,
    woken: UnixStream,
    shared: Arc<Shared>,
    readers: Vec<Reader>,
    ring_bytes: u64,
    next_ring: u64,
}

struct Reader {
    /// As its `HELLO` names it, for logs; empty until then.
    name: String,
    stream: UnixStream,
    /// The start of a line still arriving.
    partial: Vec<u8>,
    subscriptions: Vec<Subscription>,
    /// The connection is over, and this is about to be removed.
    ended: bool,
}

struct Subscription {
    subject: String,
    ring: Arc<RingWriter>,
    /// How far the ring had been written when its reader was last woken.
    woken_at: u64,
}

impl Server {
    fn run(mut self) {
        loop {
            let ready = match self.wait() {
                Ok(ready) => ready,
                Err(error) => {
                    eprintln!("direct market data stopped: {error}");
                    break;
                }
            };
            // Waking readers comes before anything slower.
            if ready[0] != 0 && !self.wake_readers() {
                break;
            }
            let mut ended = false;
            for (index, _) in ready[2..].iter().enumerate().filter(|(_, r)| **r != 0) {
                if let Err(reason) = self.serve(index) {
                    let reader = &mut self.readers[index];
                    eprintln!("direct reader {:?} {reason}", reader.name);
                    // Removed below, so the indices hold until then.
                    reader.ended = true;
                    ended = true;
                }
            }
            if ended {
                self.readers.retain(|reader| !reader.ended);
                self.drop_unread_rings();
            }
            if ready[1] != 0 {
                self.accept();
            }
        }
        self.shared.lock().rings.clear();
        self.shared.count.store(0, Ordering::Release);
    }

    /// Wait until something is ready: the wake, the listener, then each
    /// reader, in that order in the events returned.
    fn wait(&self) -> std::io::Result<Vec<libc::c_short>> {
        let entry = |fd: RawFd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut fds = vec![
            entry(self.woken.as_raw_fd()),
            entry(self.socket.listener.as_raw_fd()),
        ];
        fds.extend(self.readers.iter().map(|r| entry(r.stream.as_raw_fd())));
        // SAFETY: `fds` is a live slice of pollfd for the call.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if rc < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != ErrorKind::Interrupted {
                return Err(error);
            }
            return Ok(vec![0; fds.len()]);
        }
        Ok(fds.iter().map(|fd| fd.revents).collect())
    }

    /// Wake every reader whose rings were written since its last wake. False
    /// once the publisher is gone.
    fn wake_readers(&mut self) -> bool {
        let mut bytes = [0; 64];
        match self.woken.read(&mut bytes) {
            Ok(0) => return false,
            Ok(_) => {}
            Err(error) if is_transient(&error) => {}
            Err(_) => return false,
        }
        // Cleared before looking at the rings: a publisher that writes after
        // the look finds it clear, and wakes this thread again.
        self.shared.woken.swap(false, Ordering::AcqRel);
        for reader in &mut self.readers {
            let mut news = false;
            for subscription in &mut reader.subscriptions {
                let committed = subscription.ring.committed();
                news |= committed != subscription.woken_at;
                subscription.woken_at = committed;
            }
            if news {
                // A full socket already holds wakes it has not read, and a
                // closed one shows when it is next polled.
                let _ = (&reader.stream).write(b"\n");
            }
        }
        true
    }

    fn accept(&mut self) {
        let accepted = self.socket.listener.accept().and_then(|(stream, _)| {
            stream.set_nonblocking(true)?;
            Ok(stream)
        });
        match accepted {
            Ok(stream) => self.readers.push(Reader {
                name: String::new(),
                stream,
                partial: Vec::new(),
                subscriptions: Vec::new(),
                ended: false,
            }),
            Err(error) if is_transient(&error) => {}
            Err(error) => {
                eprintln!("direct reader failed to connect: {error}");
                thread::sleep(ACCEPT_RETRY_DELAY);
            }
        }
    }

    /// Read what reader `index` sent and act on it. An error says why the
    /// connection ends.
    fn serve(&mut self, index: usize) -> Result<(), String> {
        let reader = &mut self.readers[index];
        let mut bytes = [0; 4096];
        match (&reader.stream).read(&mut bytes) {
            Ok(0) => return Err("disconnected".to_owned()),
            Ok(count) => reader.partial.extend_from_slice(&bytes[..count]),
            Err(error) if is_transient(&error) => return Ok(()),
            Err(error) => return Err(format!("lost: {error}")),
        }
        let received = std::mem::take(&mut reader.partial);
        let mut rest = received.as_slice();
        let mut handled = Ok(());
        while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
            let line = String::from_utf8_lossy(&rest[..end]);
            rest = &rest[end + 1..];
            handled = self.handle_line(index, line.trim_end());
            if handled.is_err() {
                break;
            }
        }
        if handled.is_ok() && rest.len() > MAX_LINE_BYTES {
            handled = Err("line too long".to_owned());
        }
        let reader = &mut self.readers[index];
        if let Err(reason) = handled {
            let _ = (&reader.stream).write_all(format!("ERR {reason}\n").as_bytes());
            return Err(format!("refused: {reason}"));
        }
        reader.partial = rest.to_vec();
        Ok(())
    }

    /// Act on one line of the protocol, or say why it is refused.
    fn handle_line(&mut self, index: usize, line: &str) -> Result<(), String> {
        let tokens: Vec<&str> = line.split_ascii_whitespace().collect();
        let reader = &mut self.readers[index];
        match tokens.as_slice() {
            ["HELLO", version, name] => {
                if version.parse() != Ok(PROTOCOL_VERSION) {
                    return Err(format!(
                        "protocol version {version}, this recorder speaks {PROTOCOL_VERSION}: \
                         run both from one build"
                    ));
                }
                reader.name = (*name).to_owned();
                Ok(())
            }
            _ if reader.name.is_empty() => Err("expected HELLO".to_owned()),
            ["SUB", subject] => self.subscribe(index, subject),
            _ => Err("unknown command".to_owned()),
        }
    }

    fn subscribe(&mut self, index: usize, subject: &str) -> Result<(), String> {
        if subject.split('.').any(|token| matches!(token, "*" | ">")) {
            return Err(format!("wildcard {subject}: name each subject"));
        }
        let reader = &self.readers[index];
        if reader.subscriptions.iter().any(|s| s.subject == subject) {
            return Err(format!("{subject} subscribed twice"));
        }
        let existing = self.shared.lock().rings.get(subject).cloned();
        let ring = match existing {
            Some(ring) => ring,
            None => {
                // Made without the lock, which a publisher would wait for.
                let path = self.socket.ring_path(self.next_ring);
                self.next_ring += 1;
                let ring = RingWriter::create(&path, self.ring_bytes)
                    .map(Arc::new)
                    .map_err(|error| format!("{subject}: {error:#}"))?;
                let mut subjects = self.shared.lock();
                subjects.rings.insert(subject.to_owned(), ring.clone());
                self.shared
                    .count
                    .store(subjects.rings.len(), Ordering::Release);
                ring
            }
        };
        let answer = format!("RING {subject} {}\n", ring.path().display());
        let reader = &mut self.readers[index];
        // A reader has room for these: it reads them before anything else.
        (&reader.stream)
            .write_all(answer.as_bytes())
            .map_err(|error| format!("{subject}: {error}"))?;
        eprintln!("direct reader {:?} reads {subject}", reader.name);
        // From the start, so its first wake covers what is already there.
        reader.subscriptions.push(Subscription {
            subject: subject.to_owned(),
            ring,
            woken_at: 0,
        });
        Ok(())
    }

    /// Stop writing the subjects whose last reader has gone.
    fn drop_unread_rings(&mut self) {
        let mut unread = Vec::new();
        let mut subjects = self.shared.lock();
        subjects.rings.retain(|subject, ring| {
            let read = self
                .readers
                .iter()
                .flat_map(|reader| &reader.subscriptions)
                .any(|subscription| subscription.subject == *subject);
            if !read {
                unread.push(ring.clone());
            }
            read
        });
        self.shared
            .count
            .store(subjects.rings.len(), Ordering::Release);
        drop(subjects);
        // Unmapping and removing the files waits until the lock is free.
        drop(unread);
    }
}

fn is_transient(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
}

#[cfg(test)]
#[path = "direct_tests.rs"]
mod tests;

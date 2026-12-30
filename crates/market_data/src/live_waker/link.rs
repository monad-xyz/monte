//! A recorder's connection to the waker.
use super::{PROTOCOL_VERSION, SILENT_AFTER, pass_fd};
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::{
    io::{self, ErrorKind, Read, Write},
    mem::{size_of, zeroed},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, RawFd},
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Between attempts to connect.
const RETRY_EVERY: Duration = Duration::from_secs(1);

/// What the waker says of a reader.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// It wakes the reader for the first `rings` rings it was given.
    Watching { id: u64, rings: usize },
    /// It could not open the next one, and will not wake the reader for that
    /// or any after it.
    Failed { id: u64, reason: String },
}

/// Keeps a connection to the waker at a path, when there is one. No call
/// waits.
pub(crate) struct WakerLink {
    path: PathBuf,
    /// Names this recorder in the waker's log.
    name: String,
    connection: Option<Connection>,
    retry_at: Instant,
    /// Whether being without a waker has been logged.
    reported: bool,
}

struct Connection {
    stream: UnixStream,
    /// The start of a line still arriving.
    partial: Vec<u8>,
    heard_at: Instant,
}

impl WakerLink {
    pub(crate) fn new(path: &Path, name: String) -> Self {
        Self {
            path: path.to_owned(),
            name,
            connection: None,
            retry_at: Instant::now(),
            reported: false,
        }
    }

    pub(crate) fn is_connected(&self) -> bool {
        self.connection.is_some()
    }

    /// The connection's descriptor, or -1, which `poll` skips.
    pub(crate) fn fd(&self) -> RawFd {
        self.connection
            .as_ref()
            .map_or(-1, |connection| connection.stream.as_raw_fd())
    }

    /// When [`Self::tend`] next has something to do, if nothing arrives.
    pub(crate) fn due_at(&self) -> Instant {
        self.connection
            .as_ref()
            .map_or(self.retry_at, |connection| {
                connection.heard_at + SILENT_AFTER
            })
    }

    /// Connect if it is time to, and take the waker's answers. Afterwards
    /// [`Self::is_connected`] says whether there is a waker.
    pub(crate) fn tend(&mut self) -> Vec<Answer> {
        if self.connection.is_none() && Instant::now() >= self.retry_at {
            match self.connect() {
                Ok(connection) => {
                    eprintln!("direct readers' waker found at {}", self.path.display());
                    self.connection = Some(connection);
                    self.reported = false;
                }
                Err(error) => self.lost(&error),
            }
        }
        let Some(connection) = &mut self.connection else {
            return Vec::new();
        };
        match connection.receive() {
            Ok(answers) => answers,
            Err(error) => {
                self.lost(&error);
                Vec::new()
            }
        }
    }

    /// Hand over a reader's `rings`, with its `socket` if these are its first.
    pub(crate) fn watch<'a>(
        &mut self,
        id: u64,
        socket: Option<&UnixStream>,
        rings: impl Iterator<Item = &'a Path>,
    ) {
        let mut lines = match socket {
            Some(_) => format!("READER {id}\n"),
            None => String::new(),
        };
        for ring in rings {
            lines.push_str(&format!("WATCH {id} {}\n", ring.display()));
        }
        self.send(&lines, socket);
    }

    /// Stop waking a reader that has gone.
    pub(crate) fn end(&mut self, id: u64) {
        self.send(&format!("END {id}\n"), None);
    }

    fn send(&mut self, lines: &str, socket: Option<&UnixStream>) {
        let Some(connection) = &self.connection else {
            return;
        };
        if let Err(error) = connection.send(lines, socket) {
            self.lost(&error);
        }
    }

    fn lost(&mut self, error: &anyhow::Error) {
        self.connection = None;
        self.retry_at = Instant::now() + RETRY_EVERY;
        if !self.reported {
            self.reported = true;
            eprintln!(
                "no waker at {}, so this recorder wakes its direct readers itself: {error:#}",
                self.path.display()
            );
        }
    }

    fn connect(&self) -> Result<Connection> {
        let connection = Connection {
            stream: connect_now(&self.path).context("failed to connect")?,
            partial: Vec::new(),
            heard_at: Instant::now(),
        };
        connection.send(&format!("HELLO {PROTOCOL_VERSION} {}\n", self.name), None)?;
        Ok(connection)
    }
}

impl Connection {
    /// Send `lines` whole. A waker so far behind that they don't fit is no use.
    fn send(&self, lines: &str, socket: Option<&UnixStream>) -> Result<()> {
        let sent = match socket {
            Some(socket) => pass_fd::send(&self.stream, lines.as_bytes(), socket.as_fd()),
            None => (&self.stream).write(lines.as_bytes()),
        }
        .context("failed to send")?;
        ensure!(sent == lines.len(), "it does not read what it is sent");
        Ok(())
    }

    fn receive(&mut self) -> Result<Vec<Answer>> {
        let mut bytes = [0; 4096];
        loop {
            match self.stream.read(&mut bytes) {
                Ok(0) => bail!("it closed the connection"),
                Ok(count) => {
                    self.partial.extend_from_slice(&bytes[..count]);
                    self.heard_at = Instant::now();
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error).context("the connection failed"),
            }
            // Before the end of a connection is seen, since a refusal says why.
            if let Some(reason) = String::from_utf8_lossy(&self.partial)
                .lines()
                .find_map(|line| line.strip_prefix("ERR "))
            {
                bail!("it refused: {reason}");
            }
        }
        ensure!(
            self.heard_at.elapsed() < SILENT_AFTER,
            "it has stopped responding"
        );
        let Some(end) = self.partial.iter().rposition(|byte| *byte == b'\n') else {
            return Ok(Vec::new());
        };
        let whole: Vec<u8> = self.partial.drain(..=end).collect();
        String::from_utf8_lossy(&whole)
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| parse(line).ok_or_else(|| anyhow!("unexpected answer {line:?}")))
            .collect()
    }
}

fn parse(line: &str) -> Option<Answer> {
    let mut parts = line.splitn(3, ' ');
    let (command, id, rest) = (parts.next()?, parts.next()?.parse().ok()?, parts.next()?);
    match command {
        "WATCHING" => Some(Answer::Watching {
            id,
            rings: rest.parse().ok()?,
        }),
        "FAILED" => Some(Answer::Failed {
            id,
            reason: rest.to_owned(),
        }),
        _ => None,
    }
}

/// Connect to the socket at `path` without waiting. `UnixStream::connect` would
/// wait for a process that is stopped and has a full queue of connections, and
/// so would every reader of this recorder.
fn connect_now(path: &Path) -> io::Result<UnixStream> {
    // SAFETY: plain system call; the descriptor is checked before use.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a socket just made, which nothing else owns.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    stream.set_nonblocking(true)?;
    // SAFETY: an open descriptor. Failing only leaks it to child processes.
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    // SAFETY: all zeros is a valid `sockaddr_un`.
    let mut address: libc::sockaddr_un = unsafe { zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = path.as_os_str().as_bytes();
    // The zero after the path stays.
    if bytes.len() >= address.sun_path.len() {
        return Err(io::Error::new(ErrorKind::InvalidInput, "path too long"));
    }
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as libc::c_char;
    }
    // SAFETY: a live, initialized address of the length given.
    let connected = unsafe {
        libc::connect(
            fd,
            (&raw const address).cast(),
            size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    match connected {
        0 => Ok(stream),
        _ => Err(io::Error::last_os_error()),
    }
}

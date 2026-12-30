//! The waker by itself, and [`TestWaker`] for the recorder's tests, which cover
//! the two together (`live_publish/direct_tests.rs`).
use super::*;
use std::{
    io::{BufRead, BufReader},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize},
    },
    thread::JoinHandle,
};

/// A waker on a thread of this process.
pub(crate) struct TestWaker {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    readers: Arc<AtomicUsize>,
    thread: Option<JoinHandle<()>>,
}

impl TestWaker {
    pub(crate) fn unstarted() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("waker_{}_{n}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Self {
            path,
            stop: Arc::default(),
            readers: Arc::default(),
            thread: None,
        }
    }

    pub(crate) fn start() -> Self {
        Self::unstarted().restart()
    }

    pub(crate) fn restart(mut self) -> Self {
        let mut waker = Waker::listen(&self.path).unwrap();
        waker.reader_count = self.readers.clone();
        let stop = self.stop.clone();
        stop.store(false, Ordering::Relaxed);
        self.thread = Some(std::thread::spawn(move || waker.run(&stop)));
        self
    }

    pub(crate) fn stop(mut self) -> Self {
        self.join();
        self
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// How many readers it has.
    pub(crate) fn readers(&self) -> usize {
        self.readers.load(Ordering::Relaxed)
    }

    fn join(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

impl Drop for TestWaker {
    fn drop(&mut self) {
        self.join();
    }
}

/// What it does not understand ends the connection, with the reason.
#[test]
fn a_recorder_that_does_not_speak_the_protocol_is_refused() {
    let waker = TestWaker::start();
    for (sent, reason) in [
        ("HELLO 99 okx\n", "speaks version 1"),
        ("WATCH 1 /tmp/x\n", "expected HELLO"),
        ("HELLO 1 okx\nREADER 1\n", "without a socket"),
        ("HELLO 1 okx\nWATCH 1 /tmp/x\n", "no reader 1"),
        ("HELLO 1 okx\nEND x\n", "invalid line"),
        ("HELLO 1 okx\nJUMP 1\n", "unknown command"),
    ] {
        let mut stream = UnixStream::connect(waker.path()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(sent.as_bytes()).unwrap();
        let answer = BufReader::new(stream)
            .lines()
            .map(Result::unwrap)
            .find(|line| !line.is_empty())
            .unwrap();
        assert!(
            answer.starts_with("ERR ") && answer.contains(reason),
            "{sent:?}: {answer}"
        );
    }
}

/// A message with more descriptors than the protocol has leaves none open here
/// but the one that is returned.
#[test]
fn extra_descriptors_are_not_kept() {
    let (to, from) = UnixStream::pair().unwrap();
    let (ours, theirs) = UnixStream::pair().unwrap();
    pass_fd::send_twice(&to, b"x", &theirs).unwrap();
    let (count, socket) = pass_fd::receive(&from, &mut [0; 4]).unwrap();
    assert_eq!(count, 1);
    assert!(socket.is_some());
    drop((socket, theirs));
    // Closed at the other end only if no copy is left.
    ours.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    assert_eq!(std::io::Read::read(&mut &ours, &mut [0; 1]).unwrap(), 0);
}

/// Sockets arrive with the lines they were sent with, however those are read.
#[test]
fn sockets_keep_their_order() {
    let (to, from) = UnixStream::pair().unwrap();
    let pairs = [(); 3].map(|()| UnixStream::pair().unwrap());
    for (n, (_, theirs)) in pairs.iter().enumerate() {
        use std::os::fd::AsFd;
        let line = format!("READER {n}\n");
        pass_fd::send(&to, line.as_bytes(), theirs.as_fd()).unwrap();
        (&to).write_all(b"plain\n").unwrap();
    }
    drop(to);
    let (mut text, mut sockets) = (Vec::new(), Vec::new());
    loop {
        let mut bytes = [0; 4];
        let (count, socket) = pass_fd::receive(&from, &mut bytes).unwrap();
        if count == 0 {
            break;
        }
        text.extend_from_slice(&bytes[..count]);
        sockets.extend(socket);
    }
    assert_eq!(text, b"READER 0\nplain\nREADER 1\nplain\nREADER 2\nplain\n");
    assert_eq!(sockets.len(), 3);
    for (n, (ours, _)) in pairs.iter().enumerate() {
        (&sockets[n]).write_all(&[n as u8]).unwrap();
        let mut byte = [9];
        std::io::Read::read_exact(&mut &*ours, &mut byte).unwrap();
        assert_eq!(byte, [n as u8]);
    }
}

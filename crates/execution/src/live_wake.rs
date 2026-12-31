//! Waking the live loop when a venue thread has news for it.
//!
//! The live loop waits on the market data socket and handles what venue
//! threads report (acks, fills, timings, a fatal) between messages. Without a
//! wake, an answer the venue already has waits for the next market data
//! message, up to the loop's poll timeout. So every venue thread that hands
//! the loop something calls [`wake`] after queueing it, and the loop waits on
//! [`LiveWake::fd`] beside the socket, or checks [`LiveWake::is_pending`]
//! when it spins.
//!
//! There is one per process, because a process runs one live loop; venue
//! threads reach it without being handed it. Before [`install`], as in
//! simulation and tests that run no loop, [`wake`] does nothing.
//!
//! The loop must [`LiveWake::take`] before it drains the venue, never after:
//! an event queued after the take either is drained with the rest or leaves
//! the wake set, so it is never left waiting for a later message.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, mpsc};

static LIVE_WAKE: OnceLock<LiveWake> = OnceLock::new();

pub struct LiveWake {
    /// Set by a wake, cleared by a take; spares an fd write per event while
    /// one is already pending.
    pending: AtomicBool,
    /// Readable while a wake is pending, for a loop that sleeps in `poll`.
    #[cfg(target_os = "linux")]
    fd: std::os::fd::OwnedFd,
}

/// The process's wake, created on first call. The live loop calls this once
/// before it starts waiting.
pub fn install() -> std::io::Result<&'static LiveWake> {
    if let Some(wake) = LIVE_WAKE.get() {
        return Ok(wake);
    }
    let wake = LiveWake::new()?;
    // Another thread installing at the same moment wins; its wake is as good.
    let _ = LIVE_WAKE.set(wake);
    Ok(LIVE_WAKE.get().expect("just set"))
}

/// The process's wake, if the live loop has installed it.
pub fn installed() -> Option<&'static LiveWake> {
    LIVE_WAKE.get()
}

/// Tell the live loop a venue thread has queued something for it. Cheap
/// enough to call after every event, and does nothing before [`install`].
pub fn wake() {
    if let Some(wake) = LIVE_WAKE.get() {
        wake.wake();
    }
}

/// The sending half of a channel to the live loop: each send wakes it. A
/// venue thread that reports to the loop over a channel sends on this rather
/// than a plain `mpsc::Sender`, so no send can forget the wake.
pub struct WakingSender<T>(mpsc::Sender<T>);

impl<T> Clone for WakingSender<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> WakingSender<T> {
    pub fn send(&self, value: T) -> Result<(), mpsc::SendError<T>> {
        let sent = self.0.send(value);
        wake();
        sent
    }
}

/// A channel whose sends wake the live loop; see [`WakingSender`].
pub fn channel<T>() -> (WakingSender<T>, mpsc::Receiver<T>) {
    let (sender, receiver) = mpsc::channel();
    (WakingSender(sender), receiver)
}

impl LiveWake {
    #[cfg(target_os = "linux")]
    fn new() -> std::io::Result<Self> {
        use std::os::fd::FromRawFd;
        // SAFETY: eventfd takes no pointers; a non-negative result is a new
        // fd this process owns.
        let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            pending: AtomicBool::new(false),
            // SAFETY: `fd` was just created and nothing else owns it.
            fd: unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) },
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            pending: AtomicBool::new(false),
        })
    }

    fn wake(&self) {
        self.wake_with(|| {});
    }

    /// [`Self::wake`], running `between` after setting the flag and before
    /// writing the fd, so a test can take there.
    fn wake_with(&self, between: impl FnOnce()) {
        if self.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        between();
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let one: u64 = 1;
            // SAFETY: writes 8 bytes from a live u64 to an eventfd this value
            // owns. A full counter (impossible here) only drops the write.
            unsafe {
                libc::write(self.fd.as_raw_fd(), (&raw const one).cast(), 8);
            }
        }
    }

    /// Whether a wake is pending, for a loop that spins rather than sleeps.
    pub fn is_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    /// Clear a pending wake and drain the fd, returning whether a wake was
    /// pending or a delayed fd write was drained. Call it before draining the
    /// venue; see the module docs.
    pub fn take(&self) -> bool {
        self.take_with(|| {})
    }

    /// [`Self::take`], running `between` after the fd is read and before the
    /// flag clears, so a test can wake there.
    ///
    /// The fd is always read, even when the flag is already clear: a wake that
    /// sets the flag and is delayed before writing the fd can land its write
    /// after an earlier take cleared the flag, leaving the fd readable with
    /// the flag clear. Skipping the read when the flag is clear would leave
    /// the fd readable forever and spin a loop waiting in `poll` while market
    /// data goes unread.
    ///
    /// The fd is read before the flag clears, never after. Only a wake that
    /// sets the flag writes the fd, so no new wake can write between the read
    /// and the clear while the flag is set: a new wake there finds the flag
    /// set and skips the write, and its event is drained after this take (any
    /// delayed write from an earlier wake is drained by the next take).
    /// Clearing first would let a wake write the fd just before the read
    /// consumed it, leaving the flag set with the fd empty, and every later
    /// wake would skip its write while a sleeping loop waits on that fd.
    fn take_with(&self, between: impl FnOnce()) -> bool {
        #[cfg(target_os = "linux")]
        let drained = {
            use std::os::fd::AsRawFd;
            let mut count: u64 = 0;
            // SAFETY: reads 8 bytes into a live u64 from an eventfd this value
            // owns; non-blocking, so an empty counter returns at once.
            unsafe { libc::read(self.fd.as_raw_fd(), (&raw mut count).cast(), 8) == 8 }
        };
        #[cfg(not(target_os = "linux"))]
        let drained = false;
        if !self.pending.load(Ordering::Acquire) {
            return drained;
        }
        between();
        // A swap, not a store: it synchronizes with the swap of any wake that
        // found the flag set, so the drain after this take sees that event.
        self.pending.swap(false, Ordering::AcqRel);
        true
    }

    /// The fd to wait on beside the market data socket: readable while a wake
    /// is pending.
    #[cfg(target_os = "linux")]
    pub fn fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self.fd.as_raw_fd()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn readable(fd: std::os::fd::RawFd) -> bool {
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd, alive for the call.
        unsafe { libc::poll(&raw mut poll, 1, 0) == 1 }
    }

    /// A wake makes the fd readable and the flag set until it is taken, and
    /// repeated wakes before a take collapse into one.
    #[test]
    fn a_wake_holds_until_it_is_taken() {
        let wake = LiveWake::new().unwrap();
        assert!(!wake.is_pending() && !readable(wake.fd()));
        wake.wake();
        wake.wake();
        assert!(wake.is_pending() && readable(wake.fd()));
        assert!(wake.take());
        assert!(!wake.is_pending() && !readable(wake.fd()));
        assert!(!wake.take());
        wake.wake();
        assert!(readable(wake.fd()));
    }

    /// A wake that lands while a take is under way leaves the flag and the fd
    /// agreeing, so the next wake still makes the fd readable for a loop that
    /// sleeps on it.
    #[test]
    fn a_wake_during_a_take_does_not_silence_later_wakes() {
        let wake = LiveWake::new().unwrap();
        wake.wake();
        assert!(wake.take_with(|| wake.wake()));
        assert_eq!(wake.is_pending(), readable(wake.fd()));
        wake.take();
        wake.wake();
        assert!(wake.is_pending() && readable(wake.fd()));
    }

    /// A take that runs after a wake sets the flag and before it writes the fd
    /// leaves the fd readable with the flag cleared; the next take must still
    /// drain the fd so a sleeping loop does not spin in `poll` without reading
    /// market data.
    #[test]
    fn a_take_drains_an_fd_written_after_the_flag_cleared() {
        let wake = LiveWake::new().unwrap();
        wake.wake_with(|| {
            assert!(wake.take());
        });
        assert!(!wake.is_pending() && readable(wake.fd()));
        assert!(wake.take());
        assert!(!wake.is_pending() && !readable(wake.fd()));
        assert!(!wake.take());
        wake.wake();
        assert!(wake.is_pending() && readable(wake.fd()));
    }

    /// A wake from another thread reaches a loop sleeping on the fd.
    #[test]
    fn a_wake_from_another_thread_ends_a_wait() {
        let wake = std::sync::Arc::new(LiveWake::new().unwrap());
        let waker = std::sync::Arc::clone(&wake);
        let started = std::time::Instant::now();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            waker.wake();
        });
        let mut poll = libc::pollfd {
            fd: wake.fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd, alive for the call.
        let ready = unsafe { libc::poll(&raw mut poll, 1, 5_000) };
        thread.join().unwrap();
        assert_eq!(ready, 1);
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(wake.take());
    }
}

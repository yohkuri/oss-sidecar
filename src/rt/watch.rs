//! The watchdog of a hook call: the thread that ends the call at its
//! deadline, wherever the work is, as Python's SIGALRM does. See §5.2 of the
//! port plan and "Deadlines and failures" in docs/design.md.
//!
//! The work checks the deadline at its own steps and leaves the rest to the
//! watchdog, which at the deadline stops the child that runs, writes the
//! output last published and exits 0. Which of the two writes the output is
//! settled once, by whichever claims it first. Past [`HARD_AFTER`] a thread
//! of its own exits 0 whatever the two are doing, such as a write to a
//! reader that stopped reading.
//!
//! Children start one at a time, each the leader of a session of its own,
//! and a child that has started is registered here before it is waited for.
//! At the deadline only the watchdog signals it, and nothing reaps it: the
//! work reaps a child only after taking it off the register, and only if the
//! deadline has not come by then, so that no signal goes to an id that
//! another process may have by then. A child being started, whose id the
//! work does not know yet, writes it to a pipe that the watchdog reads,
//! first thing after it leads a session of its own.
//!
//! The last step of a save, the rename and what it makes ready, is a commit
//! that the deadline does not cut: once begun, the watchdog waits up to
//! [`HELD_WAIT`] for it to end, and gives the output prepared for a commit
//! that ended. The deadline wins over a commit that has not begun.
//!
//! The work's SIGINT is the watchdog's too: it stops the child and ends the
//! process as SIGINT does, with nothing written, unless the work is writing
//! its output, which it then finishes. A SIGINT that this process started out
//! ignoring stays ignored.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use super::deadline::Expired;
use super::proc::GRACE;

/// How long the watchdog waits for a child being started to be registered,
/// before it reads the child's id from the pipe.
const SPAWN_WAIT: Duration = Duration::from_millis(50);
/// How long the watchdog waits for a commit that has begun.
pub const HELD_WAIT: Duration = Duration::from_secs(1);
/// How long after the deadline the process exits, whatever it is doing.
pub const HARD_AFTER: Duration = Duration::from_millis(1500);

// What the work is doing about its save.
const WORKING: u8 = 0;
const COMMITTING: u8 = 1;
const COMMITTED: u8 = 2;
const EXPIRED: u8 = 3;

// Who writes the output.
const FREE: u8 = 0;
const WORK: u8 = 1;
const WATCHDOG: u8 = 2;

/// The SIGINT handler's way to wake the watchdog: the write end of its
/// pipe, or -1.
static WAKE: AtomicI32 = AtomicI32::new(-1);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// What the work and its watchdog share.
#[derive(Debug)]
pub struct Watch {
    until: Instant,
    hard: Instant,
    /// The deadline came, or a SIGINT: the work starts no child and reaps
    /// none from then on.
    expired: AtomicBool,
    phase: AtomicU8,
    output: AtomicU8,
    /// The output for the deadline before a commit.
    fallback: Mutex<Arc<[u8]>>,
    /// The output for the deadline after a commit, if it differs.
    saved: Mutex<Option<Arc<[u8]>>>,
    /// Held while a child starts and is registered.
    spawn: Mutex<()>,
    /// The registered child, 0 for none.
    child: AtomicI32,
    /// The read end of the pipe of a child being started, -1 for none.
    pending: AtomicI32,
}

impl Watch {
    /// The watch of a call whose deadline is `until`, with no watchdog yet
    /// and `{}` as the output.
    pub fn new(until: Instant) -> Watch {
        Watch {
            until,
            hard: until + HARD_AFTER,
            expired: AtomicBool::new(false),
            phase: AtomicU8::new(WORKING),
            output: AtomicU8::new(FREE),
            fallback: Mutex::new(Arc::from(&b"{}\n"[..])),
            saved: Mutex::new(None),
            spawn: Mutex::new(()),
            child: AtomicI32::new(0),
            pending: AtomicI32::new(-1),
        }
    }

    /// Starts the watchdog of the call, and lets it take over SIGINT.
    pub fn start(self: &Arc<Watch>) -> io::Result<()> {
        let (read, write) = pipe()?;
        // Open for as long as the process lives, so that the watchdog's
        // wait does not end at its end.
        let write = write.into_raw_fd();
        if !sigint_ignored() {
            WAKE.store(write, SeqCst);
            // SAFETY: the handler only stores to an atomic and writes to a
            // pipe, both async-signal-safe.
            unsafe {
                libc::signal(
                    libc::SIGINT,
                    on_sigint as extern "C" fn(libc::c_int) as libc::sighandler_t,
                );
            }
        }
        // The hard limit holds whatever the watchdog is doing.
        let hard = self.hard;
        std::thread::Builder::new()
            .name("hard limit".into())
            .spawn(move || {
                while Instant::now() < hard {
                    std::thread::sleep(hard.saturating_duration_since(Instant::now()));
                }
                exit_now(0)
            })?;
        let watch = Arc::clone(self);
        std::thread::Builder::new()
            .name("watchdog".into())
            .spawn(move || watch.watch(read))?;
        Ok(())
    }

    /// Whether the deadline has come, or a SIGINT.
    pub fn expired(&self) -> bool {
        self.expired.load(SeqCst) || Instant::now() >= self.until
    }

    pub fn until(&self) -> Instant {
        self.until
    }

    /// Makes `output` what the watchdog writes at the deadline, unless a
    /// commit ended.
    pub fn publish(&self, output: Vec<u8>) {
        let output = Arc::from(output);
        let old = std::mem::replace(&mut *lock(&self.fallback), output);
        drop(old);
    }

    /// Makes `output` what the watchdog writes at the deadline once a
    /// commit has ended.
    pub fn publish_saved(&self, output: Vec<u8>) {
        let old = lock(&self.saved).replace(Arc::from(output));
        drop(old);
    }

    /// Runs `commit`, the last step of a save, unless the deadline came
    /// first; once begun, it runs to its end. A failed commit leaves the
    /// work as it was before. One commit per call.
    pub fn commit<T>(
        &self,
        commit: impl FnOnce() -> io::Result<T>,
    ) -> Result<io::Result<T>, Expired> {
        if self.expired()
            || self
                .phase
                .compare_exchange(WORKING, COMMITTING, SeqCst, SeqCst)
                .is_err()
        {
            return Err(Expired);
        }
        let result = commit();
        let phase = if result.is_ok() { COMMITTED } else { WORKING };
        self.phase.store(phase, SeqCst);
        Ok(result)
    }

    /// Writes `output` to stdout and exits 0, unless the watchdog has
    /// claimed the output; then waits for it to end the process.
    pub fn finish(&self, output: &[u8]) -> ! {
        if self
            .output
            .compare_exchange(FREE, WORK, SeqCst, SeqCst)
            .is_ok()
        {
            write_all(libc::STDOUT_FILENO, output);
            std::process::exit(0);
        }
        park()
    }

    /// Starts a child with `spawn`, which gets the write end of a pipe for
    /// the child to write its id to after `setsid`, and registers it.
    /// Nothing starts once the deadline has come.
    pub(crate) fn spawn<C>(
        &self,
        spawn: impl FnOnce(RawFd) -> io::Result<C>,
        id: impl Fn(&C) -> u32,
    ) -> Result<io::Result<C>, Expired> {
        let _spawning = lock(&self.spawn);
        if self.expired() {
            return Err(Expired);
        }
        let (read, write) = match pipe() {
            Ok(ends) => ends,
            Err(e) => return Ok(Err(e)),
        };
        let read = read.into_raw_fd();
        self.pending.store(read, SeqCst);
        let spawned = spawn(write.as_raw_fd());
        drop(write);
        if let Ok(child) = &spawned {
            self.child.store(id(child) as i32, SeqCst);
        }
        // Registered before the pipe goes, so that the watchdog finds the
        // child in one or the other.
        let read = self.pending.swap(-1, SeqCst);
        if read >= 0 {
            // SAFETY: the watchdog did not take it, so it is still open and
            // only this owns it.
            drop(unsafe { OwnedFd::from_raw_fd(read) });
        }
        Ok(spawned)
    }

    /// Takes the child `pid`, which has exited, off the register; whether
    /// the work may reap it, which it may not once the deadline has come.
    /// Descendants that outlive it with the pipes closed are not stopped, as
    /// Python does not stop them either.
    pub(crate) fn release(&self, pid: u32) -> bool {
        let _ = self.child.compare_exchange(pid as i32, 0, SeqCst, SeqCst);
        !self.expired.load(SeqCst)
    }

    fn watch(&self, wake: OwnedFd) {
        loop {
            if INTERRUPTED.load(SeqCst) {
                self.interrupt();
            }
            let left = self.until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.expire();
            }
            wait_readable(wake.as_raw_fd(), left);
        }
    }

    fn expire(&self) -> ! {
        self.expired.store(true, SeqCst);
        if self
            .phase
            .compare_exchange(WORKING, EXPIRED, SeqCst, SeqCst)
            .is_err()
        {
            let end = (Instant::now() + HELD_WAIT).min(self.hard);
            while self.phase.load(SeqCst) == COMMITTING && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = self
                .phase
                .compare_exchange(WORKING, EXPIRED, SeqCst, SeqCst);
        }
        if self
            .output
            .compare_exchange(FREE, WATCHDOG, SeqCst, SeqCst)
            .is_err()
        {
            // The work is writing; it gets until the hard limit.
            park();
        }
        self.stop_child();
        let saved = (self.phase.load(SeqCst) == COMMITTED)
            .then(|| lock(&self.saved).clone())
            .flatten();
        let output = saved.unwrap_or_else(|| lock(&self.fallback).clone());
        // A reader that does not read holds the write until the hard limit.
        write_all(libc::STDOUT_FILENO, &output);
        exit_now(0)
    }

    fn interrupt(&self) -> ! {
        if self
            .output
            .compare_exchange(FREE, WATCHDOG, SeqCst, SeqCst)
            .is_err()
        {
            // The work is writing, and exits once it has.
            park();
        }
        self.expired.store(true, SeqCst);
        self.stop_child();
        // SAFETY: plain system calls; SIGINT's default action ends the
        // process.
        unsafe {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::raise(libc::SIGINT);
        }
        exit_now(130)
    }

    /// SIGTERM to the group of the child registered or being started,
    /// SIGKILL after the grace. The lock on starting children is kept, so
    /// that no other starts.
    fn stop_child(&self) {
        let spawning = lock_within(&self.spawn, SPAWN_WAIT);
        let mut groups = Vec::with_capacity(2);
        if spawning.is_none() {
            let read = self.pending.swap(-1, SeqCst);
            if read >= 0 {
                // SAFETY: taken from the register, so only this owns it.
                let read = unsafe { OwnedFd::from_raw_fd(read) };
                groups.extend(pid_written(read.as_raw_fd()));
            }
        }
        groups.extend(Some(self.child.load(SeqCst)).filter(|pid| *pid > 0));
        for &group in &groups {
            // SAFETY: a plain system call; the leader is not reaped, so the
            // group's id is still the child's.
            unsafe { libc::killpg(group, libc::SIGTERM) };
        }
        let end = Instant::now() + GRACE;
        while !groups.iter().all(|&pid| exited(pid)) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        for &group in &groups {
            // SAFETY: as above; the group may outlive its leader.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
        std::mem::forget(spawning);
    }
}

extern "C" fn on_sigint(_: libc::c_int) {
    INTERRUPTED.store(true, SeqCst);
    let fd = WAKE.load(SeqCst);
    if fd >= 0 {
        // SAFETY: write is async-signal-safe; the byte outlives the call.
        unsafe { libc::write(fd, b"x".as_ptr().cast(), 1) };
    }
}

fn sigint_ignored() -> bool {
    // SAFETY: an all-zero sigaction is valid, and sigaction only writes it
    // when the new action is null.
    let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
    let queried = unsafe { libc::sigaction(libc::SIGINT, std::ptr::null(), &mut old) };
    queried == 0 && old.sa_sigaction == libc::SIG_IGN
}

/// A pipe whose ends are closed on exec.
fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: pipe writes two descriptors into the array.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both are open, and owned from here.
    let ends = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in fds {
        // SAFETY: a plain system call on an open descriptor.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(ends)
}

/// Waits until `fd` can be read or `limit` passes, and empties it.
fn wait_readable(fd: RawFd, limit: Duration) {
    let millis = i32::try_from(limit.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX);
    let mut entry = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one entry, which outlives the call.
    if unsafe { libc::poll(&mut entry, 1, millis) } > 0 {
        let mut buf = [0u8; 64];
        // SAFETY: the buffer outlives the call; the pipe has data.
        unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    }
}

/// The id a child wrote to the pipe `fd`, if it did.
fn pid_written(fd: RawFd) -> Option<i32> {
    let mut entry = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let mut pid: i32 = 0;
    // SAFETY: plain system calls into locals that outlive them.
    let read = unsafe {
        libc::poll(&mut entry, 1, 0) == 1
            && libc::read(fd, (&raw mut pid).cast(), size_of::<i32>()) == size_of::<i32>() as isize
    };
    (read && pid > 0).then_some(pid)
}

/// Whether the child `pid` has exited, without reaping it.
fn exited(pid: i32) -> bool {
    // SAFETY: an all-zero siginfo_t is valid, and waitid only writes it.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let options = libc::WEXITED | libc::WNOWAIT | libc::WNOHANG;
    loop {
        // SAFETY: as above.
        if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, options) } == 0 {
            // SAFETY: waitid filled in the fields of a child's state.
            return unsafe { info.si_pid() } != 0;
        }
        if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return true;
        }
    }
}

/// Writes all of `data` to `fd`, giving up at the first error, such as a
/// reader that went away.
fn write_all(fd: RawFd, mut data: &[u8]) {
    while !data.is_empty() {
        // SAFETY: the slice outlives the call.
        let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
        if n < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        data = &data[n as usize..];
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_within<T>(mutex: &Mutex<T>, wait: Duration) -> Option<MutexGuard<'_, T>> {
    let end = Instant::now() + wait;
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) if Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(TryLockError::WouldBlock) => return None,
        }
    }
}

/// Ends the process at once, running nothing more of it.
fn exit_now(status: i32) -> ! {
    // SAFETY: _exit ends the process; nothing after it runs.
    unsafe { libc::_exit(status) }
}

/// Waits for the watchdog to end the process.
fn park() -> ! {
    loop {
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn a_commit_runs_until_the_deadline() {
        let watch = Watch::new(Instant::now() + LONG);
        assert_eq!(watch.commit(|| Ok(7)).unwrap().unwrap(), 7);
        assert_eq!(watch.phase.load(SeqCst), COMMITTED);
        let passed = Watch::new(Instant::now());
        assert_eq!(passed.commit(|| Ok(())).unwrap_err(), Expired);
    }

    #[test]
    fn a_failed_commit_leaves_the_work_as_it_was() {
        let watch = Watch::new(Instant::now() + LONG);
        let failed = watch.commit(|| Err::<(), _>(io::Error::other("rename")));
        assert!(failed.unwrap().is_err());
        assert_eq!(watch.phase.load(SeqCst), WORKING);
    }

    #[test]
    fn no_commit_begins_once_the_watchdog_has_expired_the_work() {
        let watch = Watch::new(Instant::now() + LONG);
        watch.phase.store(EXPIRED, SeqCst);
        assert_eq!(watch.commit(|| Ok(())).unwrap_err(), Expired);
    }

    #[test]
    fn a_child_is_registered_until_released() {
        let watch = Watch::new(Instant::now() + LONG);
        let spawned = watch.spawn(|_| Ok(42u32), |pid| *pid).unwrap().unwrap();
        assert_eq!(spawned, 42);
        assert_eq!(watch.child.load(SeqCst), 42);
        assert_eq!(watch.pending.load(SeqCst), -1);
        assert!(watch.release(42));
        assert_eq!(watch.child.load(SeqCst), 0);
    }

    #[test]
    fn nothing_starts_or_is_reaped_once_expired() {
        let watch = Watch::new(Instant::now() + LONG);
        watch.spawn(|_| Ok(42u32), |pid| *pid).unwrap().unwrap();
        watch.expired.store(true, SeqCst);
        assert!(!watch.release(42));
        let started = watch.spawn(|_| Ok(43u32), |pid| *pid);
        assert_eq!(started.unwrap_err(), Expired);
    }
}

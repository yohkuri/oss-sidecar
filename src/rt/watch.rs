//! The watchdog of a hook call: the thread that ends the call at its
//! deadline, wherever the work is. See "Deadlines and failures" in
//! docs/design.md.
//!
//! The work checks the deadline at its own steps and leaves the rest to the
//! watchdog, which at the deadline stops the child that runs, writes the
//! output last published and exits 0. Which of the two writes the output is
//! settled once, by whichever claims it first. Past [`HARD_AFTER`] a thread
//! of its own exits 0 whatever the two are doing, such as a write to a
//! reader that stopped reading.
//!
//! Children of [`super::proc::run`] start one at a time, each the leader of a session of its own,
//! and a child that has started is registered here before it is waited for.
//! At the deadline only the watchdog signals it, and nothing reaps it: the
//! work reaps a child only after taking it off the register, and only if the
//! deadline has not come by then, so that no signal goes to an id that
//! another process may have by then. A child being started, whose id the
//! work does not know yet, writes it to a pipe that the watchdog reads,
//! first thing after it leads a session of its own. A script of the user's
//! ([`super::script`]) is not registered: it is stopped well before the
//! deadline.
//!
//! The last step of a save, the rename and what it makes ready, is a commit
//! that the deadline does not cut: once begun, the watchdog waits up to
//! [`HELD_WAIT`] for it to end, and gives the output prepared for a commit
//! that ended. The deadline wins over a commit that has not begun.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use super::deadline::Expired;
use super::interrupt::exit_now;
use super::proc::{GRACE, exited, pollfd, signal};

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

/// What the work and its watchdog share.
#[derive(Debug)]
pub struct Watch {
    until: Instant,
    /// The deadline came: the work starts no child and reaps none from then
    /// on.
    expired: AtomicBool,
    phase: AtomicU8,
    /// Whether the work or the watchdog has claimed stdout.
    output: AtomicBool,
    /// The output for the deadline before a commit.
    fallback: Mutex<Arc<Vec<u8>>>,
    /// The output for the deadline after a commit, if it differs.
    saved: Mutex<Option<Arc<Vec<u8>>>>,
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
            expired: AtomicBool::new(false),
            phase: AtomicU8::new(WORKING),
            output: AtomicBool::new(false),
            fallback: Mutex::new(Arc::new(b"{}\n".to_vec())),
            saved: Mutex::new(None),
            spawn: Mutex::new(()),
            child: AtomicI32::new(0),
            pending: AtomicI32::new(-1),
        }
    }

    /// Starts the watchdog of the call.
    pub fn start(self: &Arc<Watch>) -> io::Result<()> {
        // The hard limit holds whatever the watchdog is doing.
        let hard = self.hard();
        std::thread::Builder::new()
            .name("hard limit".into())
            .spawn(move || {
                sleep_until(hard);
                exit_now(0)
            })?;
        let watch = Arc::clone(self);
        std::thread::Builder::new()
            .name("watchdog".into())
            .spawn(move || {
                sleep_until(watch.until);
                watch.expire()
            })?;
        Ok(())
    }

    /// Whether the deadline has come.
    pub fn expired(&self) -> bool {
        self.expired.load(SeqCst) || Instant::now() >= self.until
    }

    pub fn until(&self) -> Instant {
        self.until
    }

    /// When the process exits, whatever it is doing.
    fn hard(&self) -> Instant {
        self.until + HARD_AFTER
    }

    /// Makes `output` what the watchdog writes at the deadline, unless a
    /// commit ended.
    pub fn publish(&self, output: Vec<u8>) {
        let output = Arc::new(output);
        let old = std::mem::replace(&mut *lock(&self.fallback), output);
        drop(old);
    }

    /// Makes `output` what the watchdog writes at the deadline once a
    /// commit has ended.
    pub fn publish_saved(&self, output: Vec<u8>) {
        let output = Arc::new(output);
        let old = lock(&self.saved).replace(output);
        drop(old);
    }

    /// What the watchdog would write at the deadline before a commit ends,
    /// and after.
    #[cfg(test)]
    pub(crate) fn published(&self) -> (Vec<u8>, Option<Vec<u8>>) {
        let fallback = lock(&self.fallback).as_ref().clone();
        let saved = lock(&self.saved)
            .as_ref()
            .map(|saved| saved.as_ref().clone());
        (fallback, saved)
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
        self.claim_output_or_park();
        write_all(libc::STDOUT_FILENO, output);
        std::process::exit(0)
    }

    /// Claims stdout, or waits for whoever did to end the process.
    fn claim_output_or_park(&self) {
        if self.output.swap(true, SeqCst) {
            park();
        }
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
        let (read, write) = match io::pipe() {
            Ok(ends) => ends,
            Err(e) => return Ok(Err(e)),
        };
        self.pending.store(read.into_raw_fd(), SeqCst);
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
    /// Descendants that outlive it with the pipes closed are not stopped.
    pub(crate) fn release(&self, pid: u32) -> bool {
        let _ = self.child.compare_exchange(pid as i32, 0, SeqCst, SeqCst);
        !self.expired.load(SeqCst)
    }

    fn expire(&self) -> ! {
        self.expired.store(true, SeqCst);
        if self
            .phase
            .compare_exchange(WORKING, EXPIRED, SeqCst, SeqCst)
            .is_err()
        {
            let end = (Instant::now() + HELD_WAIT).min(self.hard());
            while self.phase.load(SeqCst) == COMMITTING && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = self
                .phase
                .compare_exchange(WORKING, EXPIRED, SeqCst, SeqCst);
        }
        // Once the work is writing, it finishes before the hard limit or
        // is cut off there.
        self.claim_output_or_park();
        self.stop_child();
        let saved = (self.phase.load(SeqCst) == COMMITTED)
            .then(|| lock(&self.saved).clone())
            .flatten();
        let output = saved.unwrap_or_else(|| lock(&self.fallback).clone());
        // A reader that does not read holds the write until the hard limit.
        write_all(libc::STDOUT_FILENO, &output);
        exit_now(0)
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
        // The child registered meanwhile may be the one the pipe named.
        let registered = self.child.load(SeqCst);
        if registered > 0 && !groups.contains(&registered) {
            groups.push(registered);
        }
        // No leader here is reaped, so each group's id is still the child's.
        for &group in &groups {
            signal(-group, libc::SIGTERM);
        }
        let running = |pid| matches!(exited(pid, false), Ok(false));
        let end = Instant::now() + GRACE;
        while groups.iter().any(|&pid| running(pid)) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        // The group may outlive its leader.
        for &group in &groups {
            signal(-group, libc::SIGKILL);
        }
        std::mem::forget(spawning);
    }
}

fn sleep_until(end: Instant) {
    while Instant::now() < end {
        std::thread::sleep(end.saturating_duration_since(Instant::now()));
    }
}

/// The id a child wrote to the pipe `fd`, if it did.
fn pid_written(fd: RawFd) -> Option<i32> {
    let mut entry = pollfd(Some(fd), libc::POLLIN);
    // SAFETY: one entry, which outlives the call; it does not wait.
    if unsafe { libc::poll(&mut entry, 1, 0) } <= 0 {
        return None;
    }
    let mut pid: i32 = 0;
    // SAFETY: the local outlives the call, which writes at most its size.
    let read = unsafe { libc::read(fd, (&raw mut pid).cast(), size_of::<i32>()) };
    (read == size_of::<i32>() as isize && pid > 0).then_some(pid)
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

/// Waits for another thread to end the process.
pub(crate) fn park() -> ! {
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

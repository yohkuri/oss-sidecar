//! Locks on open files.

use std::io;
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use rustix::fs::{FlockOperation, flock};
use rustix::io::{Errno, retry_on_intr};

use crate::rt::proc::pause_until;

/// Waits for an exclusive `flock` on the file, held until every descriptor
/// of this open file is closed. Interrupted waits start again, as Python's
/// `fcntl.flock` does when no signal handler raises.
pub fn lock_exclusive(file: &impl AsFd) -> io::Result<()> {
    Ok(retry_on_intr(|| {
        flock(file, FlockOperation::LockExclusive)
    })?)
}

/// Takes an exclusive `flock` on the file if nobody holds it; whether it did.
fn try_lock_exclusive(file: &impl AsFd) -> io::Result<bool> {
    match retry_on_intr(|| flock(file, FlockOperation::NonBlockingLockExclusive)) {
        Ok(()) => Ok(true),
        Err(Errno::WOULDBLOCK) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Takes an exclusive `flock` on the file, or gives up when it is still
/// taken after `wait`, None for ever; whether it did take it.
pub fn lock_exclusive_within(file: &impl AsFd, wait: Option<Duration>) -> io::Result<bool> {
    let taken = pause_until(wait.map(|wait| Instant::now() + wait), || {
        Ok(try_lock_exclusive(file)?.then_some(()))
    });
    Ok(taken?.is_some())
}

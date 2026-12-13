//! Locks on open files.

use std::io;
use std::os::fd::AsFd;

use rustix::fs::{FlockOperation, flock};
use rustix::io::retry_on_intr;

/// Waits for an exclusive `flock` on the file, held until every descriptor
/// of this open file is closed. Interrupted waits start again, as Python's
/// `fcntl.flock` does when no signal handler raises.
pub fn lock_exclusive(file: &impl AsFd) -> io::Result<()> {
    Ok(retry_on_intr(|| {
        flock(file, FlockOperation::LockExclusive)
    })?)
}

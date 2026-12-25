//! What Ctrl-C does to a command: it exits 130, once the child that runs
//! is stopped and what must not be left half done is undone.
//!
//! A child under a timeout leads a session of its own, which Ctrl-C at the
//! terminal does not reach, so the command itself has to stop it. While
//! nothing is on [`hold`], the handler of SIGINT ends the process at once,
//! wherever it waits: for a lock, or for an answer. On hold it only marks
//! the SIGINT as [`pending`], and the end of the last hold exits. So no
//! caller can take an interrupted child for one that failed, and go on.
//!
//! A hook call never calls [`take_over`]: SIGINT ends it as any program.

use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicUsize};

/// The exit status of an interrupted command.
const STATUS: i32 = 130;

static TAKEN_OVER: AtomicBool = AtomicBool::new(false);
static HOLDS: AtomicUsize = AtomicUsize::new(0);
static PENDING: AtomicBool = AtomicBool::new(false);

/// Makes SIGINT exit 130 from now on, unless this process started out
/// ignoring it, as its children then do too.
pub fn take_over() {
    // SAFETY: plain system calls, with a handler that only uses atomics and
    // _exit, both async-signal-safe.
    unsafe {
        if libc::signal(libc::SIGINT, on_sigint as *const () as libc::sighandler_t) == libc::SIG_IGN
        {
            libc::signal(libc::SIGINT, libc::SIG_IGN);
            return;
        }
    }
    TAKEN_OVER.store(true, SeqCst);
}

/// Ends the process at once, running nothing more of it.
pub(super) fn exit_now(status: i32) -> ! {
    // SAFETY: _exit ends the process; nothing after it runs.
    unsafe { libc::_exit(status) }
}

extern "C" fn on_sigint(_: libc::c_int) {
    PENDING.store(true, SeqCst);
    if HOLDS.load(SeqCst) == 0 {
        exit_now(STATUS);
    }
}

/// Whether SIGINT is this module's to handle.
pub(super) fn taken_over() -> bool {
    TAKEN_OVER.load(SeqCst)
}

/// Whether a SIGINT came while something was on hold. The work stops, and
/// undoes what it must, before the hold ends.
pub(super) fn pending() -> bool {
    PENDING.load(SeqCst)
}

/// Keeps a SIGINT from ending the process until the value is dropped.
/// Meanwhile a child is stopped as ever, and its run and every later one
/// is [`super::proc::Error::Interrupted`].
#[must_use]
pub fn hold() -> Hold {
    HOLDS.fetch_add(1, SeqCst);
    Hold(())
}

/// See [`hold`].
#[derive(Debug)]
pub struct Hold(());

impl Drop for Hold {
    fn drop(&mut self) {
        if HOLDS.fetch_sub(1, SeqCst) == 1 && pending() {
            exit_now(STATUS);
        }
    }
}

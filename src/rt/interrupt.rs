//! What Ctrl-C does to a command, and so do SIGTERM and SIGHUP, as when the
//! terminal closes: it exits 128 and the signal's number, 130 for Ctrl-C,
//! once the child that runs is stopped and what must not be left half done
//! is undone.
//!
//! A child under a timeout leads a session of its own, which a signal of the
//! terminal does not reach, so the command itself has to stop it. While
//! nothing is on [`hold`], the handler ends the process at once, wherever it
//! waits: for a lock, or for an answer. On hold it only marks the signal as
//! [`pending`], and the end of the last hold exits. So no caller can take an
//! interrupted child for one that failed, and go on.
//!
//! A hook call never calls [`take_over`]: these signals end it as any program.

use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize};

/// The signals that interrupt a command.
const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

static TAKEN_OVER: AtomicBool = AtomicBool::new(false);
static HOLDS: AtomicUsize = AtomicUsize::new(0);
/// The first of [`SIGNALS`] that came, or 0.
static PENDING: AtomicI32 = AtomicI32::new(0);

/// Takes over each of [`SIGNALS`] from now on, unless this process started
/// out ignoring it, as under `nohup`; its children then do too.
pub fn take_over() {
    for signal in SIGNALS {
        // SAFETY: plain system calls, with a handler that only uses atomics
        // and _exit, both async-signal-safe.
        unsafe {
            let handler = on_signal as *const () as libc::sighandler_t;
            if libc::signal(signal, handler) == libc::SIG_IGN {
                libc::signal(signal, libc::SIG_IGN);
                continue;
            }
        }
        TAKEN_OVER.store(true, SeqCst);
    }
}

/// Ends the process at once, running nothing more of it.
pub(super) fn exit_now(status: i32) -> ! {
    // SAFETY: _exit ends the process; nothing after it runs.
    unsafe { libc::_exit(status) }
}

/// Ends the process as the signal that is pending does.
fn exit_interrupted() -> ! {
    exit_now(128 + PENDING.load(SeqCst))
}

extern "C" fn on_signal(signal: libc::c_int) {
    let _ = PENDING.compare_exchange(0, signal, SeqCst, SeqCst);
    if HOLDS.load(SeqCst) == 0 {
        exit_interrupted();
    }
}

/// Whether any of the signals is this module's to handle.
pub(super) fn taken_over() -> bool {
    TAKEN_OVER.load(SeqCst)
}

/// Whether a signal came while something was on hold. The work stops, and
/// undoes what it must, before the hold ends.
pub(super) fn pending() -> bool {
    PENDING.load(SeqCst) != 0
}

/// Keeps a signal from ending the process until the value is dropped.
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
            exit_interrupted();
        }
    }
}

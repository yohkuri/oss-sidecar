//! What the two that take over SIGINT share: [`super::interrupt`] for a
//! command, and [`super::watch`] for a hook call.

/// Whether SIGINT is ignored, as a process that started out so leaves it.
pub(super) fn ignored() -> bool {
    // SAFETY: an all-zero sigaction is valid, and sigaction only writes it
    // when the new action is null.
    let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
    let queried = unsafe { libc::sigaction(libc::SIGINT, std::ptr::null(), &mut old) };
    queried == 0 && old.sa_sigaction == libc::SIG_IGN
}

/// Makes `handler` the handler of SIGINT.
///
/// # Safety
///
/// The handler does only what is async-signal-safe.
pub(super) unsafe fn handle(handler: extern "C" fn(libc::c_int)) {
    // SAFETY: a plain system call, with a handler that the caller vouches
    // for.
    unsafe { libc::signal(libc::SIGINT, handler as libc::sighandler_t) };
}

/// Ends the process at once, running nothing more of it.
pub(super) fn exit_now(status: i32) -> ! {
    // SAFETY: _exit ends the process; nothing after it runs.
    unsafe { libc::_exit(status) }
}

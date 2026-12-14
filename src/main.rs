use std::process::ExitCode;

fn main() -> ExitCode {
    // An ignored SIGCHLD, which a parent can pass on, would let the system
    // reap the children, so that how they ended is unknown (§4.3).
    // SAFETY: setting a signal's disposition to its default runs no code of
    // this process, and no other thread has started.
    unsafe {
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
    }
    ExitCode::from(oss_sidecar::cli::main(
        std::env::args_os().skip(1).collect(),
    ))
}

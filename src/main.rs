use std::process::ExitCode;
use std::time::Instant;

fn main() -> ExitCode {
    // A hook call's time counts from here.
    let started = Instant::now();
    // An ignored SIGCHLD, which a parent can pass on, would let the system
    // reap the children, so that how they ended is unknown (§4.3).
    // SAFETY: setting a signal's disposition to its default runs no code of
    // this process, and no other thread has started.
    unsafe {
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // Before the command line is parsed, which could print usage and exit
    // nonzero, which is not neutral to the agents.
    if args.first().is_some_and(|first| first == "hook") {
        oss_sidecar::hook::main(started, &args[1..]);
    }
    ExitCode::from(oss_sidecar::cli::main(args))
}

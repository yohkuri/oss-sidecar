//! Running a script of the user's from a hook call.
//!
//! Unlike [`super::proc::run`], which starts a child in a session of its
//! own, this leaves it in the hook's process group: an agent that ends a hook
//! kills that group, and the script has to go with it. Nor does the watchdog
//! know of the child, so the caller gives a limit well before the call's
//! deadline.
//!
//! Its streams are files, not pipes, so that a process it leaves behind
//! keeps nobody waiting.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use super::proc::{GRACE, code, exited, pause_until, signal};

/// What to run, and where.
#[derive(Debug, Clone, Copy)]
pub struct Script<'a> {
    pub program: &'a str,
    pub args: &'a [&'a str],
    pub cwd: &'a str,
    /// Its whole environment.
    pub env: &'a [(OsString, OsString)],
}

/// The files that the script reads and writes, from where each is by now.
#[derive(Debug)]
pub struct Streams {
    pub stdin: File,
    pub stdout: File,
    pub stderr: File,
}

/// Runs the script to its end and returns its exit status, or the negated
/// signal that ended it; None when it took longer than `limit` and was
/// stopped. An error is one that kept it from starting, or from being waited
/// for.
pub fn run(script: Script, streams: Streams, limit: Duration) -> io::Result<Option<i32>> {
    let until = Instant::now() + limit;
    let mut child = Command::new(script.program)
        .args(script.args)
        .env_clear()
        .envs(script.env.iter().map(|(name, value)| (name, value)))
        .current_dir(script.cwd)
        .stdin(streams.stdin)
        .stdout(streams.stdout)
        .stderr(streams.stderr)
        .spawn()?;
    let pid = child.id() as libc::pid_t;
    let ended = pause_until(Some(until), || Ok(exited(pid, false)?.then_some(())));
    if matches!(ended, Ok(Some(()))) {
        return Ok(Some(code(child.wait()?)));
    }
    stop(&mut child);
    ended.map(|_| None)
}

/// Stops the script and what it started: SIGTERM to the whole group, which
/// this process then has to survive, or to the script alone where the group
/// is not this process's own; then SIGKILL to the script. What it started
/// goes on if it ignores SIGTERM, since SIGKILL to the group would end this
/// process too, before it answered.
fn stop(child: &mut Child) {
    let pid = child.id() as libc::pid_t;
    // SAFETY: plain system calls. The signal is ignored only while it is
    // sent, so that no later child starts out ignoring it.
    unsafe {
        if libc::getpgrp() == libc::getpid() {
            let before = libc::signal(libc::SIGTERM, libc::SIG_IGN);
            signal(0, libc::SIGTERM);
            libc::signal(libc::SIGTERM, before);
        } else {
            signal(pid, libc::SIGTERM);
        }
    }
    let _ = pause_until(Some(Instant::now() + GRACE), || {
        Ok(exited(pid, false)?.then_some(()))
    });
    signal(pid, libc::SIGKILL);
    let _ = child.wait();
}

//! Running a script of the user's from a hook call.
//!
//! Unlike [`super::proc::run`], which starts a child in a session of its
//! own, this leaves it in the hook's process group: an agent that ends a hook
//! kills that group, and the script has to go with it. Nor does the watchdog
//! know of the child, so this stops it well before the call's deadline.
//!
//! Its streams are files, not pipes, so that a process it leaves behind
//! keeps nobody waiting.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use super::Deadline;
use super::proc::{GRACE, code, exits_by, signal};

/// The time of the call that is left to stop a script, and to tell of it.
const RESERVE: Duration = Duration::from_secs(5);

/// What to run, and where.
#[derive(Debug, Clone, Copy)]
pub struct Script<'a> {
    pub program: &'a str,
    pub args: &'a [&'a str],
    pub cwd: &'a str,
    /// Its whole environment.
    pub env: &'a [(OsString, OsString)],
    /// The files that it reads and writes, from where each is by now.
    pub stdin: &'a File,
    pub stdout: &'a File,
    pub stderr: &'a File,
}

/// Whether `deadline` is too near for a script to run.
pub fn out_of_time(deadline: &Deadline) -> bool {
    deadline.remaining().is_some_and(|left| left <= RESERVE)
}

/// Runs the script to its end and returns its exit status, or the negated
/// signal that ended it; None when `deadline` came too near, and it was
/// stopped or did not start. An error is one that kept it from starting, or
/// from being waited for.
pub fn run(deadline: &Deadline, script: Script) -> io::Result<Option<i32>> {
    let mut command = Command::new(script.program);
    command
        .args(script.args)
        .env_clear()
        .envs(script.env.iter().map(|(name, value)| (name, value)))
        .current_dir(script.cwd)
        .stdin(script.stdin.try_clone()?)
        .stdout(script.stdout.try_clone()?)
        .stderr(script.stderr.try_clone()?);
    if out_of_time(deadline) {
        return Ok(None);
    }
    let left = deadline.remaining();
    let limit = left.map(|left| Instant::now() + left.saturating_sub(RESERVE));
    let mut child = command.spawn()?;
    let ended = exits_by(child.id() as libc::pid_t, limit);
    if matches!(ended, Ok(true)) {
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
    let _ = exits_by(pid, Some(Instant::now() + GRACE));
    signal(pid, libc::SIGKILL);
    let _ = child.wait();
}

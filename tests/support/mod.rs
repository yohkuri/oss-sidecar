//! What the tests share, with the temporary directories of the library's own
//! unit tests.

#![allow(dead_code)]

use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use oss_sidecar::base::json::{self, Value};

pub mod fresh;
pub mod hook;
pub mod linked;
pub mod terminal;
#[path = "../../src/base/testdir.rs"]
mod testdir;
pub mod translated;

#[allow(unused_imports)]
pub use testdir::{TestDir, executable, fifo, mode, names};

/// The number that a script of the test writes to `file`, once it has.
pub fn written(file: &str) -> i32 {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        if let Ok(number) = text.trim().parse() {
            return number;
        }
        assert!(Instant::now() < end, "nothing written to {file}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether the process `pid` is gone, waiting a while for it to go.
pub fn gone(pid: i32) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        // SAFETY: a plain system call; signal 0 only checks.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Kills the process `pid`, which a script of the test left running.
pub fn kill_left(pid: i32) {
    // SAFETY: a plain system call.
    unsafe { libc::kill(pid, libc::SIGKILL) };
}

/// Starts `command` as a shell starts a job: in a process group of its own.
pub fn start_job(command: &mut Command) -> Child {
    command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Sends SIGINT as a terminal does, to the whole group of `child`, which it
/// leads.
pub fn ctrl_c(child: &Child) {
    kill(child, libc::SIGINT);
}

/// Sends `signal` to the group that `child` leads.
pub fn kill(child: &Child, signal: i32) {
    // SAFETY: a plain system call on the group of a child not yet reaped.
    assert_eq!(unsafe { libc::killpg(child.id() as i32, signal) }, 0);
}

/// What `child`, which leads its group, left once it ended, which must be
/// `within` that time.
pub fn ended(mut child: Child, within: Duration) -> Output {
    let end = Instant::now() + within;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > end {
            kill(&child, libc::SIGKILL);
            child.wait().unwrap();
            panic!("still running after {within:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

/// The cases of tests/registration.json, by name.
pub fn registrations() -> json::Map<String, Value> {
    serde_json::from_str(include_str!("../registration.json")).expect("an object of cases")
}

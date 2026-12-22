//! Ctrl-C during a command: the exit status, the child it was waiting for,
//! and what it leaves.

mod support;

use std::fs::{self, File};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use support::linked::{Linked, put};
use support::{executable, gone, written};

/// Has the command run `ssh`, as the shell script `body`: the checkout's
/// remote names an SSH alias.
fn ssh(fx: &Linked, body: &str) {
    let url = "gh:example/foo.git";
    fx.git(&["-C", "foo", "remote", "set-url", "origin", url]);
    executable(&fx.at("bin/ssh"), &format!("#!/bin/sh\n{body}\n"), 0o755);
}

/// Starts `command` as a shell starts a job: in a process group of its own.
fn start(command: &mut Command) -> Child {
    command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Sends SIGINT as a terminal does, to the whole group of `child`.
fn ctrl_c(child: &Child) {
    // SAFETY: a plain system call on the group of a child not yet reaped.
    assert_eq!(unsafe { libc::killpg(child.id() as i32, libc::SIGINT) }, 0);
}

/// Asserts that `child` exits 130 soon, saying nothing.
fn interrupted(mut child: Child) {
    // Well before the timeout of `ssh`, which would end the wait too.
    let end = Instant::now() + Duration::from_secs(3);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > end {
            // SAFETY: a plain system call on the group of a child not yet
            // reaped.
            unsafe { libc::killpg(child.id() as i32, libc::SIGKILL) };
            child.wait().unwrap();
            panic!("still running after SIGINT");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(130), "{out:?}");
    assert_eq!((out.stdout, out.stderr), (vec![], vec![]));
}

#[test]
fn a_child_in_a_session_of_its_own_is_stopped_with_its_own() {
    // While its output is read, and once it has closed it.
    for closed in ["", "exec >&- 2>&-; "] {
        let fx = Linked::checkout();
        let (pid, below) = (fx.at("pid"), fx.at("below"));
        let script = format!(
            "{closed}trap '' TERM\n/bin/sleep 30 & echo $! > '{below}'\n\
             echo $$ > '{pid}'; wait; /bin/sleep 30"
        );
        ssh(&fx, &script);
        let child = start(&mut fx.command(".", &["new", "foo"]));
        let pids = [&pid, &below].map(|file| written(file));
        ctrl_c(&child);
        interrupted(child);
        assert!(pids.into_iter().all(gone), "{closed:?}");
        assert!(!fs::exists(fx.at("foo-local")).unwrap());
    }
}

#[test]
fn what_a_child_that_ends_with_the_command_leaves_is_stopped() {
    let fx = Linked::checkout();
    let below = fx.at("below");
    // The sleep lets the command's checks on it grow far enough apart that
    // the next one finds it ended and the SIGINT come.
    let script = format!(
        "exec >&- 2>&-\n/bin/sleep 30 & echo $! > '{below}'\n\
         /bin/sleep 0.3; kill -INT $PPID"
    );
    ssh(&fx, &script);
    let child = start(&mut fx.command(".", &["new", "foo"]));
    let below = written(&below);
    interrupted(child);
    assert!(gone(below));
}

#[test]
fn a_sidecar_being_made_is_removed() {
    let fx = Linked::checkout();
    let pid = fx.at("pid");
    fx.identify();
    fx.hook(
        "pre-commit",
        &format!("echo $$ > '{pid}'\nexec /bin/sleep 30"),
    );
    let child = start(&mut fx.command(".", &["new", "foo"]));
    let hook = written(&pid);
    assert!(fs::exists(fx.at("foo-local/config.md")).unwrap());
    ctrl_c(&child);
    interrupted(child);
    assert!(gone(hook));
    assert!(!fs::exists(fx.at("foo-local")).unwrap());
}

#[test]
fn git_removes_its_lock_file_when_only_the_command_is_interrupted() {
    let fx = Linked::checkout();
    let pid = fx.at("pid");
    // Stands for a Git that holds a lock: it removes it on SIGTERM.
    let first = format!(
        "case \"$*\" in *worktree*) trap '/bin/rm -f \"$0.lock\"; exit 1' TERM\n\
         : > \"$0.lock\"; echo $$ > '{pid}'; while :; do /bin/sleep 0.05; done;; esac"
    );
    let git = fx.git_after("wrapped", &first);
    let child = start(
        fx.command(".", &["new", "foo"])
            .env("PATH", format!("{git}:{}", fx.at("bin"))),
    );
    let holder = written(&pid);
    // SAFETY: a plain system call on a child not yet reaped.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    interrupted(child);
    assert!(gone(holder));
    assert!(!fs::exists(fx.at("wrapped/git.lock")).unwrap());
}

#[test]
fn a_finished_sidecar_stays_while_the_link_waits_for_the_lock() {
    let fx = Linked::checkout();
    let lock = fx.at("foo/.git/oss-sidecar/lock");
    put(&lock, "");
    let held = File::open(&lock).unwrap();
    oss_sidecar::fsx::lock_exclusive(&held).unwrap();
    // The link's first question, once the sidecar has its commit.
    let (commits, asked) = (fx.at("foo-local/.git/logs/HEAD"), fx.at("asked"));
    let first = format!(
        "case \"$*\" in *--git-common-dir) [ ! -f '{commits}' ] || echo 1 > '{asked}';; esac"
    );
    let git = fx.git_after("wrapped", &first);
    let mut command = fx.command(".", &["new", "foo"]);
    fx.identify();
    let child = start(command.env("PATH", format!("{git}:{}", fx.at("bin"))));
    written(&asked);
    // Time to come to the lock, though SIGINT does the same before it.
    std::thread::sleep(Duration::from_millis(300));
    ctrl_c(&child);
    interrupted(child);
    let log = fx.git(&["-C", "foo-local", "log", "--format=%s"]);
    assert_eq!(log, "chore: initialize sidecar");
    assert!(!fs::exists(fx.at("foo/GEMINI.md")).unwrap());
}

#[test]
fn a_visibility_check_ends_with_its_gh_and_nothing_is_written() {
    let fx = Linked::checkout();
    fx.git(&["init", "-q", "foo-local"]);
    put(&fx.at("foo-local/config.md"), "x\n");
    let url = "https://github.com/me/foo-local";
    fx.git(&["-C", "foo-local", "remote", "add", "origin", url]);
    let pid = fx.at("pid");
    let gh = format!("#!/bin/sh\necho $$ > '{pid}'\nexec /bin/sleep 30\n");
    executable(&fx.at("bin/gh"), &gh, 0o755);
    let child = start(&mut fx.command(".", &["adopt", "foo-local", "foo"]));
    let gh = written(&pid);
    ctrl_c(&child);
    interrupted(child);
    assert!(gone(gh));
    let status = fx.git(&["-C", "foo-local", "status", "--porcelain", "-uall"]);
    assert_eq!(status, "?? config.md");
}

#[test]
fn a_command_started_with_sigint_ignored_goes_on() {
    let fx = Linked::checkout();
    let pid = fx.at("pid");
    ssh(
        &fx,
        &format!("echo $$ > '{pid}'; /bin/sleep 0.3; printf 'hostname github.com\\n'"),
    );
    let mut command = fx.command(".", &["new", "foo"]);
    fx.identify();
    // SAFETY: signal is async-signal-safe, and nothing else runs.
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_IGN);
            Ok(())
        });
    }
    let child = start(&mut command);
    written(&pid);
    ctrl_c(&child);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(fs::exists(fx.at("foo-local")).unwrap());
}

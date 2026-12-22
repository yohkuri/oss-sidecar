//! Ctrl-C during a command: the exit status, the child it was waiting for,
//! and what it leaves.

mod support;

use std::fs::{self, File};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use support::executable;
use support::linked::{Linked, put};

/// The checkout `foo`, with no sidecar beside it, whose remote names the
/// SSH alias `gh`.
fn checkout() -> Linked {
    let fx = Linked::unlinked();
    fs::remove_dir_all(fx.at("foo-local")).unwrap();
    let url = "gh:example/foo.git";
    fx.git(&["-C", "foo", "remote", "set-url", "origin", url]);
    ssh(&fx, "printf 'hostname github.com\\nport 22\\n'");
    fx
}

/// A Git config with which Git can commit, with its hooks in `hooks`.
fn identity(fx: &Linked, hooks: &str) -> String {
    let config = fx.at("home/.gitconfig");
    let user = "[user]\n\tname = a\n\temail = a@example.com\n";
    put(&config, format!("{user}[core]\n\thooksPath = {hooks}\n"));
    config
}

/// Makes `ssh` the shell script `body`.
fn ssh(fx: &Linked, body: &str) {
    executable(&fx.at("bin/ssh"), &format!("#!/bin/sh\n{body}\n"), 0o755);
}

/// The number that a script of the test writes to the file `name`, once it
/// has.
fn written(fx: &Linked, name: &str) -> i32 {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let text = fs::read_to_string(fx.at(name)).unwrap_or_default();
        if let Ok(number) = text.trim().parse() {
            return number;
        }
        assert!(Instant::now() < end, "nothing written to {name}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn gone(pid: i32) -> bool {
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
    let end = Instant::now() + Duration::from_secs(5);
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
        let fx = checkout();
        let (pid, below) = (fx.at("pid"), fx.at("below"));
        let script = format!(
            "{closed}trap '' TERM\n/bin/sleep 30 & echo $! > '{below}'\n\
             echo $$ > '{pid}'; wait; /bin/sleep 30"
        );
        ssh(&fx, &script);
        let child = start(&mut fx.command(".", &["new", "foo"]));
        let pids = ["pid", "below"].map(|name| written(&fx, name));
        ctrl_c(&child);
        interrupted(child);
        assert!(pids.into_iter().all(gone), "{closed:?}");
        assert!(!fs::exists(fx.at("foo-local")).unwrap());
    }
}

#[test]
fn a_sidecar_being_made_is_removed() {
    let fx = checkout();
    let (hooks, pid) = (fx.at("hooks"), fx.at("pid"));
    fs::create_dir(&hooks).unwrap();
    let hook = format!("#!/bin/sh\necho $$ > '{pid}'\nexec /bin/sleep 30\n");
    executable(&format!("{hooks}/pre-commit"), &hook, 0o755);
    let mut command = fx.command(".", &["new", "foo"]);
    let child = start(command.env("GIT_CONFIG_GLOBAL", identity(&fx, &hooks)));
    let hook = written(&fx, "pid");
    assert!(fs::exists(fx.at("foo-local/config.md")).unwrap());
    ctrl_c(&child);
    interrupted(child);
    assert!(gone(hook));
    assert!(!fs::exists(fx.at("foo-local")).unwrap());
}

#[test]
fn git_removes_its_lock_file_when_only_the_command_is_interrupted() {
    let fx = checkout();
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
    let holder = written(&fx, "pid");
    // SAFETY: a plain system call on a child not yet reaped.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    interrupted(child);
    assert!(gone(holder));
    assert!(!fs::exists(fx.at("wrapped/git.lock")).unwrap());
}

#[test]
fn a_finished_sidecar_stays_while_the_link_waits_for_the_lock() {
    let fx = checkout();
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
    command.env("GIT_CONFIG_GLOBAL", identity(&fx, "/dev/null"));
    let child = start(command.env("PATH", format!("{git}:{}", fx.at("bin"))));
    written(&fx, "asked");
    // Time to come to the lock, though SIGINT does the same before it.
    std::thread::sleep(Duration::from_millis(300));
    ctrl_c(&child);
    interrupted(child);
    let log = fx.git(&["-C", "foo-local", "log", "--format=%s"]);
    assert_eq!(log, "chore: initialize sidecar");
    assert!(!fs::exists(fx.at("foo/GEMINI.md")).unwrap());
}

#[test]
fn a_command_started_with_sigint_ignored_goes_on() {
    let fx = checkout();
    let pid = fx.at("pid");
    ssh(
        &fx,
        &format!("echo $$ > '{pid}'; /bin/sleep 0.3; printf 'hostname github.com\\n'"),
    );
    let mut command = fx.command(".", &["new", "foo"]);
    command.env("GIT_CONFIG_GLOBAL", identity(&fx, "/dev/null"));
    // SAFETY: signal is async-signal-safe, and nothing else runs.
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_IGN);
            Ok(())
        });
    }
    let child = start(&mut command);
    written(&fx, "pid");
    ctrl_c(&child);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(fs::exists(fx.at("foo-local")).unwrap());
}

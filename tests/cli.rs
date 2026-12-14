//! The command line as a user or a script meets it: what it accepts, where
//! its output goes and how it exits.

mod support;

use std::os::unix::process::CommandExt;
use std::process::{Command, Output, Stdio};

use support::TestDir;

fn oss_sidecar() -> Command {
    Command::new(env!("CARGO_BIN_EXE_oss-sidecar"))
}

fn run(args: &[&str]) -> Output {
    oss_sidecar().args(args).output().unwrap()
}

fn version_line() -> String {
    format!("oss-sidecar {}\n", env!("CARGO_PKG_VERSION"))
}

#[test]
fn version_prints_the_name_and_the_package_version() {
    // argparse in the Python version takes unique prefixes of --version too,
    // and prints the version as soon as it reads the option.
    let accepted: [&[&str]; 5] = [
        &["--version"],
        &["--vers"],
        &["--v"],
        &["--version", "other"],
        &["--version", "--x"],
    ];
    for args in accepted {
        let out = run(args);
        assert!(out.status.success(), "{args:?}: {:?}", out.status);
        assert_eq!(String::from_utf8(out.stdout).unwrap(), version_line());
        assert!(out.stderr.is_empty(), "{args:?}");
    }
}

#[test]
fn help_goes_to_stdout() {
    let helped: [&[&str]; 4] = [&["--help"], &["-h"], &["setup", "--help"], &["--he"]];
    for args in helped {
        let out = run(args);
        assert!(out.status.success(), "{args:?}: {:?}", out.status);
        assert!(
            String::from_utf8(out.stdout).unwrap().contains("Usage:"),
            "{args:?}"
        );
        assert!(out.stderr.is_empty(), "{args:?}");
    }
}

#[test]
fn a_usage_error_exits_2_on_stderr() {
    let rejected: [&[&str]; 11] = [
        &[],
        &["-V"],
        &["--"],
        &["--x"],
        &["--version=x"],
        &["help"],
        &["where"],
        &["set"],
        &["setup"],
        &["setup", "cl"],
        &["setup", "claude", "--x"],
    ];
    for args in rejected {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(!out.stderr.is_empty(), "{args:?}");
    }
}

/// The exit status of `args` with nobody to read stdout, and its stderr.
fn without_reader(args: &[&str]) -> (Option<i32>, String) {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = oss_sidecar()
        .args(args)
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    (out.status.code(), String::from_utf8(out.stderr).unwrap())
}

#[test]
fn output_with_nobody_to_read_it_exits_2_quietly() {
    let dir = TestDir::new();
    let exe = format!("{}/oss-sidecar", dir.path());
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_oss-sidecar"), &exe).unwrap();
    for args in [
        vec!["--version"],
        vec!["--help"],
        vec!["setup", "codex", "--exe", &exe],
        vec!["setup", "git", "--exe", &exe],
    ] {
        assert_eq!(without_reader(&args), (Some(2), String::new()), "{args:?}");
    }
    // A diagnostic nobody reads still exits 2, with nothing on stdout.
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = oss_sidecar()
        .args(["setup", "codex", "--exe", "/nonexistent/oss-sidecar"])
        .stderr(writer)
        .output()
        .unwrap();
    assert_eq!((out.status.code(), out.stdout), (Some(2), vec![]));
}

#[test]
fn a_closed_stdout_is_not_an_error() {
    let out = Command::new("/bin/sh")
        .args(["-c", r#"exec "$0" --version >&-"#])
        .arg(env!("CARGO_BIN_EXE_oss-sidecar"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty(), "{out:?}");
}

/// A directory with `oss-sidecar` in it, a home and a fake `git` that
/// reports `version`, for `setup` to find on PATH.
struct Setup {
    dir: TestDir,
}

impl Setup {
    fn new(git_version: &str) -> Setup {
        let dir = TestDir::new();
        let bin = format!("{}/bin", dir.path());
        std::fs::create_dir(&bin).unwrap();
        std::fs::create_dir(format!("{}/home", dir.path())).unwrap();
        std::os::unix::fs::symlink(
            env!("CARGO_BIN_EXE_oss-sidecar"),
            format!("{bin}/oss-sidecar"),
        )
        .unwrap();
        let git = format!("#!/bin/sh\necho 'git version {git_version}'\n");
        support::executable(&format!("{bin}/git"), &git, 0o755);
        Setup { dir }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = oss_sidecar();
        command
            .args(args)
            .current_dir(self.dir.path())
            .env("PATH", format!("{}/bin", self.dir.path()))
            .env("HOME", format!("{}/home", self.dir.path()));
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }
}

#[test]
fn setup_registers_the_oss_sidecar_on_path() {
    let fx = Setup::new("2.54.0");
    let out = fx.run(&["setup", "codex"]);
    assert!(out.status.success(), "{out:?}");
    let json = String::from_utf8(out.stdout).unwrap();
    let exe = format!("{}/bin/oss-sidecar", fx.dir.path());
    assert!(
        json.contains(&format!("exec {exe} hook codex Stop")),
        "{json}"
    );
    // An unambiguous prefix of --exe.
    let out = fx.run(&["setup", "codex", "--e", &exe]);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), json);
    // An empty --exe is none; a repeated one takes the last.
    let out = fx.run(&["setup", "codex", "--exe", ""]);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), json);
    let out = fx.run(&["setup", "codex", "--exe", "/nonexistent", "--exe", &exe]);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), json);
    // A relative path with a slash, from the working directory.
    let out = fx.run(&["setup", "codex", "--exe", "bin/oss-sidecar"]);
    let json = String::from_utf8(out.stdout).unwrap();
    assert!(
        json.contains("/bin/oss-sidecar hook codex Stop\""),
        "{json}"
    );
}

#[test]
fn setup_writes_a_path_under_home_from_home() {
    let fx = Setup::new("2.54.0");
    let home = format!("{}/home", fx.dir.path());
    std::fs::create_dir(format!("{home}/bin")).unwrap();
    let exe = format!("{home}/bin/oss-sidecar");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_oss-sidecar"), &exe).unwrap();
    for args in [
        ["setup", "codex", "--exe", &exe],
        ["setup", "codex", "--exe", "~/bin/oss-sidecar"],
    ] {
        let out = fx.run(&args);
        let json = String::from_utf8(out.stdout).unwrap();
        assert!(
            json.contains("exec \\\"$HOME\\\"/bin/oss-sidecar hook codex Stop"),
            "{json}"
        );
    }
}

#[test]
fn setup_without_an_executable_says_how_to_name_one() {
    let fx = Setup::new("2.54.0");
    for agent in ["claude", "git"] {
        let out = fx
            .command(&["setup", agent])
            .env("PATH", "/nonexistent")
            .output();
        let out = out.unwrap();
        assert_eq!(out.status.code(), Some(2), "{agent}");
        let git_first = "oss-sidecar setup: git --version in /: could not start:";
        let err = String::from_utf8(out.stderr).unwrap();
        if agent == "git" {
            // Git is asked first, as in Python.
            assert!(err.starts_with(git_first), "{err}");
        } else {
            assert_eq!(
                err,
                "oss-sidecar setup: oss-sidecar is not on PATH; pass --exe with its path\n"
            );
        }
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn setup_git_follows_the_git_version() {
    for (version, old) in [("2.54.0", false), ("2.50.1 (Apple Git-155)", true)] {
        let out = Setup::new(version).run(&["setup", "git"]);
        assert!(out.status.success(), "{out:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(stdout.starts_with("# pre-commit\n"), old, "{version}");
        assert_eq!(
            stdout.starts_with("[hook \"oss-sidecar-pre-commit\"]\n"),
            !old
        );
        assert_eq!(
            stderr.starts_with("oss-sidecar setup: this Git is older than 2.54 "),
            old
        );
        assert_eq!(stderr.is_empty(), !old);
    }
    let out = Setup::new("x").run(&["setup", "git"]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(
        err,
        "oss-sidecar setup: cannot read the Git version from 'git version x'\n"
    );
}

// Linux reaps the children of a process that ignores SIGCHLD itself;
// macOS leaves them to wait for, so there this passes either way.
#[test]
fn an_ignored_sigchld_does_not_hide_how_git_ended() {
    let fx = Setup::new("2.54.0");
    let mut command = fx.command(&["setup", "git"]);
    // SAFETY: setting a signal's disposition is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGCHLD, libc::SIG_IGN);
            Ok(())
        });
    }
    let out = command.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.starts_with(b"[hook "));
}

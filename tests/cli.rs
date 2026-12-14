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
    let accepted: &[&[&str]] = &[
        &["--version"],
        &["--vers"],
        &["--v"],
        &["--version", "other"],
        &["--version", "--x"],
    ];
    for &args in accepted {
        let out = run(args);
        assert!(out.status.success(), "{args:?}: {:?}", out.status);
        assert_eq!(String::from_utf8(out.stdout).unwrap(), version_line());
        assert!(out.stderr.is_empty(), "{args:?}");
    }
}

#[test]
fn help_goes_to_stdout() {
    let helped: &[&[&str]] = &[&["--help"], &["-h"], &["setup", "--help"], &["--he"]];
    for &args in helped {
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
fn no_tip_names_a_way_that_does_not_work() {
    // clap would say "to pass '-x' as a value, use '-- -x'", which setup
    // rejects too; --exe=-x is the way.
    let out = run(&["setup", "codex", "--exe", "-x"]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(!err.contains("tip:") && !err.contains("-- -x"), "{err}");
}

#[test]
fn a_usage_error_exits_2_on_stderr() {
    let rejected: &[&[&str]] = &[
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
    for &args in rejected {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(!out.stderr.is_empty(), "{args:?}");
    }
}

/// The exit status of `command` with nobody to read stdout, and its
/// stderr.
fn without_reader(mut command: Command) -> (Option<i32>, String) {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = command
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    (out.status.code(), String::from_utf8(out.stderr).unwrap())
}

#[test]
fn output_with_nobody_to_read_it_exits_2_quietly() {
    let fx = Setup::new("2.54.0");
    let quiet: &[&[&str]] = &[
        &["--version"],
        &["--help"],
        &["setup", "codex"],
        &["setup", "git"],
    ];
    for &args in quiet {
        assert_eq!(
            without_reader(fx.command(args)),
            (Some(2), String::new()),
            "{args:?}"
        );
    }
    // What an old Git needs to know still goes to stderr, as in Python.
    let (code, stderr) = without_reader(Setup::new("2.50.1").command(&["setup", "git"]));
    assert_eq!(code, Some(2));
    assert!(
        stderr.starts_with("oss-sidecar setup: this Git is older"),
        "{stderr}"
    );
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
/// reports `version` and logs where it ran and its arguments, for `setup`
/// to find on PATH.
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
        let git = format!(
            "#!/bin/sh\necho \"$PWD|$*\" >> {}/git.log\necho 'git version {git_version}'\n",
            dir.path()
        );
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

    /// The executable at $HOME/.local/bin/sidecar, where the registration
    /// vectors have it.
    fn in_home(&self) -> String {
        let bin = format!("{}/home/.local/bin", self.dir.path());
        std::fs::create_dir_all(&bin).unwrap();
        let exe = format!("{bin}/sidecar");
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_oss-sidecar"), &exe).unwrap();
        exe
    }

    /// Where the fake `git` ran and with what, a line a call.
    fn git_calls(&self) -> Vec<String> {
        let log = std::fs::read_to_string(format!("{}/git.log", self.dir.path()));
        log.map_or_else(
            |_| Vec::new(),
            |log| log.lines().map(String::from).collect(),
        )
    }
}

#[test]
fn setup_prints_what_python_prints() {
    // The vectors register $HOME/.local/bin/sidecar, which the snippet
    // writes from $HOME whatever the home is.
    let rows = support::rows("registration.json");
    let expected = |name: &str| rows[name]["expected"].as_str().expect("a string");
    let fx = Setup::new("2.54.0");
    let exe = fx.in_home();
    for (target, name) in [
        ("claude", "claude"),
        ("codex", "codex"),
        ("antigravity", "antigravity"),
        ("git", "config"),
    ] {
        let out = fx.run(&["setup", target, "--exe", &exe]);
        assert!(out.status.success(), "{target}: {out:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            expected(name),
            "{target}"
        );
        assert!(out.stderr.is_empty(), "{target}");
    }
    // Git is asked its version once, from /, through the runner's options.
    let version = "/|--no-optional-locks -c core.fsmonitor=false --version";
    assert_eq!(fx.git_calls(), [version]);

    let old = Setup::new("2.50.1");
    let exe = old.in_home();
    let out = old.run(&["setup", "git", "--exe", &exe]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected("scripts"));
    let note = rows["old_git"]["expected"]["stderr"].as_str().unwrap();
    // The prefix names the new command (X3).
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        format!("oss-{note}")
    );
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
    // A bare name is looked up on PATH, whatever the default is.
    std::os::unix::fs::symlink(
        env!("CARGO_BIN_EXE_oss-sidecar"),
        format!("{}/bin/sidecar", fx.dir.path()),
    )
    .unwrap();
    let out = fx.run(&["setup", "codex", "--exe", "sidecar"]);
    let named = String::from_utf8(out.stdout).unwrap();
    let sidecar = format!("exec {}/bin/sidecar hook codex Stop", fx.dir.path());
    assert!(named.contains(&sidecar), "{named}");
    // An unambiguous prefix of --exe, an empty --exe, which is none, and a
    // repeated one, which takes the last.
    let same: &[&[&str]] = &[
        &["--e", &exe],
        &["--exe", ""],
        &["--exe", "/nonexistent", "--exe", &exe],
    ];
    for &options in same {
        let out = fx.run(&[&["setup", "codex"], options].concat());
        assert_eq!(String::from_utf8(out.stdout).unwrap(), json, "{options:?}");
    }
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
    let rows = support::rows("registration.json");
    let fx = Setup::new("2.54.0");
    let exe = fx.in_home();
    for named in [exe.as_str(), "~/.local/bin/sidecar"] {
        let out = fx.run(&["setup", "codex", "--exe", named]);
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            rows["codex"]["expected"],
            "{named}"
        );
    }
    // Any path under HOME, not only the one the vectors register.
    let bin = format!("{}/home/bin", fx.dir.path());
    std::fs::create_dir(&bin).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_oss-sidecar"), format!("{bin}/x")).unwrap();
    let out = fx.run(&["setup", "codex", "--exe", "~/bin/x"]);
    let json = String::from_utf8(out.stdout).unwrap();
    assert!(
        json.contains(r#"exec \"$HOME\"/bin/x hook codex Stop"#),
        "{json}"
    );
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

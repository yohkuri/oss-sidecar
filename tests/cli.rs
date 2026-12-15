//! The command line as a user or a script meets it: what it accepts, where
//! its output goes and how it exits.

mod support;

use std::os::unix::process::CommandExt;
use std::process::{Command, Output, Stdio};

use oss_sidecar::base::which::which;
use oss_sidecar::modules::handoff::{DIR, note_path};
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
        &["where", "st"],
        &["where", "help"],
        &["where", "store", "/somewhere"],
        &["where", "public", "/one", "/two"],
        &["handoff"],
        &["handoff", "other"],
        &["handoff", "check", "main"],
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

/// A checkout of github.com/example/foo in `foo`, linked to the sidecar
/// `foo-local` beside it, for commands with the real Git. Only `bin` is on
/// their PATH, which holds Git and what a test puts there, so no ghq of the
/// machine's.
struct Linked {
    _dir: TestDir,
    root: String,
}

impl Linked {
    fn new() -> Linked {
        let dir = TestDir::new();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let root = root.to_str().unwrap().to_owned();
        let fx = Linked { _dir: dir, root };
        std::fs::create_dir(fx.at("home")).unwrap();
        std::fs::create_dir(fx.at("bin")).unwrap();
        let git = std::fs::canonicalize(which("git", None).unwrap()).unwrap();
        std::os::unix::fs::symlink(git, fx.at("bin/git")).unwrap();
        fx.git(&["init", "-q", "-b", "main", "foo"]);
        let origin = "https://github.com/example/foo.git";
        fx.git(&["-C", "foo", "remote", "add", "origin", origin]);
        fx.git(&["init", "-q", "foo-local"]);
        std::fs::create_dir(fx.at("foo-local/.sidecar")).unwrap();
        fx.manifest(1, "");
        fx.link(&fx.at("foo-local"));
        fx
    }

    fn at(&self, name: &str) -> String {
        format!("{}/{name}", self.root)
    }

    fn link(&self, store: &str) {
        self.git(&["-C", "foo", "config", "oss-sidecar.store", store]);
    }

    /// Writes the sidecar's manifest, with `rest` after what it must hold.
    fn manifest(&self, version: u32, rest: &str) {
        let text = format!("version = {version}\npublic = \"github.com/example/foo\"\n{rest}");
        std::fs::write(self.at("foo-local/.sidecar/manifest.toml"), text).unwrap();
    }

    fn isolated(&self, mut command: Command) -> Command {
        for (key, _) in std::env::vars_os() {
            if key.to_str().is_some_and(|key| key.starts_with("GIT_")) {
                command.env_remove(key);
            }
        }
        command
            .current_dir(&self.root)
            .env("PATH", self.at("bin"))
            .env("HOME", self.at("home"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", &self.root);
        command
    }

    /// What Git prints, without the line feed at its end.
    fn git(&self, args: &[&str]) -> String {
        let mut git = self.isolated(Command::new("git"));
        let (code, out, err) = told(git.args(args));
        assert_eq!(code, Some(0), "{args:?}: {err}");
        out.trim_end().to_owned()
    }

    /// A clone of `url`, or a repository without a remote, at `path`.
    fn clone(&self, path: &str, url: Option<&str>) -> String {
        self.git(&["init", "-q", path]);
        if let Some(url) = url {
            self.git(&["-C", path, "remote", "add", "origin", url]);
        }
        self.at(path)
    }

    /// A ghq that has `root` as its one root, beside one that holds
    /// nothing, and lists `paths`.
    fn ghq(&self, root: &str, paths: &[&str]) {
        let script = format!(
            "#!/bin/sh\ncase \"$*\" in\n'root --all') printf '%s\\n' /nonexistent '{root}';;\n\
             'list -p') printf '%s\\n' '{}';;\n*) exit 64;;\nesac\n",
            paths.join("' '")
        );
        support::executable(&self.at("bin/ghq"), &script, 0o755);
    }

    /// Puts a Git first on the PATH of `command` that fails with `no` when
    /// its arguments hold `failing`.
    fn break_git(&self, command: &mut Command, failing: &str) {
        std::fs::create_dir(self.at("broken")).unwrap();
        let script = format!(
            "#!/bin/sh\ncase \"$*\" in *'{failing}'*) echo no >&2; exit 128;; esac\nexec '{}' \"$@\"\n",
            self.at("bin/git")
        );
        support::executable(&self.at("broken/git"), &script, 0o755);
        let path = format!("{}:{}", self.at("broken"), self.at("bin"));
        command.env("PATH", path);
    }

    /// Runs `command` with a Git that writes the shell word `shown` a line a
    /// call, and returns those lines.
    fn git_calls(&self, command: &mut Command, shown: &str) -> String {
        let (spy, log) = (self.at("spy"), self.at("spy/log"));
        std::fs::create_dir(&spy).unwrap();
        let script = format!(
            "#!/bin/sh\necho \"{shown}\" >> '{log}'\nexec '{}' \"$@\"\n",
            self.at("bin/git")
        );
        support::executable(&self.at("spy/git"), &script, 0o755);
        let (code, _, err) = told(command.env("PATH", &spy));
        assert_eq!(code, Some(0), "{err}");
        let calls = std::fs::read_to_string(&log).unwrap();
        std::fs::remove_dir_all(&spy).unwrap();
        calls
    }

    /// The command line `args` to run in `cwd`.
    fn command(&self, cwd: &str, args: &[&str]) -> Command {
        let mut command = self.isolated(oss_sidecar());
        command.args(args).current_dir(self.at(cwd));
        command
    }

    /// The exit status, stdout and stderr of `args` run in `cwd`.
    fn run(&self, cwd: &str, args: &[&str]) -> (Option<i32>, String, String) {
        told(&mut self.command(cwd, args))
    }

    /// The exit status, stdout and stderr of `where store` run in `cwd`.
    fn where_store(&self, cwd: &str) -> (Option<i32>, String, String) {
        self.run(cwd, &["where", "store"])
    }

    /// Asserts that `where store` in the checkout fails, as `why` says.
    fn refused(&self, why: &str) {
        let line = format!("oss-sidecar where: {why}\n");
        let want = (Some(2), String::new(), line);
        assert_eq!(self.where_store("foo"), want);
    }
}

fn told(command: &mut Command) -> (Option<i32>, String, String) {
    let out = command.output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

#[test]
fn where_store_prints_the_sidecars_root() {
    let fx = Linked::new();
    std::fs::create_dir(fx.at("foo/sub")).unwrap();
    std::fs::create_dir(fx.at("foo-local/sub")).unwrap();
    fx.git(&["-C", "foo", "worktree", "add", "-q", "--orphan", "../topic"]);
    let want = (Some(0), fx.at("foo-local\n"), String::new());
    for cwd in ["foo", "foo/sub", "topic", "foo-local", "foo-local/sub"] {
        assert_eq!(fx.where_store(cwd), want, "{cwd}");
    }
    // In the sidecar, the manifest only has to be there.
    fx.manifest(1, "[handoff]\n");
    assert_eq!(fx.where_store("foo-local"), want);
}

#[test]
fn where_store_outside_a_linked_checkout_fails() {
    let fx = Linked::new();
    fx.git(&["init", "-q", "other"]);
    // Not yet a sidecar without the manifest itself.
    std::fs::create_dir(fx.at("other/.sidecar")).unwrap();
    for cwd in ["home", "other", "foo/.git"] {
        let line = format!(
            "oss-sidecar where: {} is neither a sidecar nor a linked checkout\n",
            fx.at(cwd)
        );
        assert_eq!(fx.where_store(cwd), (Some(2), String::new(), line));
    }
}

#[test]
fn where_store_checks_the_link() {
    let fx = Linked::new();
    let broken = |why: &str| {
        fx.refused(&format!(
            "the link does not check out: {why}; run oss-sidecar doctor"
        ));
    };
    // It would lead to the sidecar from here, but not from everywhere.
    fx.link("../foo-local");
    broken("the link ../foo-local is not an absolute path");
    fx.link(&fx.at("moved"));
    broken(&format!(
        "{}/.sidecar/manifest.toml: no manifest",
        fx.at("moved")
    ));
    fx.link(&fx.at("foo-local"));
    fx.manifest(1, "[handoff]\n");
    broken("[handoff] sections must be three non-empty, one-line strings");
    fx.manifest(2, "");
    let (code, out, err) = fx.where_store("foo");
    assert_eq!((code, out), (Some(2), String::new()));
    assert!(
        err.contains("check out: manifest version 2 is newer"),
        "{err}"
    );
    // Git's failure says nothing about the link.
    fx.manifest(1, "");
    let mut command = fx.command("foo", &["where", "store"]);
    fx.break_git(&mut command, "worktree list");
    let (code, out, err) = told(&mut command);
    let want = "oss-sidecar where: git worktree list --porcelain -z: no\n";
    assert_eq!((code, out.as_str(), err.as_str()), (Some(2), "", want));
}

#[test]
fn where_refuses_an_old_git() {
    let out = Setup::new("2.44.1").run(&["where", "store"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "oss-sidecar where: Git 2.44.1 is too old; oss-sidecar needs Git 2.45 or later\n"
    );
}

const NO_GHQ: &str = "ghq is not installed; looked only beside the sidecar\n";

#[test]
fn where_public_prints_the_root_of_the_checkout() {
    let fx = Linked::new();
    std::fs::create_dir(fx.at("foo/sub")).unwrap();
    fx.git(&["-C", "foo", "worktree", "add", "-q", "--orphan", "../topic"]);
    fx.clone("other", None);
    // Any worktree's own root, linked or not.
    for (cwd, top) in [("foo/sub", "foo"), ("topic", "topic"), ("other", "other")] {
        let want = (Some(0), fx.at(top) + "\n", String::new());
        assert_eq!(fx.run(cwd, &["where", "public"]), want, "{cwd}");
    }
    let want = (Some(0), fx.at("foo\n"), NO_GHQ.to_owned());
    assert_eq!(fx.run("foo-local", &["where", "public"]), want);
    let want = (
        Some(2),
        String::new(),
        format!(
            "oss-sidecar where: {} is neither a sidecar nor inside a checkout\n",
            fx.at("home")
        ),
    );
    assert_eq!(fx.run("home", &["where", "public"]), want);
}

#[test]
fn where_public_checks_the_checkout_given() {
    let fx = Linked::new();
    std::fs::create_dir(fx.at("foo/sub")).unwrap();
    fx.clone("other", Some("https://github.com/example/other.git"));
    let public = |cwd: &str, checkout: &str| fx.run(cwd, &["where", "public", checkout]);
    let want = (Some(0), fx.at("foo\n"), String::new());
    // Against the sidecar the command runs in, or else the checkout's own.
    for cwd in ["foo-local", "home", "other"] {
        assert_eq!(public(cwd, "../foo/sub"), want, "{cwd}");
    }
    let refused = |cwd: &str, checkout: &str, why: String| {
        let line = format!("oss-sidecar where: {why}\n");
        assert_eq!(public(cwd, checkout), (Some(2), String::new(), line));
    };
    refused("foo-local", "gone", "gone is not a directory".to_owned());
    let outside = "../home is not inside a Git working tree".to_owned();
    refused("foo-local", "../home", outside);
    let other = fx.at("other");
    let mismatch = format!("{other}: no remote matches github.com/example/foo");
    refused("foo-local", "../other", mismatch);
    let unlinked = "../other is neither a sidecar nor a linked checkout".to_owned();
    refused("foo", "../other", unlinked);
    let sidecar = format!("{} is a sidecar, not a checkout", fx.at("foo-local"));
    refused("foo", "../foo-local", sidecar);
    // `..` after a symlink is where it leads, not where it is.
    let origin = "https://github.com/example/foo.git";
    let far = fx.clone("far/foo", Some(origin));
    std::fs::create_dir(fx.at("far/sub")).unwrap();
    std::os::unix::fs::symlink(fx.at("far/sub"), fx.at("jump")).unwrap();
    let want_far = (Some(0), far + "\n", String::new());
    assert_eq!(public("foo-local", "../jump/../foo"), want_far);
    // The remotes are listed once, through the link too.
    for cwd in ["foo-local", "home"] {
        let mut command = fx.command(cwd, &["where", "public", "../foo"]);
        let calls = fx.git_calls(&mut command, "$*");
        let listed = calls.lines().filter(|call| call.ends_with(" remote"));
        assert_eq!(listed.count(), 1, "{cwd}: {calls}");
    }
    // The link leads to the manifest, so it has to hold.
    fx.link("../foo-local");
    let (code, out, err) = public("home", "../foo");
    assert_eq!((code, out), (Some(2), String::new()));
    assert!(err.contains("the link does not check out"), "{err}");
    assert_eq!(public("foo-local", "../foo"), want);
}

#[test]
fn where_public_finds_the_checkout_under_a_ghq_root() {
    let fx = Linked::new();
    std::fs::remove_dir_all(fx.at("foo")).unwrap();
    let root = fx.at("ghq");
    let found = |count: u32| {
        (
            Some(2),
            String::new(),
            format!("oss-sidecar where: found {count} checkouts of github.com/example/foo\n"),
        )
    };
    let public = || fx.run("foo-local", &["where", "public"]);
    // Listed at another repository's place, so its remote is not asked.
    let elsewhere = fx.clone(
        "ghq/github.com/me/foo",
        Some("https://github.com/example/foo.git"),
    );
    // At the right place, but only a directory in a clone of it.
    let origin = "https://github.com/example/foo.git";
    let around = fx.clone("ghq/github.com/example", Some(origin));
    let inside = format!("{around}/foo");
    std::fs::create_dir(&inside).unwrap();
    fx.ghq(&root, &[&inside]);
    assert_eq!(public(), found(0));
    std::fs::remove_dir_all(around).unwrap();
    // At the right place, but another repository's.
    let path = "ghq/github.com/Example/foo";
    let clone = fx.clone(path, Some("https://github.com/example/bar.git"));
    fx.ghq(&root, &[&elsewhere, &clone, &fx.at("ghq/gone")]);
    assert_eq!(public(), found(0));
    let url = "git@github.com:example/foo.git";
    fx.git(&["-C", path, "remote", "set-url", "origin", url]);
    assert_eq!(public(), (Some(0), format!("{clone}\n"), String::new()));
    // Beside the sidecar by another name, alone and then listed as well:
    // still one.
    std::os::unix::fs::symlink(&clone, fx.at("foo")).unwrap();
    fx.ghq(&root, &[]);
    let want = (Some(0), format!("{clone}\n"), String::new());
    assert_eq!(public(), want);
    fx.ghq(&root, &[&clone]);
    assert_eq!(public(), (Some(0), format!("{clone}\n"), String::new()));
    // Another clone there makes two.
    std::fs::remove_file(fx.at("foo")).unwrap();
    fx.clone("foo", Some("https://github.com/example/foo.git"));
    assert_eq!(public(), found(2));
}

#[test]
fn where_public_tells_what_the_search_left_out() {
    let fx = Linked::new();
    let public = || fx.run("foo-local", &["where", "public"]);
    let none = "oss-sidecar where: found 0 checkouts of github.com/example/foo\n";
    let failed = "ghq failed; looked only beside the sidecar\n";
    let want = (Some(0), fx.at("foo\n"), failed.to_owned());
    // It fails, or prints a path that is not UTF-8.
    for body in ["exit 1", "printf '\\377\\n'"] {
        let script = format!("#!/bin/sh\n{body}\n");
        support::executable(&fx.at("bin/ghq"), &script, 0o755);
        assert_eq!(public(), want, "{body}");
    }
    // With a provisional binding too: only its path links such a checkout.
    fx.git(&["-C", "foo", "remote", "remove", "origin"]);
    let id = "github.com/example/foo";
    fx.git(&["-C", "foo", "config", "oss-sidecar.public", id]);
    let no_remote = format!(
        "{failed}{}: no remote, so it was left out of the search\n",
        fx.at("foo")
    );
    let want = (Some(2), String::new(), format!("{no_remote}{none}"));
    assert_eq!(public(), want);
    let want = (Some(0), fx.at("foo\n"), String::new());
    assert_eq!(fx.run("foo-local", &["where", "public", "../foo"]), want);
    // Git's failure ends the search, and the notes are still told.
    let mut command = fx.command("foo-local", &["where", "public"]);
    fx.break_git(&mut command, "=false remote");
    let line = format!("{failed}oss-sidecar where: git remote: no\n");
    assert_eq!(told(&mut command), (Some(2), String::new(), line));
}

const HANDOFF: &str = "[handoff]\nsections = [\"Next\", \"Dropped\", \"Done\"]\n";

/// [`Linked`] whose sidecar keeps notes and whose `main` has a commit.
struct Notes {
    fx: Linked,
    head: String,
}

impl Notes {
    fn new() -> Notes {
        let fx = Linked::new();
        fx.manifest(1, HANDOFF);
        let name = ["-c", "user.name=a", "-c", "user.email=a@example.com"];
        let commit = ["-C", "foo", "commit", "-q", "--allow-empty", "-m", "a"];
        fx.git(&[&name[..], &commit].concat());
        let head = fx.git(&["-C", "foo", "rev-parse", "HEAD"]);
        Notes { fx, head }
    }

    /// The sidecar's directory of notes.
    fn dir(&self) -> String {
        self.fx.at("foo-local/") + DIR
    }

    /// Where the note of `branch` is.
    fn path(&self, branch: &str) -> String {
        note_path(&self.fx.at("foo-local"), &format!("refs/heads/{branch}"))
    }

    /// Writes the note of `branch`, with `named` and `head` in its header.
    fn write(&self, branch: &str, named: &str, head: &str, body: &str) -> String {
        let path = self.path(branch);
        std::fs::create_dir_all(self.dir()).unwrap();
        let text = format!("branch: refs/heads/{named}\nhead: {head}\n\n{body}");
        std::fs::write(&path, text).unwrap();
        path
    }

    /// Asserts what `handoff check` in the checkout prints and exits with.
    fn checks(&self, code: i32, line: &str) {
        let want = (Some(code), format!("{line}\n"), String::new());
        assert_eq!(self.fx.run("foo", &["handoff", "check"]), want);
    }

    /// The exit status and stdout of `handoff lint` run in `cwd`.
    fn lint(&self, cwd: &str) -> (Option<i32>, String) {
        let (code, out, err) = self.fx.run(cwd, &["handoff", "lint"]);
        assert_eq!(err, "");
        (code, out)
    }

    /// Asserts that `handoff` fails in `cwd` with a line that holds `why`.
    fn refused(&self, cwd: &str, action: &str, why: &str) {
        let (code, out, err) = self.fx.run(cwd, &["handoff", action]);
        assert_eq!((code, out), (Some(2), String::new()), "{err}");
        assert!(err.starts_with("oss-sidecar handoff: "), "{err}");
        assert!(err.contains(why), "{err}");
    }
}

#[test]
fn handoff_check_gives_the_verdict_for_the_branchs_note() {
    let notes = Notes::new();
    let (fx, head) = (&notes.fx, notes.head.as_str());
    let path = notes.path("main");
    let missing = format!("missing  {path}: no note for refs/heads/main");
    notes.checks(1, &missing);
    notes.write("main", "main", head, "");
    notes.checks(0, &format!("fresh  {path}"));
    let old = "a".repeat(40);
    notes.write("main", "main", &old, "");
    let stale = format!(
        "stale  {path}: written for refs/heads/main at {old}; the worktree is on refs/heads/main at {head}"
    );
    notes.checks(1, &stale);
    std::fs::write(&path, "# Notes\n").unwrap();
    let stale = format!(
        "stale  {path}: written for (no branch) at (no head); the worktree is on refs/heads/main"
    );
    notes.checks(1, &stale);
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    notes.checks(2, &format!("unreadable  {path}: not a regular file"));
    fx.git(&["-C", "foo", "switch", "-q", "--detach"]);
    let top = fx.at("foo");
    let detached = format!("detached  {top}: HEAD is detached, so no branch's note applies");
    notes.checks(0, &detached);
    fx.git(&["-C", "foo", "switch", "-q", "--orphan", "new"]);
    let path = notes.write("new", "new", "unborn", "");
    let unborn = format!("unknown  {path}: the note and refs/heads/new are both unborn");
    notes.checks(0, &unborn);
    notes.write("new", "new", head, "");
    let stale = format!(
        "stale  {path}: written for refs/heads/new at {head}; the worktree is on refs/heads/new at unborn"
    );
    notes.checks(1, &stale);
}

#[test]
fn handoff_check_reads_head_only_for_the_branchs_own_note() {
    let notes = Notes::new();
    notes.fx.git(&["-C", "foo", "switch", "-q", "-c", "broken"]);
    let gone = "1".repeat(40) + "\n";
    std::fs::write(notes.fx.at("foo/.git/refs/heads/broken"), gone).unwrap();
    notes.write("broken", "broken", "unborn", "");
    let top = notes.fx.at("foo");
    notes.checks(2, &format!("no-head  {top}: HEAD names no readable commit"));
    let head = &notes.head;
    let path = notes.write("broken", "other", head, "");
    let stale = format!(
        "stale  {path}: written for refs/heads/other at {head}; the worktree is on refs/heads/broken"
    );
    notes.checks(1, &stale);
}

#[test]
fn handoff_needs_a_link_that_holds_and_the_handoff_table() {
    let notes = Notes::new();
    let fx = &notes.fx;
    notes.refused("foo-local", "check", "run it in a linked checkout");
    notes.refused("home", "lint", "is neither a sidecar nor a linked checkout");
    let table = "[handoff]\nsections = [\"a\"]\n";
    fx.manifest(1, table);
    notes.refused("foo-local", "lint", "[handoff] sections must be three");
    fx.manifest(1, &format!("{HANDOFF}max_section_lines = 0\n"));
    let limit = "max_section_lines must be a positive integer";
    notes.refused("foo-local", "lint", limit);
    for cwd in ["foo", "foo-local"] {
        fx.manifest(1, "");
        notes.refused(cwd, "lint", "no [handoff] table, so the sidecar keeps no");
        fx.manifest(2, HANDOFF);
        notes.refused(cwd, "lint", "upgrade oss-sidecar");
    }
    fx.manifest(1, "");
    notes.refused("foo", "check", "no [handoff] table");
    fx.manifest(2, HANDOFF);
    notes.refused("foo", "check", "upgrade oss-sidecar");
    // Another module's table is another command's concern.
    fx.manifest(1, &format!("{HANDOFF}[translations]\nlang = 1\n"));
    assert_eq!(notes.lint("foo").0, Some(0));
    let url = "https://github.com/example/other.git";
    fx.git(&["-C", "foo", "remote", "set-url", "origin", url]);
    for action in ["check", "lint"] {
        notes.refused("foo", action, "the link does not check out");
    }
}

#[test]
fn handoff_lint_reads_every_note() {
    let notes = Notes::new();
    let none = format!("none  {}/: no notes\n", notes.dir());
    assert_eq!(notes.lint("foo-local"), (Some(0), none));
    let long = "## Next\n".to_owned() + &"- x\n".repeat(41);
    let main = notes.write("main", "main", &notes.head, &long);
    let readme = notes.dir() + "/README.txt";
    std::fs::write(readme, "not a note\n").unwrap();
    let want = (Some(0), format!("ok  {main}\n"));
    assert_eq!(notes.lint("foo-local"), want);
    let topic = notes.write("topic", "topic", &notes.head, "## Later\n");
    let names = "'Next', 'Dropped', 'Done'";
    let section = format!("section   {topic}: line 4: section 'Later' is not one of {names}\n");
    let limited = |limit: &str, main: String| {
        notes.fx.manifest(1, &format!("{HANDOFF}{limit}"));
        for cwd in ["foo-local", "foo"] {
            let want = (Some(1), format!("{main}{section}"));
            assert_eq!(notes.lint(cwd), want, "{limit}{cwd}");
        }
    };
    limited(
        "max_section_lines = 40\n",
        format!("too-long  {main}: line 4: section 'Next' has 41 lines; at most 40\n"),
    );
    notes
        .fx
        .manifest(1, &format!("{HANDOFF}max_section_lines = 41\n"));
    let (code, out) = notes.lint("foo");
    assert_eq!(code, Some(1));
    assert!(out.starts_with(&format!("ok       {main}\n")), "{out}");
    // What could not be checked counts for more than what was found, and
    // both are told.
    let mut command = notes.fx.command("foo", &["handoff", "lint"]);
    notes.fx.break_git(&mut command, "check-ref-format");
    let (code, out, _) = told(&mut command);
    assert_eq!(code, Some(2), "{out}");
    let states: Vec<_> = out.lines().filter_map(|l| l.split(' ').next()).collect();
    assert_eq!(states, ["unchecked", "unchecked", "section"], "{out}");
}

#[test]
fn handoff_fetches_nothing() {
    let notes = Notes::new();
    notes.write("main", "main", &notes.head, "");
    let mut command = notes.fx.command("foo", &["handoff", "check"]);
    command.env("GIT_NO_LAZY_FETCH", "0");
    let set = notes.fx.git_calls(&mut command, "$GIT_NO_LAZY_FETCH");
    assert!(set.lines().all(|line| line == "1"), "{set}");
}

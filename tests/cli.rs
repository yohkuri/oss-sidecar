//! The command line as a user or a script meets it: what it accepts, where
//! its output goes and how it exits.

mod support;

use std::os::unix::process::CommandExt;
use std::process::{Command, Output, Stdio};

use oss_sidecar::base::digest::sha256;
use oss_sidecar::base::shlex::quote;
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
        let first = format!("case \"$*\" in *'{failing}'*) echo no >&2; exit 128;; esac");
        let broken = self.git_after("broken", &first);
        command.env("PATH", format!("{broken}:{}", self.at("bin")));
    }

    /// A new directory `name` with a Git that runs the shell line `first`
    /// before the real one.
    fn git_after(&self, name: &str, first: &str) -> String {
        let dir = self.at(name);
        std::fs::create_dir(&dir).unwrap();
        let script = format!("#!/bin/sh\n{first}\nexec '{}' \"$@\"\n", self.at("bin/git"));
        support::executable(&format!("{dir}/git"), &script, 0o755);
        dir
    }

    /// Runs `command` with a Git that writes the shell word `shown` a line a
    /// call, and returns those lines.
    fn git_calls(&self, command: &mut Command, shown: &str) -> String {
        let log = self.at("spy/log");
        let spy = self.git_after("spy", &format!("echo \"{shown}\" >> '{log}'"));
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
        assert_eq!(self.where_store("foo"), where_error(why));
    }
}

/// What `where` leaves when it fails, as `why` says.
fn where_error(why: &str) -> (Option<i32>, String, String) {
    (
        Some(2),
        String::new(),
        format!("oss-sidecar where: {why}\n"),
    )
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
    let home = fx.at("home");
    let want = where_error(&format!(
        "{home} is neither a sidecar nor inside a checkout"
    ));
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
    let refused = |cwd: &str, checkout: &str, why: &str| {
        assert_eq!(public(cwd, checkout), where_error(why));
    };
    refused("foo-local", "gone", "gone is not a directory");
    let outside = "../home is not inside a Git working tree";
    refused("foo-local", "../home", outside);
    let other = fx.at("other");
    let mismatch = format!("{other}: no remote matches github.com/example/foo");
    refused("foo-local", "../other", &mismatch);
    let unlinked = "../other is neither a sidecar nor a linked checkout";
    refused("foo", "../other", unlinked);
    let sidecar = format!("{} is a sidecar, not a checkout", fx.at("foo-local"));
    refused("foo", "../foo-local", &sidecar);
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
        where_error(&format!(
            "found {count} checkouts of github.com/example/foo"
        ))
    };
    let public = || fx.run("foo-local", &["where", "public"]);
    // Listed at another repository's place, so its remote is not asked.
    let origin = Some("https://github.com/example/foo.git");
    let elsewhere = fx.clone("ghq/github.com/me/foo", origin);
    // At the right place, but only a directory in a clone of it.
    let around = fx.clone("ghq/github.com/example", origin);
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
    let want = (Some(0), format!("{clone}\n"), String::new());
    assert_eq!(public(), want);
    // Beside the sidecar by another name, alone and then listed as well:
    // still one.
    std::os::unix::fs::symlink(&clone, fx.at("foo")).unwrap();
    fx.ghq(&root, &[]);
    assert_eq!(public(), want);
    fx.ghq(&root, &[&clone]);
    assert_eq!(public(), want);
    // Another clone there makes two.
    std::fs::remove_file(fx.at("foo")).unwrap();
    fx.clone("foo", origin);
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
    for (version, table, why) in [
        (1, "", "no [handoff] table, so the sidecar keeps no notes"),
        (2, HANDOFF, "upgrade oss-sidecar"),
    ] {
        fx.manifest(version, table);
        for (cwd, action) in [("foo", "check"), ("foo", "lint"), ("foo-local", "lint")] {
            notes.refused(cwd, action, why);
        }
    }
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
    let limit = format!("{HANDOFF}max_section_lines = 40\n");
    notes.fx.manifest(1, &limit);
    let long = format!("too-long  {main}: line 4: section 'Next' has 41 lines; at most 40\n");
    let want = (Some(1), long + &section);
    for cwd in ["foo-local", "foo"] {
        assert_eq!(notes.lint(cwd), want, "{cwd}");
    }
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
    let (code, out, err) = told(&mut command);
    assert_eq!((code, err.as_str()), (Some(2), ""), "{out}");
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

const GUIDE: &str = "# Guide\n";
const GUIDE_JA: &str = "# 手引き\n";

/// A checkout on `main` with `docs/guide.md`, linked to a sidecar that keeps
/// translations.
struct Translated(Linked);

impl Translated {
    fn new() -> Translated {
        let fx = Translated(Linked::new());
        fx.manifest(TRANSLATIONS);
        fx.write("docs/guide.md", GUIDE);
        fx
    }

    fn manifest(&self, rest: &str) {
        self.0.manifest(1, rest);
    }

    fn git(&self, args: &[&str]) {
        self.0.git(&[&["-C", "foo"], args].concat());
    }

    /// Commits everything and leaves HEAD on no branch.
    fn detach(&self) {
        let name = ["-c", "user.name=a", "-c", "user.email=a@example.com"];
        self.git(&["add", "-A"]);
        self.git(&[&name[..], &["commit", "-q", "-m", "a"]].concat());
        self.git(&["switch", "-q", "--detach"]);
    }

    fn write(&self, path: &str, text: &str) {
        put(&self.0.at(&format!("foo/{path}")), text);
    }

    /// Where the file at `path` in the set is.
    fn set(&self, set: &str, path: &str) -> String {
        self.0.at(&format!("foo-local/translations/{set}/{path}"))
    }

    /// Writes a translation of the guide, `text` for `source`, into the set
    /// of the branch of that name, and records it. Returns its path.
    fn record(&self, set: &str, source: &str, text: &str) -> String {
        let path = self.set(set, "docs/guide-ja.md");
        put(&path, text);
        self.write_record(set, &format!("refs/heads/{set}"), source, text);
        path
    }

    fn write_record(&self, set: &str, full_ref: &str, source: &str, text: &str) {
        let (source, text) = (sha256(source.as_bytes()), sha256(text.as_bytes()));
        let entry = entry("docs/guide.md", "-ja", &source, &text);
        let record = format!(r#"{{"version":1,"ref":"{full_ref}","translations":{{{entry}}}}}"#);
        put(&self.set(set, ".record.json"), &record);
    }

    /// The exit status and the lines of `tr status` in the checkout.
    fn status(&self, paths: &[&str]) -> (Option<i32>, Vec<String>) {
        let (code, out, err) = self.0.run("foo", &[&["tr", "status"], paths].concat());
        assert_eq!(err, "");
        (code, lines(&out))
    }

    /// Asserts the exit status and the lines of `tr status`.
    fn says(&self, code: i32, want: &[String]) {
        assert_eq!(self.status(&[]), (Some(code), want.to_vec()));
    }

    /// Asserts that the one line of `tr status` is of this state.
    fn guide_is(&self, state: &str) {
        let (_, lines) = self.status(&[]);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with(&format!("{state} docs/guide.md: ")),
            "{lines:?}"
        );
    }
}

const TRANSLATIONS: &str = "[translations]\nlang = \"ja\"\nsuffix = \"-ja\"\n";

/// The lines of a report, with one space after the state.
fn lines(out: &str) -> Vec<String> {
    let one = |line: &str| {
        let (state, rest) = line.split_once(' ').unwrap();
        format!("{state} {}", rest.trim_start())
    };
    out.lines().map(one).collect()
}

/// Writes the file, with the directories it needs.
fn put(path: &str, text: &str) {
    std::fs::create_dir_all(std::path::Path::new(path).parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// An entry of a record, as JSON.
fn entry(source: &str, suffix: &str, source_sha: &str, sha: &str) -> String {
    format!(
        r#""{source}":{{"source_sha256":"{source_sha}","translation_sha256":"{sha}","lang":"ja","suffix":"{suffix}"}}"#
    )
}

/// The command that records a translation of `text`.
fn to_record(text: &str, path: &str) -> String {
    let digest = sha256(text.as_bytes());
    format!("oss-sidecar tr record --source-sha {digest} -- {path}")
}

#[test]
fn tr_status_follows_a_translation() {
    let fx = Translated::new();
    let own = fx.set("main", "docs/guide-ja.md");
    let digest = sha256(GUIDE.as_bytes());
    let run = to_record(GUIDE, "docs/guide.md");
    let missing = format!("missing docs/guide.md: no translation of source {digest}");
    fx.says(1, &[format!("{missing}; write {own} and run {run}")]);

    // A translation counts once it is recorded.
    put(&own, GUIDE_JA);
    fx.guide_is("missing");
    fx.record("main", GUIDE, GUIDE_JA);
    fx.says(0, &[format!("matching docs/guide.md: {own}")]);
    fx.write("README.md", "# r\n");
    put(&fx.0.at("foo-local/.untranslated"), "README.md\n");
    let excluded = "excluded README.md: listed in .untranslated".to_owned();
    fx.says(0, &[excluded, format!("matching docs/guide.md: {own}")]);
    std::fs::remove_file(fx.0.at("foo/README.md")).unwrap();

    put(&own, "# 手引\n");
    let changed = format!("modified docs/guide.md: {own} changed after its record");
    fx.says(1, &[format!("{changed}; once it is right, run {run}")]);

    // An entry whose translation is gone counts for nothing.
    std::fs::remove_file(&own).unwrap();
    fx.guide_is("missing");

    fx.record("main", GUIDE, GUIDE_JA);
    fx.write("docs/guide.md", "# New\n");
    let run = to_record("# New\n", "docs/guide.md");
    let stale =
        "stale docs/guide.md: translations exist only for another version, language or suffix";
    fx.says(
        1,
        &[format!("{stale}, such as {own}; write {own} and run {run}")],
    );
}

#[test]
fn tr_status_takes_another_language_or_suffix_for_stale() {
    let fx = Translated::new();
    let own = fx.record("main", GUIDE, GUIDE_JA);
    for settings in [
        "lang = \"ja-JP\"\nsuffix = \"-ja\"",
        "lang = \"ja\"\nsuffix = \".ja\"",
    ] {
        fx.manifest(&format!("[translations]\n{settings}\n"));
        let (code, lines) = fx.status(&[]);
        assert_eq!(code, Some(1));
        assert!(lines[0].starts_with("stale "), "{lines:?}");
        assert!(lines[0].contains(&format!("such as {own}; ")), "{lines:?}");
    }
}

#[test]
fn tr_status_lists_the_public_documents() {
    let fx = Translated::new();
    fx.write("README.md", "# r\n");
    fx.git(&["add", "-A"]);
    // Neither added nor ignored; ignored; a symlink; not Markdown; gone; a
    // repository of its own.
    fx.write("new.md", "# n\n");
    fx.write(".gitignore", "build/\n");
    fx.write("build/out.md", "# o\n");
    fx.write("docs/gone.md", "# g\n");
    fx.write("docs/a.txt", "a\n");
    std::os::unix::fs::symlink("new.md", fx.0.at("foo/link.md")).unwrap();
    fx.git(&["add", "docs/gone.md"]);
    std::fs::remove_file(fx.0.at("foo/docs/gone.md")).unwrap();
    fx.0.git(&["init", "-q", "foo/own.md"]);
    fx.write("#a.md", "# a\n");
    put(
        &fx.0.at("foo-local/.untranslated"),
        "#a.md\n\n./README.md\r\n  new.md \n",
    );
    let sources = |command: &mut Command| {
        let (_, out, err) = told(command);
        assert_eq!(err, "");
        let mut found: Vec<String> = lines(&out)
            .iter()
            .map(|line| line.split(':').next().unwrap().to_owned())
            .collect();
        found.sort();
        found
    };
    let want = [
        "excluded README.md",
        "excluded new.md",
        "missing #a.md",
        "missing docs/guide.md",
    ];
    let mut command = fx.0.command("foo", &["tr", "status"]);
    assert_eq!(sources(&mut command), want);
    // How Git reads a pathspec does not matter.
    assert_eq!(sources(command.env("GIT_LITERAL_PATHSPECS", "1")), want);

    // Behind a symlinked directory there is no document.
    std::fs::rename(fx.0.at("foo/docs"), fx.0.at("elsewhere")).unwrap();
    std::os::unix::fs::symlink(fx.0.at("elsewhere"), fx.0.at("foo/docs")).unwrap();
    assert_eq!(sources(&mut command), want[..3]);
}

#[test]
fn tr_status_lists_a_document_with_conflicts_once() {
    let fx = Translated::new();
    let name = ["-c", "user.name=a", "-c", "user.email=a@example.com"];
    let commit = || {
        fx.git(&["add", "-A"]);
        fx.git(&[&name[..], &["commit", "-q", "-m", "a"]].concat());
    };
    commit();
    fx.git(&["switch", "-q", "-c", "topic"]);
    fx.write("docs/guide.md", "# topic\n");
    commit();
    fx.git(&["switch", "-q", "main"]);
    fx.write("docs/guide.md", "# main\n");
    commit();
    let mut merge = fx.0.isolated(Command::new("git"));
    let merge = merge.args([&["-C", "foo"], &name[..], &["merge", "-q", "topic"]].concat());
    assert_eq!(told(merge).0, Some(1));
    fx.guide_is("missing");
}

#[test]
fn tr_status_tells_which_translations_cannot_be_placed() {
    let fx = Translated::new();
    fx.write("x.md", "# x\n");
    fx.write("x-ja.md/y.md", "# y\n");
    let why = "its translation needs a directory x-ja.md/ where the translation of x.md is";
    let line = format!("unplaceable x-ja.md/y.md: {why}");
    // Also when only the other document is asked about.
    let digest = sha256(b"# y\n");
    let want = (Some(1), vec![format!("{line} (source {digest})")]);
    assert_eq!(fx.status(&["x-ja.md/y.md"]), want);
    assert!(fx.status(&[]).1.contains(&line));
    // Another set's translation applies, but has no place in the own one.
    let sha = sha256("# ワイ\n".as_bytes());
    let entry = entry("x-ja.md/y.md", "-ja", &digest, &sha);
    let record = format!(r#"{{"version":1,"ref":"refs/heads/topic","translations":{{{entry}}}}}"#);
    put(&fx.set("topic", ".record.json"), &record);
    put(&fx.set("topic", "x-ja.md/y-ja.md"), "# ワイ\n");
    let (code, lines) = fx.status(&["x-ja.md/y.md"]);
    assert_eq!((code, lines.len()), (Some(0), 1), "{lines:?}");
    assert!(lines[0].starts_with("matching "), "{lines:?}");
    std::fs::remove_dir_all(fx.set("topic", "")).unwrap();
    // An excluded document takes no place.
    put(&fx.0.at("foo-local/.untranslated"), "x.md\n");
    let (_, lines) = fx.status(&["x-ja.md/y.md"]);
    assert!(lines[0].starts_with("missing "), "{lines:?}");
}

#[test]
fn tr_status_uses_another_sets_translation() {
    let fx = Translated::new();
    let theirs = fx.record("main", GUIDE, GUIDE_JA);
    fx.git(&["switch", "-q", "--orphan", "topic"]);
    fx.write("docs/guide.md", GUIDE);
    let matching = format!("matching docs/guide.md: {theirs}");
    let copy = "oss-sidecar tr promote -- docs/guide.md copies it into topic";
    let promotable = format!("promotable docs/guide.md: the translation in main matches; {copy}");
    fx.says(0, &[matching.clone(), promotable.clone()]);

    // The own one, there but never recorded, would be lost.
    let own = fx.set("topic", "docs/guide-ja.md");
    put(&own, "# 別\n");
    fx.says(0, std::slice::from_ref(&matching));
    // Also when the record has the same text for another file.
    let sha = sha256("# 別\n".as_bytes());
    let other = entry("other.md", "-ja", &sha, &sha);
    let record = format!(r#"{{"version":1,"ref":"refs/heads/topic","translations":{{{other}}}}}"#);
    put(&fx.set("topic", ".record.json"), &record);
    fx.says(0, std::slice::from_ref(&matching));
    put(&own, GUIDE_JA);
    fx.says(0, &[matching.clone(), promotable.clone()]);
    // One that still matches its record gives way.
    fx.record("topic", "# Old\n", "# 旧\n");
    fx.says(0, &[matching.clone(), promotable]);
    // One that does not, or a record of another branch, does not.
    put(&own, "# 旧い\n");
    let edited = format!("modified docs/guide.md: {own} changed after its record");
    let applies = format!("{edited}, so the translation in main applies");
    fx.says(1, &[matching.clone(), applies]);
    let own_record = fx.set("topic", ".record.json");
    fx.write_record("topic", "refs/heads/other", "# Old\n", "# 旧い\n");
    let names = format!("{own_record} names refs/heads/other, not refs/heads/topic");
    let unchecked = format!("unreadable {names}; its translations were not checked");
    fx.says(2, &[unchecked, matching.clone()]);
    // Nor is one that cannot be read passed over, though no record names it.
    std::fs::remove_dir_all(fx.set("topic", "")).unwrap();
    std::fs::create_dir_all(&own).unwrap();
    let (code, lines) = fx.status(&[]);
    assert_eq!((code, lines.len()), (Some(2), 2), "{lines:?}");
    assert_eq!(lines[0], matching);
    let unreadable = format!("unreadable {own} is no regular file");
    assert!(lines[1].starts_with(&unreadable), "{lines:?}");
    std::fs::remove_dir_all(&own).unwrap();
    // Nothing is copied while a record cannot be read.
    put(&fx.set("odd", ".record.json"), "{");
    let (code, lines) = fx.status(&[]);
    assert_eq!((code, lines.len()), (Some(2), 2), "{lines:?}");
    assert_eq!(lines[1], matching);
    // Or a translation.
    let odd = fx.record("odd", GUIDE, GUIDE_JA);
    std::fs::remove_file(&odd).unwrap();
    std::fs::create_dir(&odd).unwrap();
    let (code, lines) = fx.status(&[]);
    assert_eq!((code, lines.len()), (Some(2), 2), "{lines:?}");
    assert_eq!(lines[1], matching);
    std::fs::remove_dir_all(fx.set("odd", "")).unwrap();

    // The own set comes first, whatever its name.
    fx.record("topic", GUIDE, GUIDE_JA);
    fx.record("a", GUIDE, GUIDE_JA);
    fx.says(0, &[format!("matching docs/guide.md: {own}")]);
    // Then the others in order, of which a hidden one and a file are none.
    std::fs::remove_dir_all(fx.set("topic", "")).unwrap();
    for name in ["b", "d", "Z", "c"] {
        fx.record(name, GUIDE, GUIDE_JA);
    }
    put(&fx.set(".hidden", ".record.json"), "{");
    put(&fx.0.at("foo-local/translations/0"), "");
    let first = |set: &str| {
        let (code, lines) = fx.status(&[]);
        assert_eq!((code, lines.len()), (Some(0), 2), "{lines:?}");
        let end = format!("/{set}/docs/guide-ja.md");
        assert!(lines[0].ends_with(&end), "{lines:?}");
    };
    for set in ["Z", "a", "b", "c", "d"] {
        first(set);
        std::fs::remove_dir_all(fx.set(set, "")).unwrap();
    }
    // A change in another set is not ours to record.
    put(&theirs, "# 変\n");
    let changed = format!("modified docs/guide.md: {theirs} changed after its record");
    fx.says(1, std::slice::from_ref(&changed));
    let digest = sha256(GUIDE.as_bytes());
    let named = vec![format!("{changed} (source {digest})")];
    assert_eq!(fx.status(&["docs/guide.md"]), (Some(1), named));
    let own = fx.record("topic", "# Old\n", "# 旧\n");
    put(&own, "# 旧い\n");
    let edited = format!("modified docs/guide.md: {own} changed after its record");
    let none = format!("{edited}, and no recorded translation applies");
    fx.says(1, &[changed, none]);
}

#[test]
fn tr_status_tells_of_an_edited_translation_beside_the_state() {
    let fx = Translated::new();
    let own = fx.record("main", "# Old\n", GUIDE_JA);
    put(&own, "# 変\n");
    let (code, lines) = fx.status(&[]);
    assert_eq!((code, lines.len()), (Some(1), 2));
    assert!(lines[0].starts_with("stale "), "{lines:?}");
    let edited = format!("modified docs/guide.md: {own} changed after its record");
    assert_eq!(
        lines[1],
        format!("{edited}, and no recorded translation applies")
    );
}

#[test]
fn tr_status_on_a_detached_head_says_where_translations_go() {
    let fx = Translated::new();
    fx.detach();
    let why = "HEAD is detached; translations are recorded per branch, so none is written here";
    let detached = format!("detached {}: {why}", fx.0.at("foo"));
    let digest = sha256(GUIDE.as_bytes());
    let none = "HEAD is detached, so no set takes a translation here";
    let missing = format!("missing docs/guide.md: no translation of source {digest}; {none}");
    fx.says(1, &[detached.clone(), missing]);
    let old = fx.record("main", "# Old\n", GUIDE_JA);
    let versions = "translations exist only for another version, language or suffix";
    let stale = format!("stale docs/guide.md: {versions}, such as {old}; {none}");
    let want = vec![detached.clone(), format!("{stale} (source {digest})")];
    assert_eq!(fx.status(&["docs/guide.md"]), (Some(1), want));
    let theirs = fx.record("main", GUIDE, GUIDE_JA);
    fx.says(0, &[detached, format!("matching docs/guide.md: {theirs}")]);
}

#[test]
fn tr_status_takes_paths_from_where_it_runs() {
    let fx = Translated::new();
    fx.write("-a b.md", "# x\n");
    let status = |cwd: &str, paths: &[&str]| {
        let (code, out, err) = fx.0.run(cwd, &[&["tr", "status", "--"], paths].concat());
        assert_eq!(err, "");
        (code, lines(&out))
    };
    let ends = |(code, lines): (Option<i32>, Vec<String>), run: &str| {
        assert_eq!((code, lines.len()), (Some(1), 1), "{lines:?}");
        assert!(lines[0].ends_with(&format!(" and run {run}")), "{lines:?}");
    };
    ends(
        status("foo", &["-a b.md"]),
        &to_record("# x\n", "'-a b.md'"),
    );
    ends(
        status("foo/docs", &["guide.md"]),
        &to_record(GUIDE, "guide.md"),
    );
    let from_above = format!("'{}'", fx.0.at("foo/-a b.md"));
    ends(
        status("foo/docs", &["../-a b.md"]),
        &to_record("# x\n", &from_above),
    );

    // `docs2` is not below `docs`.
    fx.write("docs2/x.md", "# x\n");
    ends(
        status("foo/docs", &["../docs2/x.md"]),
        &to_record("# x\n", &quote(&fx.0.at("foo/docs2/x.md"))),
    );

    // The system goes up from where a symlink leads.
    fx.write("else/guide.md", "# else\n");
    std::fs::create_dir(fx.0.at("foo/else/sub")).unwrap();
    std::os::unix::fs::symlink("../else/sub", fx.0.at("foo/docs/alias")).unwrap();
    let (_, found) = status("foo", &["docs/alias/../guide.md"]);
    assert!(found[0].starts_with("missing else/guide.md: "), "{found:?}");

    for (path, why) in [
        ("docs/..", "docs/.. names no file".to_owned()),
        (
            "../home/a.md",
            format!("../home/a.md is not inside the worktree {}", fx.0.at("foo")),
        ),
    ] {
        let want = format!("oss-sidecar tr: {why}\n");
        let got = fx.0.run("foo", &["tr", "status", path]);
        assert_eq!(got, (Some(2), String::new(), want));
    }
}

#[test]
fn tr_status_reports_what_it_cannot_read() {
    let fx = Translated::new();
    let why = "not a public Markdown document of this worktree";
    let unknown = format!("unknown nope.md: {why}");
    let want = (Some(1), vec![unknown.clone()]);
    assert_eq!(fx.status(&["nope.md"]), want);

    let starts = |paths: &[&str], code: i32, want: &[&str]| {
        let (got, lines) = fx.status(paths);
        assert_eq!((got, lines.len()), (Some(code), want.len()), "{lines:?}");
        for (line, want) in lines.iter().zip(want) {
            assert!(line.starts_with(want), "{line}");
        }
    };
    let record = fx.set("odd", ".record.json");
    put(&record, "{");
    let odd = format!("unreadable {record}: not JSON: ");
    starts(&[], 2, &[&odd, "missing "]);
    starts(&["nope.md"], 2, &[&unknown, &odd]);
    std::fs::remove_dir_all(fx.set("odd", "")).unwrap();

    // A match elsewhere does not hide what cannot be read.
    fx.record("main", GUIDE, GUIDE_JA);
    let theirs = fx.record("topic", GUIDE, GUIDE_JA);
    std::fs::rename(&theirs, format!("{theirs}.real")).unwrap();
    std::os::unix::fs::symlink("guide-ja.md.real", &theirs).unwrap();
    let link = format!("unreadable {theirs} is no regular file");
    starts(&[], 2, &[&link, "matching "]);
    // It matches nothing either.
    let main = fx.0.at("main");
    std::fs::rename(fx.set("main", ""), &main).unwrap();
    starts(&[], 2, &[&link, "missing "]);
    std::fs::rename(&main, fx.set("main", "")).unwrap();
    // Another document's is not asked about.
    fx.write("a.md", "# a\n");
    starts(&["a.md"], 1, &["missing a.md"]);
    std::fs::remove_file(fx.0.at("foo/a.md")).unwrap();
    std::fs::remove_dir_all(fx.set("topic", "")).unwrap();

    // The own set has to be a directory.
    std::fs::rename(fx.set("main", ""), fx.0.at("moved")).unwrap();
    std::os::unix::fs::symlink(fx.0.at("moved"), fx.0.at("foo-local/translations/main")).unwrap();
    let own = format!("unreadable {}", fx.set("main", ".record.json"));
    starts(&[], 2, &[&own, "missing "]);
    // Nothing is to be written through the symlink.
    let why = "the set main takes no translation until its record can be used";
    let digest = sha256(GUIDE.as_bytes());
    let line = format!("missing docs/guide.md: no translation of source {digest}; {why}");
    assert_eq!(fx.status(&[]).1[1], line);

    put(&fx.0.at("foo-local/translations.txt"), "");
    std::fs::remove_dir_all(fx.0.at("foo-local/translations")).unwrap();
    std::fs::rename(
        fx.0.at("foo-local/translations.txt"),
        fx.0.at("foo-local/translations"),
    )
    .unwrap();
    let sets = fx.0.at("foo-local/translations");
    fx.says(2, &[format!("unreadable {sets} is not a directory")]);
    std::fs::remove_file(sets).unwrap();

    let list = fx.0.at("foo-local/.untranslated");
    std::fs::write(&list, b"# \x82\xa0\ndocs/guide.md\n").unwrap();
    starts(&[], 2, &[&format!("unreadable {list}: ")]);
    std::fs::remove_file(list).unwrap();

    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return; // root usually passes permission checks
    }
    let guide = fx.0.at("foo/docs/guide.md");
    let mode = |mode| {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        std::fs::set_permissions(&guide, mode).unwrap();
    };
    mode(0);
    starts(&[], 2, &[&format!("unreadable docs/guide.md: {guide}: ")]);
    mode(0o644);
}

#[test]
fn tr_status_reads_only_records_the_tool_wrote() {
    let fx = Translated::new();
    let sha = "0".repeat(64);
    let good = entry("a.md", "-ja", &sha, &sha);
    let of = |version: &str, full_ref: &str, entries: &str| {
        format!(r#"{{"version":{version},"ref":"{full_ref}","translations":{{{entries}}},"x":1}}"#)
    };
    let main = "refs/heads/main";
    let record = fx.set("main", ".record.json");
    put(&record, &of("1", main, &good));
    fx.guide_is("missing");
    let mut bad = vec![
        "[]".to_owned(),
        of("2", main, &good),
        of("true", main, &good),
        of("1.0", main, &good),
        of("1", "refs/tags/v1", &good),
        of("1", main, &good.replace("\"lang\":\"ja\",", "")),
        of("1", main, &good.replace("\"lang\"", "\"x\":1,\"lang\"")),
        of("1", main, &good.replace("\"ja\"", "1")),
        of("1", main, &entry("a.md", "-ja", &sha[1..], &sha)),
        of("1", main, &entry("a.md", "-ja", &sha, &"A".repeat(64))),
    ];
    for source in ["../x.md", "/abs.md", "a//b.md", "./a.md", "a.txt", "a/", ""] {
        bad.push(of("1", main, &entry(source, "-ja", &sha, &sha)));
    }
    for suffix in ["/../x", ""] {
        bad.push(of("1", main, &entry("a.md", suffix, &sha, &sha)));
    }
    for text in bad {
        put(&record, &text);
        let (code, lines) = fx.status(&[]);
        let why = "not a record this tool wrote; its translations were not checked";
        assert_eq!(lines[0], format!("unreadable {record}: {why}"), "{text}");
        assert_eq!(code, Some(2));
    }
    // What Python wrote for names that are not UTF-8.
    for entry in [
        entry("\\ud800.md", "-ja", &sha, &sha),
        entry("a.md", "-\\udc80", &sha, &sha),
    ] {
        put(&record, &of("1", main, &entry));
        let (code, lines) = fx.status(&[]);
        assert!(lines[0].contains(": not JSON: "), "{lines:?}");
        assert_eq!(code, Some(2));
    }
}

#[test]
fn tr_status_needs_a_linked_checkout_that_keeps_translations() {
    let fx = Translated::new();
    let refused = |cwd: &str, why: &str| {
        let (code, out, err) = fx.0.run(cwd, &["tr", "status"]);
        assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
        assert!(err.starts_with("oss-sidecar tr: "), "{err}");
        assert!(err.contains(why), "{err}");
    };
    refused("foo-local", "run it in a linked checkout");
    refused("home", "neither a sidecar nor a linked checkout");
    fx.manifest("");
    refused(
        "foo",
        "no [translations] table, so the sidecar keeps no translations",
    );
    fx.manifest("[translations]\nlang = 1\n");
    refused("foo", "[translations] lang must be a BCP 47 language tag");
    fx.manifest(TRANSLATIONS);
    fx.0.git(&["-C", "foo-local", "config", "core.ignoreCase", "maybe"]);
    refused("foo", "--get core.ignorecase");
}

#[test]
fn tr_status_takes_the_own_sets_other_spelling_for_it() {
    let fx = Translated::new();
    fx.record("main", GUIDE, GUIDE_JA);
    let sets = fx.0.at("foo-local/translations");
    std::fs::rename(format!("{sets}/main"), format!("{sets}/MAIN")).unwrap();
    if !std::path::Path::new(&format!("{sets}/main")).exists() {
        return; // The file system tells the two names apart.
    }
    put(&format!("{sets}/main/.record.json"), "{");
    let (code, lines) = fx.status(&[]);
    assert_eq!((code, lines.len()), (Some(2), 2), "{lines:?}");
}

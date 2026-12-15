//! A checkout linked to its sidecar, for the tests that run the command
//! with the real Git.

#![allow(dead_code)]

use std::process::Command;

use oss_sidecar::base::which::which;

use super::{TestDir, executable};

/// A checkout of github.com/example/foo in `foo`, linked to the sidecar
/// `foo-local` beside it, for commands with the real Git. Only `bin` is on
/// their PATH, which holds Git and what a test puts there, so no ghq of the
/// machine's.
pub struct Linked {
    _dir: TestDir,
    root: String,
}

impl Linked {
    pub fn new() -> Linked {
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

    pub fn at(&self, name: &str) -> String {
        format!("{}/{name}", self.root)
    }

    pub fn link(&self, store: &str) {
        self.git(&["-C", "foo", "config", "oss-sidecar.store", store]);
    }

    /// Writes the sidecar's manifest, with `rest` after what it must hold.
    pub fn manifest(&self, version: u32, rest: &str) {
        let text = format!("version = {version}\npublic = \"github.com/example/foo\"\n{rest}");
        std::fs::write(self.at("foo-local/.sidecar/manifest.toml"), text).unwrap();
    }

    pub fn isolated(&self, mut command: Command) -> Command {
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
    pub fn git(&self, args: &[&str]) -> String {
        let mut git = self.isolated(Command::new("git"));
        let (code, out, err) = told(git.args(args));
        assert_eq!(code, Some(0), "{args:?}: {err}");
        out.trim_end().to_owned()
    }

    /// A clone of `url`, or a repository without a remote, at `path`.
    pub fn clone(&self, path: &str, url: Option<&str>) -> String {
        self.git(&["init", "-q", path]);
        if let Some(url) = url {
            self.git(&["-C", path, "remote", "add", "origin", url]);
        }
        self.at(path)
    }

    /// A ghq that has `root` as its one root, beside one that holds
    /// nothing, and lists `paths`.
    pub fn ghq(&self, root: &str, paths: &[&str]) {
        let script = format!(
            "#!/bin/sh\ncase \"$*\" in\n'root --all') printf '%s\\n' /nonexistent '{root}';;\n\
             'list -p') printf '%s\\n' '{}';;\n*) exit 64;;\nesac\n",
            paths.join("' '")
        );
        executable(&self.at("bin/ghq"), &script, 0o755);
    }

    /// Puts a Git first on the PATH of `command` that fails with `no` when
    /// its arguments hold `failing`.
    pub fn break_git(&self, command: &mut Command, failing: &str) {
        let first = format!("case \"$*\" in *'{failing}'*) echo no >&2; exit 128;; esac");
        let broken = self.git_after("broken", &first);
        command.env("PATH", format!("{broken}:{}", self.at("bin")));
    }

    /// A new directory `name` with a Git that runs the shell line `first`
    /// before the real one.
    pub fn git_after(&self, name: &str, first: &str) -> String {
        let dir = self.at(name);
        std::fs::create_dir(&dir).unwrap();
        let script = format!("#!/bin/sh\n{first}\nexec '{}' \"$@\"\n", self.at("bin/git"));
        executable(&format!("{dir}/git"), &script, 0o755);
        dir
    }

    /// Runs `command` with a Git that writes the shell word `shown` a line a
    /// call, and returns those lines.
    pub fn git_calls(&self, command: &mut Command, shown: &str) -> String {
        let log = self.at("spy/log");
        let spy = self.git_after("spy", &format!("echo \"{shown}\" >> '{log}'"));
        let (code, _, err) = told(command.env("PATH", &spy));
        assert_eq!(code, Some(0), "{err}");
        let calls = std::fs::read_to_string(&log).unwrap();
        std::fs::remove_dir_all(&spy).unwrap();
        calls
    }

    /// The command line `args` to run in `cwd`.
    pub fn command(&self, cwd: &str, args: &[&str]) -> Command {
        let mut command = self.isolated(oss_sidecar());
        command.args(args).current_dir(self.at(cwd));
        command
    }

    /// The exit status, stdout and stderr of `args` run in `cwd`.
    pub fn run(&self, cwd: &str, args: &[&str]) -> (Option<i32>, String, String) {
        told(&mut self.command(cwd, args))
    }

    /// The exit status, stdout and stderr of `where store` run in `cwd`.
    pub fn where_store(&self, cwd: &str) -> (Option<i32>, String, String) {
        self.run(cwd, &["where", "store"])
    }

    /// Asserts that `where store` in the checkout fails, as `why` says.
    pub fn refused(&self, why: &str) {
        assert_eq!(self.where_store("foo"), where_error(why));
    }
}

/// The options that let Git commit.
pub const IDENTITY: [&str; 4] = ["-c", "user.name=a", "-c", "user.email=a@example.com"];

pub fn told(command: &mut Command) -> (Option<i32>, String, String) {
    let out = command.output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

pub fn oss_sidecar() -> Command {
    Command::new(env!("CARGO_BIN_EXE_oss-sidecar"))
}

/// What `where` leaves when it fails, as `why` says.
pub fn where_error(why: &str) -> (Option<i32>, String, String) {
    (
        Some(2),
        String::new(),
        format!("oss-sidecar where: {why}\n"),
    )
}

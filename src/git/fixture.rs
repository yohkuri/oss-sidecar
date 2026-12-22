//! What the tests that run Git share.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;

use super::{Call, Git};
use crate::base::posix_path::join;
use crate::base::testdir::{TestDir, executable};
use crate::rt::Deadline;

pub type Env = Vec<(OsString, OsString)>;

/// `git` that lists no remote and fails to read the config with an exit
/// status that is neither 1 nor 128.
pub const UNREADABLE_CONFIG: &str = r#"#!/bin/sh
case " $* " in
*" remote "*) exit 0 ;;
*" config "*) echo 'cannot read the config' >&2; exit 2 ;;
esac
exit 9
"#;

/// This process's environment without Git's own variables, reading no
/// config or ignore file but the repository's, and finding no repository around
/// the test's directory.
pub fn env() -> Env {
    let mut env: Env = std::env::vars_os()
        .filter(|(key, _)| !key.as_bytes().starts_with(b"GIT_") && key != "XDG_CONFIG_HOME")
        .collect();
    env.push(("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()));
    env.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
    // Where the user's ignore file is, whatever the config says.
    env.push(("XDG_CONFIG_HOME".into(), "/nonexistent".into()));
    // A TestDir is directly in it.
    env.push((
        "GIT_CEILING_DIRECTORIES".into(),
        std::env::temp_dir().into(),
    ));
    env
}

/// A test's directory and what its runner borrows: no deadline and the
/// environment of `env`, unless the test changes them first.
pub struct Fixture {
    pub dir: TestDir,
    pub deadline: Deadline,
    pub env: Env,
}

impl Fixture {
    pub fn new() -> Fixture {
        Fixture {
            dir: TestDir::new(),
            deadline: Deadline::unarmed(),
            env: env(),
        }
    }

    /// A fixture whose PATH is its directory alone, which holds the program
    /// `name` as `body`, or nothing when `body` is None.
    pub fn with_program(name: &str, body: Option<&str>) -> Fixture {
        let mut fx = Fixture::new();
        if let Some(body) = body {
            executable(&join(fx.path(), name), body, 0o755);
        }
        let path = fx.path().to_owned();
        fx.set_env("PATH", path);
        fx
    }

    /// A fixture whose directory is a new repository.
    pub fn repo() -> Fixture {
        let fx = Fixture::new();
        fx.setup(&["init", "-q"]);
        fx
    }

    pub fn git(&self) -> Git<'_> {
        Git::new(&self.deadline, &self.env)
    }

    pub fn path(&self) -> &str {
        self.dir.path()
    }

    /// Sets `key` to `value` in the environment, in place of its value.
    pub fn set_env(&mut self, key: &str, value: impl AsRef<OsStr>) {
        self.env.retain(|(k, _)| k != key);
        self.env.push((key.into(), value.as_ref().to_owned()));
    }

    /// Puts the shell script `body` first on PATH as `name`. It finds the
    /// PATH behind it in REAL_PATH.
    pub fn stub(&mut self, name: &str, body: &str) {
        let bin = self.dir.at("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let script = format!("#!/bin/sh\n{body}\n");
        executable(&join(&bin, name), &script, 0o755);
        let real = std::env::var("PATH").unwrap();
        self.set_env("PATH", format!("{bin}:{real}"));
        self.set_env("REAL_PATH", real);
    }

    /// A repository on `main` with one commit.
    pub fn repo_with_commit() -> Fixture {
        let fx = Fixture::new();
        fx.setup(&["init", "-q", "-b", "main"]);
        fx.commit();
        fx
    }

    /// The commit id of HEAD.
    pub fn head(&self) -> String {
        self.git()
            .out(&["rev-parse", "HEAD"], self.path(), Call::CHECKED)
            .unwrap_or_else(|e| panic!("{e}"))
    }

    /// Commits nothing on the current branch.
    pub fn commit(&self) {
        self.setup(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ]);
    }

    /// Runs Git in the directory, which must succeed.
    pub fn setup(&self, args: &[&str]) {
        let output = self.git().run(args, self.path(), Call::CHECKED);
        output.unwrap_or_else(|e| panic!("{e}"));
    }
}

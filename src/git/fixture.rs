//! What the tests that run Git share.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;

use super::{Call, Git};
use crate::base::testdir::{TestDir, executable};
use crate::rt::Deadline;

pub type Env = Vec<(OsString, OsString)>;

/// This process's environment without Git's own variables, reading no
/// config file but the repository's, and finding no repository around
/// the test's directory.
pub fn env() -> Env {
    let mut env: Env = std::env::vars_os()
        .filter(|(key, _)| !key.as_bytes().starts_with(b"GIT_"))
        .collect();
    env.push(("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()));
    env.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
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

    /// A fixture whose PATH finds only `git` in its directory, as `body`.
    pub fn with_git(body: &str) -> Fixture {
        let mut fx = Fixture::new();
        executable(&format!("{}/git", fx.path()), body, 0o755);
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

    /// Runs Git in the directory, which must succeed.
    pub fn setup(&self, args: &[&str]) {
        let output = self.git().run(args, self.path(), Call::CHECKED);
        output.unwrap_or_else(|e| panic!("{e}"));
    }
}

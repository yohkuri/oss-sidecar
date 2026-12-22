//! Starting Git and reading what it left: Python's `git.run`, `out` and
//! `decode`.
//!
//! Every call passes `--no-optional-locks`, so that `git status` and friends
//! never write the index or hold `index.lock` against the user's own
//! commands, and turns `core.fsmonitor` off, so that none starts a daemon
//! that outlives it. None passes on [`PATHSPEC_MODES`].
//!
//! What went wrong is told apart as callers need it: input no program can
//! be given, Git that did not start, failed once started or ended unseen,
//! and Git that exited with a failure. Unlike Python, a Git that did not
//! start is an error even when the caller does not check the exit status,
//! and errors from the system read as Rust tells them.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::str;
use std::time::Duration;

use crate::base::text;
use crate::prelude::REPO_ENV;
use crate::rt::proc::{self, Output};
use crate::rt::{Deadline, Expired};

/// What every call passes before its own arguments.
const PREFIX: [&str; 4] = ["git", "--no-optional-locks", "-c", "core.fsmonitor=false"];

/// What no call inherits: with any of these set, Git reads the paths it is
/// given in another way, or refuses them, as `check-ignore` does.
pub(super) const PATHSPEC_MODES: [&str; 4] = [
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

/// The environment for checks of the repository that a directory is in: this
/// process's, without what would choose another one, and with Git kept from
/// fetching what a partial clone lacks.
pub fn environment() -> Vec<(OsString, OsString)> {
    let mut env: Vec<_> = std::env::vars_os()
        .filter(|(key, _)| !REPO_ENV.iter().any(|name| key == name))
        .collect();
    env.push(("GIT_NO_LAZY_FETCH".into(), "1".into()));
    env
}

/// Starts Git under one deadline, in one environment.
#[derive(Debug, Clone, Copy)]
pub struct Git<'c> {
    pub(super) deadline: &'c Deadline,
    pub(super) env: &'c [(OsString, OsString)],
}

/// How to run one Git command, beyond its arguments and directory.
#[derive(Debug, Clone, Copy)]
pub struct Call<'a> {
    /// Whether exiting with a failure is an [`Error::Failed`] rather than an
    /// [`Output`].
    pub check: bool,
    /// The command's whole environment, instead of the runner's.
    pub env: Option<&'a [(OsString, OsString)]>,
    /// The time it may take, counted once it has started.
    pub timeout: Option<Duration>,
    /// What it reads on its stdin, instead of nothing.
    pub input: Option<&'a [u8]>,
}

impl Call<'_> {
    /// A call whose failure is an error: Python's default.
    pub const CHECKED: Call<'static> = Call {
        check: true,
        env: None,
        timeout: None,
        input: None,
    };
    /// A call that leaves its exit status to the caller.
    pub const UNCHECKED: Call<'static> = Call {
        check: false,
        ..Call::CHECKED
    };
}

/// Why a Git command left no [`Output`] or text.
#[derive(Debug)]
pub enum Error {
    /// The call's deadline passed.
    Expired,
    /// Git took longer than the call's timeout.
    Timeout,
    /// The arguments, the directory, the environment or the input hold what
    /// no program can be given, so nothing started.
    Invalid(&'static str),
    /// Git did not start, failed once started, or was reaped elsewhere so
    /// that how it ended is unknown.
    Child {
        /// The command and where it ran, as messages name it.
        command: String,
        source: proc::Error,
    },
    /// A checked command exited with a failure: Git's message, or the exit
    /// status when it printed none.
    Failed(String),
    /// Text Git printed is not UTF-8, which the tool does not handle (D23).
    NotUtf8,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Expired => crate::rt::Expired.fmt(f),
            Error::Timeout => f.write_str("git timed out"),
            Error::Invalid(why) => write!(f, "git cannot be started: {why}"),
            Error::Child { command, source } => write!(f, "{command}: {source}"),
            Error::Failed(message) => f.write_str(message),
            Error::NotUtf8 => f.write_str("git printed text that is not UTF-8"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Child { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<Expired> for Error {
    fn from(_: Expired) -> Error {
        Error::Expired
    }
}

/// Git's output as text.
pub fn decode(data: &[u8]) -> Result<&str, Error> {
    str::from_utf8(data).map_err(|_| Error::NotUtf8)
}

impl<'c> Git<'c> {
    /// A runner whose commands end by `deadline` and inherit `env`, the
    /// environment this process gives its children.
    pub fn new(deadline: &'c Deadline, env: &'c [(OsString, OsString)]) -> Git<'c> {
        Git { deadline, env }
    }

    /// The environment of its commands, with `extra` set too.
    pub fn env_with(&self, extra: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        let mut env = self.env.to_vec();
        env.retain(|(key, _)| !extra.iter().any(|(name, _)| key == name));
        env.extend(extra.iter().map(|(key, value)| (key.into(), value.into())));
        env
    }

    /// The value of `name` in the environment of its commands.
    pub fn var(&self, name: &str) -> Option<&'c OsStr> {
        let found = self.env.iter().rfind(|(key, _)| key == name);
        found.map(|(_, value)| value.as_os_str())
    }

    /// This runner with commands that end by `deadline` instead.
    pub fn by<'d>(&self, deadline: &'d Deadline) -> Git<'d>
    where
        'c: 'd,
    {
        Git::new(deadline, self.env)
    }

    /// The deadline that its commands end by.
    pub fn deadline(&self) -> &'c Deadline {
        self.deadline
    }

    /// Runs Git in `cwd`. A checked call fails when Git exits with a
    /// failure; an unchecked one leaves the exit status to the caller. A
    /// passed deadline is reported before anything else.
    pub fn run<S: AsRef<OsStr>>(
        &self,
        args: &[S],
        cwd: &str,
        call: Call<'_>,
    ) -> Result<Output, Error> {
        let env = call.env.unwrap_or(self.env);
        self.check_input(refused(args, cwd, env))?;
        let mut env = env.to_vec();
        env.retain(|(key, _)| !PATHSPEC_MODES.iter().any(|mode| key == mode));
        let argv: Vec<&OsStr> = PREFIX
            .iter()
            .map(OsStr::new)
            .chain(args.iter().map(AsRef::as_ref))
            .collect();
        let options = proc::Options {
            cwd: Some(Path::new(cwd)),
            env: Some(&env),
            timeout: call.timeout,
            input: call.input,
            ..proc::Options::default()
        };
        let output = proc::run(self.deadline, &argv, options).map_err(|e| match e {
            proc::Error::Expired => Error::Expired,
            proc::Error::Timeout => Error::Timeout,
            source => Error::Child {
                command: format!("git {} in {cwd}", joined(args)),
                source,
            },
        })?;
        if call.check && output.code != 0 {
            return Err(failed(args, &output));
        }
        Ok(output)
    }

    /// Refuses input no program can be given, for this reason, unless the
    /// deadline has passed, which is reported first.
    pub(super) fn check_input(&self, refused: Option<&'static str>) -> Result<(), Error> {
        match refused {
            Some(why) => {
                self.deadline.check()?;
                Err(Error::Invalid(why))
            }
            None => Ok(()),
        }
    }

    /// Runs a command that answers no by exiting with 1: its output when
    /// it says yes, None when it says no. Any other exit is Git's failure,
    /// an error.
    pub fn ask<S: AsRef<OsStr>>(&self, args: &[S], cwd: &str) -> Result<Option<Output>, Error> {
        let output = self.run(args, cwd, Call::UNCHECKED)?;
        match output.code {
            0 => Ok(Some(output)),
            1 => Ok(None),
            _ => Err(failed(args, &output)),
        }
    }

    /// Runs a command that looks something up and may fail in any way when
    /// there is nothing to find: its output, or None when it exits with a
    /// failure. Ended by a signal, it gave no answer, which is an error.
    pub fn find<S: AsRef<OsStr>>(&self, args: &[S], cwd: &str) -> Result<Option<Output>, Error> {
        let output = self.run(args, cwd, Call::UNCHECKED)?;
        match output.code {
            0 => Ok(Some(output)),
            ..0 => Err(failed(args, &output)),
            _ => Ok(None),
        }
    }

    /// [`Git::find`] with the stdout of what it found as text, without the
    /// line feeds that end it.
    pub fn find_text<S: AsRef<OsStr>>(
        &self,
        args: &[S],
        cwd: &str,
    ) -> Result<Option<String>, Error> {
        let output = self.find(args, cwd)?;
        output.map(|output| stdout_text(output.stdout)).transpose()
    }

    /// [`Git::ask`] with the stdout of a yes as text, without the line
    /// feeds that end it.
    pub fn ask_text<S: AsRef<OsStr>>(
        &self,
        args: &[S],
        cwd: &str,
    ) -> Result<Option<String>, Error> {
        let output = self.ask(args, cwd)?;
        output.map(|output| stdout_text(output.stdout)).transpose()
    }

    /// Git's stdout as text, without the line feeds that end it.
    pub fn out<S: AsRef<OsStr>>(
        &self,
        args: &[S],
        cwd: &str,
        call: Call<'_>,
    ) -> Result<String, Error> {
        stdout_text(self.run(args, cwd, call)?.stdout)
    }
}

/// Git's stdout as text, without the line feeds that end it.
pub(super) fn stdout_text(stdout: Vec<u8>) -> Result<String, Error> {
    let mut text = String::from_utf8(stdout).map_err(|_| Error::NotUtf8)?;
    text.truncate(text.trim_end_matches('\n').len());
    Ok(text)
}

/// The error of a command that exited with a failure.
pub(super) fn failed<S: AsRef<OsStr>>(args: &[S], output: &Output) -> Error {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = text::strip(&stderr);
    Error::Failed(if stderr.is_empty() {
        format!("git {}: exit {}", joined(args), output.code)
    } else {
        format!("git {}: {stderr}", joined(args))
    })
}

/// Why no program can be given these, if none can: a NUL anywhere, or an
/// environment variable name with `=`, which would read as part of its
/// value.
fn refused<S: AsRef<OsStr>>(
    args: &[S],
    cwd: &str,
    env: &[(OsString, OsString)],
) -> Option<&'static str> {
    if env.iter().any(|(key, _)| key.as_bytes().contains(&b'=')) {
        return Some("an environment variable name holds `=`");
    }
    let nul = |bytes: &[u8]| bytes.contains(&0);
    let in_env = env
        .iter()
        .any(|(key, value)| nul(key.as_bytes()) || nul(value.as_bytes()));
    let in_args = || args.iter().any(|arg| nul(arg.as_ref().as_bytes()));
    (in_env || in_args() || nul(cwd.as_bytes()))
        .then_some("an argument, the directory or the environment holds a NUL")
}

/// The arguments as messages show them.
fn joined<S: AsRef<OsStr>>(args: &[S]) -> String {
    let words: Vec<_> = args
        .iter()
        .map(|arg| arg.as_ref().to_string_lossy())
        .collect();
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Instant;

    use super::*;
    use crate::git::fixture::{Fixture, env};

    fn with_alias(command: &str) -> Vec<String> {
        vec![
            "-c".to_owned(),
            format!("alias.t=!{command}"),
            "t".to_owned(),
        ]
    }

    /// That Git did not start, with the system's error `errno`, whether the
    /// call checks the exit status or not. Python reports an unchecked call
    /// as exit status 128 instead.
    fn not_started(git: &Git, args: &[&str], cwd: &str, errno: i32) {
        let expected = format!("git {} in {cwd}", args.join(" "));
        for call in [Call::CHECKED, Call::UNCHECKED] {
            let result = git.run(args, cwd, call);
            let Err(Error::Child {
                command,
                source: proc::Error::NotStarted(e),
            }) = &result
            else {
                panic!("{call:?}: {result:?}");
            };
            assert_eq!(command, &expected);
            assert_eq!(e.raw_os_error(), Some(errno), "{call:?}");
        }
    }

    /// That nothing started for input no program can be given.
    fn refused_input(git: &Git, args: &[&str], cwd: &str, env: Option<&[(OsString, OsString)]>) {
        for call in [Call::CHECKED, Call::UNCHECKED] {
            let call = Call { env, ..call };
            let result = git.run(args, cwd, call);
            assert!(
                matches!(result, Err(Error::Invalid(_))),
                "{call:?}: {result:?}"
            );
        }
    }

    #[test]
    fn every_call_turns_off_optional_locks_and_fsmonitor() {
        let fx = Fixture::new();
        let git = fx.git();
        let call = Call::CHECKED;
        let locks = git.out(&with_alias("printenv GIT_OPTIONAL_LOCKS"), fx.path(), call);
        assert_eq!(locks.unwrap(), "0");
        let fsmonitor = git.out(&["config", "--get", "core.fsmonitor"], fx.path(), call);
        assert_eq!(fsmonitor.unwrap(), "false");
    }

    #[test]
    fn git_starts_in_the_directory_given() {
        let fx = Fixture::new();
        let init = fx
            .git()
            .run(&["init", "-q", "repo"], fx.path(), Call::CHECKED);
        init.unwrap();
        let marker = fs::metadata(format!("{}/repo/.git", fx.path()));
        assert!(marker.unwrap().is_dir());
    }

    #[test]
    fn the_environment_of_a_call_replaces_the_runners() {
        let mut fx = Fixture::new();
        fx.env.push(("OSS_SIDECAR_TEST".into(), "runner".into()));
        fx.env.push(("OSS_SIDECAR_RUNNER".into(), "only".into()));
        let git = fx.git();
        let args =
            with_alias("printf '%s %s' \"$OSS_SIDECAR_TEST\" \"${OSS_SIDECAR_RUNNER-unset}\"");
        let text = git.out(&args, fx.path(), Call::CHECKED);
        assert_eq!(text.unwrap(), "runner only");
        let mut own = env();
        own.push(("OSS_SIDECAR_TEST".into(), "call".into()));
        let call = Call {
            env: Some(&own),
            ..Call::CHECKED
        };
        assert_eq!(git.out(&args, fx.path(), call).unwrap(), "call unset");
    }

    #[test]
    fn a_failure_is_an_error_only_when_checked() {
        // Only the status: Git may warn on stderr where it runs.
        let fx = Fixture::new();
        let git = fx.git();
        let args = ["config", "--get", "no.such"];
        let failed = git.run(&args, fx.path(), Call::CHECKED);
        assert!(matches!(failed, Err(Error::Failed(_))), "{failed:?}");
        let output = git.run(&args, fx.path(), Call::UNCHECKED).unwrap();
        assert_eq!((output.code, output.stdout), (1, Vec::new()));
    }

    #[test]
    fn a_failure_names_the_command_and_what_git_said_or_its_status() {
        let message = |code, stderr: &str| {
            let output = Output {
                code,
                stdout: Vec::new(),
                stderr: stderr.as_bytes().to_vec(),
            };
            match failed(&["config", "--get", "a"], &output) {
                Error::Failed(message) => message,
                e => panic!("{e:?}"),
            }
        };
        assert_eq!(message(1, ""), "git config --get a: exit 1");
        assert_eq!(message(1, " \n "), "git config --get a: exit 1");
        assert_eq!(message(3, " \n why \n"), "git config --get a: why");
    }

    #[test]
    fn git_reaped_elsewhere_is_lost_whether_checked_or_not() {
        let fx = Fixture::new();
        crate::rt::proc::tests::reap_on_spawn();
        for call in [Call::CHECKED, Call::UNCHECKED] {
            let result = fx.git().run(&["--version"], fx.path(), call);
            assert!(
                matches!(
                    result,
                    Err(Error::Child {
                        source: proc::Error::Lost,
                        ..
                    })
                ),
                "{call:?}: {result:?}"
            );
        }
    }

    #[test]
    fn an_exit_status_of_128_is_git_s_own() {
        let fx = Fixture::new();
        let args = with_alias("exit 128");
        let output = fx.git().run(&args, fx.path(), Call::UNCHECKED).unwrap();
        assert_eq!(output.code, 128);
        let failed = fx.git().run(&args, fx.path(), Call::CHECKED);
        assert!(matches!(failed, Err(Error::Failed(_))), "{failed:?}");
    }

    #[test]
    fn an_argument_list_too_long_is_a_git_error() {
        let fx = Fixture::new();
        // Longer than Linux takes in one argument and than macOS takes in all.
        let long = "x".repeat(4 << 20);
        not_started(&fx.git(), &["status", &long], fx.path(), libc::E2BIG);
    }

    #[test]
    fn a_missing_directory_is_a_git_error() {
        let fx = Fixture::new();
        let missing = format!("{}/missing", fx.path());
        not_started(&fx.git(), &["status"], &missing, libc::ENOENT);
    }

    #[test]
    fn a_nul_starts_nothing() {
        let fx = Fixture::new();
        let git = fx.git();
        refused_input(&git, &["status", "a\0b"], fx.path(), None);
        let cwd = format!("{}\0", fx.path());
        refused_input(&git, &["status"], &cwd, None);
        for (key, value) in [("OSS_SIDECAR_TEST", "a\0b"), ("OSS_SIDECAR\0TEST", "x")] {
            // after a good entry, as in a real environment
            let own = [
                ("OSS_SIDECAR_OK".into(), "x".into()),
                (key.into(), value.into()),
            ];
            refused_input(&git, &["status"], fx.path(), Some(&own));
        }
    }

    #[test]
    fn a_name_with_an_equals_sign_starts_nothing() {
        let fx = Fixture::new();
        for key in ["OSS_SIDECAR=TEST", "=OSS_SIDECAR_TEST"] {
            let env = [
                ("OSS_SIDECAR_OK".into(), "x".into()),
                (key.into(), "x".into()),
            ];
            let git = Git::new(&fx.deadline, &env);
            refused_input(&git, &["status"], fx.path(), None);
        }
    }

    #[test]
    fn a_passed_deadline_wins_over_a_refusal() {
        let mut fx = Fixture::new();
        fx.deadline = Deadline::passed();
        for call in [Call::CHECKED, Call::UNCHECKED] {
            let expired = fx.git().run(&["status", "a\0b"], fx.path(), call);
            assert!(matches!(expired, Err(Error::Expired)), "{expired:?}");
        }
    }

    #[test]
    fn out_drops_the_line_feeds_at_the_end_and_wants_utf8() {
        let fx = Fixture::new();
        let git = fx.git();
        let text = git.out(
            &with_alias("printf '\\na \\n\\n'"),
            fx.path(),
            Call::CHECKED,
        );
        assert_eq!(text.unwrap(), "\na ");
        let bytes = git.out(&with_alias("printf '\\377'"), fx.path(), Call::CHECKED);
        assert!(matches!(bytes, Err(Error::NotUtf8)), "{bytes:?}");
        // As in Python, an unchecked failure still has its output read.
        let failed = with_alias("printf 'b\\n'; exit 1");
        assert_eq!(git.out(&failed, fx.path(), Call::UNCHECKED).unwrap(), "b");
    }

    #[test]
    fn a_passed_deadline_and_a_timeout_pass_through() {
        let mut fx = Fixture::new();
        fx.deadline = Deadline::passed();
        let missing = format!("{}/missing", fx.path());
        // Nothing starts: a missing directory would fail otherwise.
        let expired = fx.git().run(&["status"], &missing, Call::UNCHECKED);
        assert!(matches!(expired, Err(Error::Expired)), "{expired:?}");

        fx.deadline = Deadline::unarmed();
        let call = Call {
            timeout: Some(Duration::from_millis(50)),
            ..Call::UNCHECKED
        };
        let started = Instant::now();
        let timed_out = fx.git().run(&with_alias("sleep 5"), fx.path(), call);
        assert!(matches!(timed_out, Err(Error::Timeout)), "{timed_out:?}");
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}

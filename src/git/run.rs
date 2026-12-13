//! Starting Git and reading what it left: Python's `git.invoke`, `run`,
//! `out` and `decode`.
//!
//! Every call passes `--no-optional-locks`, so that `git status` and friends
//! never write the index or hold `index.lock` against the user's own
//! commands, and turns `core.fsmonitor` off, so that none starts a daemon
//! that outlives it.
//!
//! A child that could not start reads as Python's `OSError` and `ValueError`
//! do, with one difference: Python names the file in `str(e)`, as in
//! `[Errno 2] No such file or directory: 'git'`, and this leaves the name
//! out, since Rust does not say whether the program or the directory was
//! missing.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::str;
use std::time::Duration;

use crate::base::text;
use crate::rt::Deadline;
use crate::rt::proc::{self, Output};

/// What every call passes before its own arguments.
const PREFIX: [&str; 4] = ["git", "--no-optional-locks", "-c", "core.fsmonitor=false"];

/// The exit status `run` reports for a child that did not start, when the
/// caller does not check.
const NOT_STARTED: i32 = 128;

/// Starts Git under one deadline, in one environment.
#[derive(Debug, Clone, Copy)]
pub struct Git<'c> {
    deadline: &'c Deadline,
    env: &'c [(OsString, OsString)],
}

/// How to run one Git command, beyond its arguments and directory.
#[derive(Debug, Clone, Copy)]
pub struct Call<'a> {
    /// Whether a failure is an [`Error::Failed`] rather than an [`Output`].
    pub check: bool,
    /// The command's whole environment, instead of the runner's.
    pub env: Option<&'a [(OsString, OsString)]>,
    /// The time it may take, counted once it has started.
    pub timeout: Option<Duration>,
}

impl Call<'_> {
    /// A call whose failure is an error: Python's default.
    pub const CHECKED: Call<'static> = Call {
        check: true,
        env: None,
        timeout: None,
    };
    /// A call that leaves its exit status to the caller.
    pub const UNCHECKED: Call<'static> = Call {
        check: false,
        ..Call::CHECKED
    };
}

/// Why a Git command left no [`Output`] or text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The call's deadline passed.
    Expired,
    /// Git took longer than the call's timeout: Python's `TimeoutExpired`.
    Timeout,
    /// A checked command failed or did not start: Python's `GitError`.
    Failed(String),
    /// Text Git printed is not UTF-8, which the tool does not handle (D23).
    NotUtf8,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Expired => crate::rt::Expired.fmt(f),
            Error::Timeout => f.write_str("git timed out"),
            Error::Failed(message) => f.write_str(message),
            Error::NotUtf8 => f.write_str("git printed text that is not UTF-8"),
        }
    }
}

impl std::error::Error for Error {}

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

    /// Runs Git in `cwd`, leaving startup errors and the exit status to the
    /// caller. `call.check` plays no part here. What Python refuses with
    /// `ValueError` before it starts anything, this refuses as an
    /// `InvalidInput` error with Python's message, unless the deadline has
    /// passed.
    pub fn invoke<S: AsRef<OsStr>>(
        &self,
        args: &[S],
        cwd: &str,
        call: Call<'_>,
    ) -> Result<Output, proc::Error> {
        let env = call.env.unwrap_or(self.env);
        if let Some(why) = refused(args, cwd, env) {
            self.deadline.check()?;
            return Err(proc::Error::Os(io::Error::new(
                io::ErrorKind::InvalidInput,
                why,
            )));
        }
        let argv: Vec<&OsStr> = PREFIX
            .iter()
            .map(OsStr::new)
            .chain(args.iter().map(AsRef::as_ref))
            .collect();
        let options = proc::Options {
            cwd: Some(Path::new(cwd)),
            env: Some(env),
            timeout: call.timeout,
        };
        proc::run(self.deadline, &argv, options)
    }

    /// Runs Git in `cwd`. A checked call fails when Git fails or does not
    /// start; an unchecked one reports a start that failed as exit status
    /// 128, with Python's `str()` of the error as its stderr.
    pub fn run<S: AsRef<OsStr>>(
        &self,
        args: &[S],
        cwd: &str,
        call: Call<'_>,
    ) -> Result<Output, Error> {
        match self.invoke(args, cwd, call) {
            Ok(output) if call.check && output.code != 0 => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stderr = text::strip(&stderr);
                let message = if stderr.is_empty() {
                    format!("git {}: exit {}", joined(args), output.code)
                } else {
                    format!("git {}: {stderr}", joined(args))
                };
                Err(Error::Failed(message))
            }
            Ok(output) => Ok(output),
            Err(proc::Error::Expired) => Err(Error::Expired),
            Err(proc::Error::Timeout) => Err(Error::Timeout),
            Err(proc::Error::Os(e)) => {
                let e = NotStarted::from(e);
                if call.check {
                    let message = format!("git {} in {cwd}: {}", joined(args), e.text);
                    Err(Error::Failed(message))
                } else {
                    Ok(Output {
                        code: NOT_STARTED,
                        stdout: Vec::new(),
                        stderr: e.to_string().into_bytes(),
                    })
                }
            }
        }
    }

    /// Git's stdout as text, without the line feeds that end it.
    pub fn out<S: AsRef<OsStr>>(
        &self,
        args: &[S],
        cwd: &str,
        call: Call<'_>,
    ) -> Result<String, Error> {
        let output = self.run(args, cwd, call)?;
        let mut text = String::from_utf8(output.stdout).map_err(|_| Error::NotUtf8)?;
        text.truncate(text.trim_end_matches('\n').len());
        Ok(text)
    }
}

/// Python's message when it refuses to start a child with these, as
/// `subprocess` checks them: names with `=` first, then NULs anywhere.
fn refused<S: AsRef<OsStr>>(
    args: &[S],
    cwd: &str,
    env: &[(OsString, OsString)],
) -> Option<&'static str> {
    if env.iter().any(|(key, _)| key.as_bytes().contains(&b'=')) {
        return Some("illegal environment variable name");
    }
    let nul = |bytes: &[u8]| bytes.contains(&0);
    let in_env = env
        .iter()
        .any(|(key, value)| nul(key.as_bytes()) || nul(value.as_bytes()));
    let in_args = || args.iter().any(|arg| nul(arg.as_ref().as_bytes()));
    (in_env || in_args() || nul(cwd.as_bytes())).then_some("embedded null byte")
}

/// The arguments as Python's `' '.join(args)` shows them.
fn joined<S: AsRef<OsStr>>(args: &[S]) -> String {
    let words: Vec<_> = args
        .iter()
        .map(|arg| arg.as_ref().to_string_lossy())
        .collect();
    words.join(" ")
}

/// Why a child did not start, as Python's exception tells it.
struct NotStarted {
    /// Python's `errno`, for an `OSError`.
    errno: Option<i32>,
    /// Python's `strerror`, or the message of an error without one.
    text: String,
}

impl From<io::Error> for NotStarted {
    fn from(e: io::Error) -> NotStarted {
        let errno = e.raw_os_error();
        let mut text = e.to_string();
        if let Some(n) = errno {
            // Rust's message is the system's followed by this.
            let suffix = format!(" (os error {n})");
            if let Some(len) = text.strip_suffix(&suffix).map(str::len) {
                text.truncate(len);
            }
        }
        NotStarted { errno, text }
    }
}

impl fmt::Display for NotStarted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.errno {
            Some(n) => write!(f, "[Errno {n}] {}", self.text),
            None => f.write_str(&self.text),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Instant;

    use super::*;
    use crate::base::testdir::TestDir;

    type Env = Vec<(OsString, OsString)>;

    /// This process's environment without Git's own variables, reading no
    /// config file but the repository's, and finding no repository around
    /// the test's directory.
    fn env() -> Env {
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
    struct Fixture {
        dir: TestDir,
        deadline: Deadline,
        env: Env,
    }

    impl Fixture {
        fn new() -> Fixture {
            Fixture {
                dir: TestDir::new(),
                deadline: Deadline::unarmed(),
                env: env(),
            }
        }

        fn git(&self) -> Git<'_> {
            Git::new(&self.deadline, &self.env)
        }

        fn path(&self) -> &str {
            self.dir.path()
        }
    }

    fn with_alias(command: &str) -> Vec<String> {
        vec![
            "-c".to_owned(),
            format!("alias.t=!{command}"),
            "t".to_owned(),
        ]
    }

    /// That Git did not start: a checked call fails with `why`, and an
    /// unchecked one exits 128 with no output and `stderr`.
    fn not_started(
        git: &Git,
        args: &[&str],
        cwd: &str,
        env: Option<&[(OsString, OsString)]>,
        why: &str,
        stderr: &str,
    ) {
        let failed = git.run(
            args,
            cwd,
            Call {
                env,
                ..Call::CHECKED
            },
        );
        let expected = format!("git {} in {cwd}: {why}", args.join(" "));
        assert_eq!(failed.unwrap_err(), Error::Failed(expected));
        let output = git.run(
            args,
            cwd,
            Call {
                env,
                ..Call::UNCHECKED
            },
        );
        let output = output.unwrap();
        assert_eq!((output.code, output.stdout), (128, Vec::new()));
        assert_eq!(output.stderr, stderr.as_bytes());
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
        let fx = Fixture::new();
        let git = fx.git();
        let args = ["config", "--get", "no.such"];
        let failed = git.run(&args, fx.path(), Call::CHECKED).unwrap_err();
        let expected = "git config --get no.such: exit 1".to_owned();
        assert_eq!(failed, Error::Failed(expected));
        let output = git.run(&args, fx.path(), Call::UNCHECKED).unwrap();
        assert_eq!((output.code, output.stdout), (1, Vec::new()));

        let args = with_alias("printf ' \\n why \\n' >&2; exit 3");
        let failed = git.run(&args, fx.path(), Call::CHECKED).unwrap_err();
        let expected = format!("git {}: why", args.join(" "));
        assert_eq!(failed, Error::Failed(expected));
        assert_eq!(git.run(&args, fx.path(), Call::UNCHECKED).unwrap().code, 3);
    }

    #[test]
    fn an_argument_list_too_long_is_a_git_error() {
        let fx = Fixture::new();
        // Longer than Linux takes in one argument and than macOS takes in all.
        let long = "x".repeat(4 << 20);
        let why = "Argument list too long";
        let stderr = "[Errno 7] Argument list too long";
        not_started(&fx.git(), &["status", &long], fx.path(), None, why, stderr);
    }

    #[test]
    fn a_missing_directory_is_a_git_error() {
        let fx = Fixture::new();
        let missing = format!("{}/missing", fx.path());
        let why = "No such file or directory";
        let stderr = "[Errno 2] No such file or directory";
        not_started(&fx.git(), &["status"], &missing, None, why, stderr);
    }

    #[test]
    fn a_nul_starts_nothing() {
        let fx = Fixture::new();
        let git = fx.git();
        let why = "embedded null byte";
        not_started(&git, &["status", "a\0b"], fx.path(), None, why, why);
        let cwd = format!("{}\0", fx.path());
        not_started(&git, &["status"], &cwd, None, why, why);
        for (key, value) in [("OSS_SIDECAR_TEST", "a\0b"), ("OSS_SIDECAR\0TEST", "x")] {
            // after a good entry, as in a real environment
            let own = [
                ("OSS_SIDECAR_OK".into(), "x".into()),
                (key.into(), value.into()),
            ];
            not_started(&git, &["status"], fx.path(), Some(&own), why, why);
        }
    }

    #[test]
    fn a_name_with_an_equals_sign_starts_nothing() {
        let fx = Fixture::new();
        let why = "illegal environment variable name";
        // Python checks the names before any NUL.
        let cases = [
            ("OSS_SIDECAR=TEST", &["status", "a\0b"][..]),
            ("=OSS_SIDECAR_TEST", &["status"][..]),
        ];
        for (key, args) in cases {
            let env = [
                ("OSS_SIDECAR_OK".into(), "x".into()),
                (key.into(), "x".into()),
            ];
            let git = Git::new(&fx.deadline, &env);
            not_started(&git, args, fx.path(), None, why, why);
        }
    }

    #[test]
    fn a_passed_deadline_wins_over_a_refusal() {
        let mut fx = Fixture::new();
        fx.deadline = Deadline::passed();
        for call in [Call::CHECKED, Call::UNCHECKED] {
            let expired = fx.git().run(&["status", "a\0b"], fx.path(), call);
            assert_eq!(expired.unwrap_err(), Error::Expired);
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
        assert_eq!(bytes, Err(Error::NotUtf8));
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
        assert_eq!(expired.unwrap_err(), Error::Expired);

        fx.deadline = Deadline::unarmed();
        let call = Call {
            timeout: Some(Duration::from_millis(50)),
            ..Call::UNCHECKED
        };
        let started = Instant::now();
        let timed_out = fx.git().run(&with_alias("sleep 5"), fx.path(), call);
        assert_eq!(timed_out.unwrap_err(), Error::Timeout);
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}

//! Repositories on GitHub, and the calls of `gh` about them: Python's
//! `github`.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::time::Duration;

use crate::base::json::{self, Value};
use crate::git::{Git, SSH_PORT};
use crate::rt::proc::{self, Options, Output};

pub const HOST: &str = "github.com";

/// GitHub's documented SSH route over the HTTPS port.
const SSH_OVER_HTTPS: (&str, u16) = ("ssh.github.com", 443);

/// The host, in lower case, whose repositories ssh reaches at `host` and
/// `port`; None at a port that the tool does not know.
pub fn over_ssh(host: &str, port: u16) -> Option<String> {
    let host = host.to_lowercase();
    if (host.as_str(), port) == SSH_OVER_HTTPS {
        return Some(HOST.to_owned());
    }
    (port == SSH_PORT).then_some(host)
}

/// The time a call of `gh` that only looks something up may take.
pub const TIMEOUT: Duration = Duration::from_secs(15);

/// Why nothing is asked once the deadline of a check has passed.
pub const LATE: &str = "the check did not finish in time";

/// What keeps `gh` from asking, and from printing more than its answer.
const QUIET: [(&str, &str); 4] = [
    ("GH_PROMPT_DISABLED", "1"),
    ("GH_NO_UPDATE_NOTIFIER", "1"),
    ("GH_SPINNER_DISABLED", "1"),
    ("NO_COLOR", "1"),
];

/// Either one can put gh's request log on its stderr before the error's
/// line; `DEBUG` counts only while `GH_DEBUG` is unset (gh 2.106.1,
/// `utils.IsDebugEnabled`).
const DEBUG_VARIABLES: [&str; 2] = ["GH_DEBUG", "DEBUG"];

/// What gives `gh` a token, or another host, than the host's stored one.
pub(crate) const TOKEN_VARIABLES: [&str; 5] = [
    "GH_HOST",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];

/// A repository on a GitHub host, shown as `host/owner/name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    pub host: String,
    /// `owner/name`.
    pub full_name: String,
}

impl Repository {
    /// Whether `full_name` names this repository on its host, where case
    /// does not count.
    pub fn is_named(&self, full_name: &str) -> bool {
        self.full_name.eq_ignore_ascii_case(full_name)
    }
}

impl fmt::Display for Repository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.host, self.full_name)
    }
}

/// Runs `gh` with `args`, which name `host`, for `timeout` at most and by
/// the deadline of `git`, in its [`environment`].
pub fn run(git: &Git, host: &str, args: &[&str], timeout: Duration) -> Result<Output, proc::Error> {
    start(git, host, args, timeout, false)
}

/// The environment of `git` for a `gh` that asks nothing and logs nothing. A
/// host other than github.com gets only the token that `gh` has stored for
/// it.
pub(crate) fn environment(git: &Git, host: &str) -> Vec<(OsString, OsString)> {
    let mut env = git.env_with(&QUIET);
    env.retain(|(key, _)| {
        let any = |names: &[&str]| names.iter().any(|name| key == name);
        !any(&DEBUG_VARIABLES) && (host == HOST || !any(&TOKEN_VARIABLES))
    });
    env
}

/// Why `gh` has no token to use for `host`, another host than github.com, or
/// None when it has stored one.
pub fn no_token(git: &Git, host: &str) -> Result<Option<String>, proc::Error> {
    // --no-refresh keeps it local: a refresh would contact the host.
    let args = ["auth", "token", "--no-refresh", "--hostname", host];
    // It prints the token.
    let output = start(git, host, &args, TIMEOUT, true)?;
    if output.code == 0 {
        return Ok(None);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Ok(Some(if stderr.contains("unknown flag") {
        format!(
            "this gh has no auth token --no-refresh, so its credentials for {host} are not read"
        )
    } else {
        format!("gh has no stored credentials for {host}")
    }))
}

/// [`run`], which does not keep what `gh` prints with `discard_stdout`.
fn start(
    git: &Git,
    host: &str,
    args: &[&str],
    timeout: Duration,
    discard_stdout: bool,
) -> Result<Output, proc::Error> {
    let env = environment(git, host);
    let options = Options {
        env: Some(&env),
        timeout: Some(timeout),
        discard_stdout,
        ..Options::default()
    };
    proc::run(git.deadline(), &[&["gh"], args].concat(), options)
}

/// What `gh` prints for `args`, run as [`run`] does, or why there is
/// nothing.
pub fn print(git: &Git, host: &str, args: &[&str], timeout: Duration) -> Result<Vec<u8>, String> {
    let output = run(git, host, args, timeout).map_err(|e| unanswered(&e))?;
    match output.code {
        0 => Ok(output.stdout),
        _ => Err(format!("gh failed: {}", failure(&output))),
    }
}

/// [`print`] for an answer in JSON.
pub fn read(git: &Git, host: &str, args: &[&str], timeout: Duration) -> Result<Value, String> {
    json::loads_bytes(&print(git, host, args, timeout)?)
        .map_err(|_| "gh's answer could not be read".to_owned())
}

/// Why there is no [`Output`] of `gh`.
pub fn unanswered(e: &proc::Error) -> String {
    match e {
        proc::Error::Expired => LATE.to_owned(),
        proc::Error::Timeout => "gh did not answer in time".to_owned(),
        proc::Error::NotStarted(e) if e.kind() == io::ErrorKind::NotFound => {
            "gh is not installed".to_owned()
        }
        e => format!("gh failed: {e}"),
    }
}

/// Whether `text` has the form of a host's name.
pub(crate) fn is_host(text: &str) -> bool {
    let edge = |b: Option<&u8>| b.is_some_and(u8::is_ascii_alphanumeric);
    let bytes = text.as_bytes();
    is_word(text) && !text.contains('_') && edge(bytes.first()) && edge(bytes.last())
}

/// Whether `text` is of the characters that GitHub's names hold.
pub(crate) fn is_word(text: &str) -> bool {
    let known = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    !text.is_empty() && text.bytes().all(known)
}

/// What `gh` said of its failure: the first line on its stderr, and the last
/// one after it that starts with `gh: `, such as that which names a scope the
/// token lacks and the command that requests it (gh 2.106.1,
/// `api.ScopesSuggestion`).
pub fn failure(output: &Output) -> String {
    let lines = said(output);
    let Some((first, later)) = lines.split_first() else {
        return format!("exit {}", output.code);
    };
    match later.iter().rfind(|line| line.starts_with("gh: ")) {
        Some(hint) => redact(&format!("{first}; {hint}")),
        None => redact(first),
    }
}

/// The lines on the stderr of a program that are not blank.
pub(crate) fn said(output: &Output) -> Vec<String> {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lines = stderr.lines().map(str::trim);
    let lines = lines.filter(|line| !line.is_empty());
    lines.map(str::to_owned).collect()
}

/// `text` without the user and password of the URLs in it: what is between
/// `://` and the last `@` before a slash or a space.
pub fn redact(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (before, after) = rest.split_at(at + "://".len());
        shown.push_str(before);
        let end = after.find(|c: char| c == '/' || c.is_whitespace());
        let authority = &after[..end.unwrap_or(after.len())];
        rest = &after[authority.rfind('@').map_or(0, |at| at + 1)..];
    }
    shown + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_shown_without_their_credentials() {
        for (text, want) in [
            (
                "see https://u:tok@h.example/x and ssh://git@h/y",
                "see https://h.example/x and ssh://h/y",
            ),
            // A password may hold an `@`, and a URL follow a word.
            ("https://u:p@ss@h.example/x", "https://h.example/x"),
            ("url=1https://u:tok@h.example", "url=1https://h.example"),
            ("'https://u:tok@h.example': no", "'https://h.example': no"),
            // An `@` in the path or in the text is no credential.
            ("https://h.example/@me a@b", "https://h.example/@me a@b"),
            ("a@b", "a@b"),
        ] {
            assert_eq!(redact(text), want);
        }
    }

    fn failed(stderr: &str) -> String {
        failure(&Output {
            code: 1,
            stdout: b"{}".to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        })
    }

    #[test]
    fn a_failure_is_the_first_line_and_the_last_hint() {
        assert_eq!(failed(""), "exit 1");
        assert_eq!(failed("\n gh: Not Found\n"), "gh: Not Found");
        assert_eq!(failed("x\ny\ngh: a\ngh: b\nz\n"), "x; gh: b");
        assert_eq!(failed("to https://u:t@h/x\n"), "to https://h/x");
    }
}

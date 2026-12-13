//! What Git and ssh say about a repository's remotes: Python's
//! `git.remotes`, `remote_fetch_url`, `config_get` and `ssh_hostname`.

use std::time::Duration;

use super::run::{Call, Error, Git, decode};
use crate::base::text;
use crate::rt::Expired;
use crate::rt::proc::{self, Options};

/// The port ssh uses when nothing names another.
pub const SSH_PORT: u16 = 22;

/// The time `ssh -G` may take.
pub const SSH_TIMEOUT: Duration = Duration::from_secs(5);

impl Git<'_> {
    /// The names of the repository's remotes, as `git remote` lists them.
    /// Unlike Python, a failure is an error, never a repository without
    /// remotes.
    pub fn remotes(&self, cwd: &str) -> Result<Vec<String>, Error> {
        let names = self.out(&["remote"], cwd, Call::CHECKED)?;
        // A name may hold U+2028, so split on line feeds only.
        Ok(names
            .split('\n')
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// The remote's first fetch URL, with `url.<base>.insteadOf` applied;
    /// None when Git names none, or a URL of more than one line, which
    /// Python would cut at its first. An empty URL is empty, while Python
    /// takes it for none: neither matches.
    pub fn remote_fetch_url(&self, cwd: &str, name: &str) -> Result<Option<String>, Error> {
        // A name may start with `-`.
        let args = ["remote", "get-url", "--", name];
        let output = self.run(&args, cwd, Call::UNCHECKED)?;
        if output.code != 0 {
            return Ok(None);
        }
        let url = decode(&output.stdout)?;
        let url = url.strip_suffix('\n').unwrap_or(url);
        Ok((!url.contains('\n')).then(|| url.to_owned()))
    }

    /// A value from the repository's own config only (`--local`); None
    /// when it is not set there, or Git fails.
    pub fn config_get(&self, cwd: &str, key: &str) -> Result<Option<String>, Error> {
        let args = ["config", "--local", "--get", key];
        let output = self.run(&args, cwd, Call::UNCHECKED)?;
        if output.code != 0 {
            return Ok(None);
        }
        Ok(Some(
            decode(&output.stdout)?.trim_end_matches('\n').to_owned(),
        ))
    }

    /// The hostname and port that ssh would use for `alias`, if it resolves
    /// within `timeout`. `ssh -G` runs in the runner's environment, so that
    /// a `Match exec` sees what Git would. Only the deadline's passing is
    /// an error.
    pub fn ssh_hostname(
        &self,
        alias: &str,
        timeout: Duration,
    ) -> Result<Option<(String, u16)>, Expired> {
        let options = Options {
            cwd: None,
            env: Some(self.env),
            timeout: Some(timeout),
        };
        let output = match proc::run(self.deadline, &["ssh", "-G", "--", alias], options) {
            Ok(output) if output.code == 0 => output,
            Err(proc::Error::Expired) => return Err(Expired),
            Ok(_) | Err(proc::Error::Timeout | proc::Error::Os(_)) => return Ok(None),
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let (mut hostname, mut port) = (None, None);
        for line in text::splitlines(&stdout) {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            let found = match key {
                "hostname" => &mut hostname,
                "port" => &mut port,
                _ => continue,
            };
            found.get_or_insert_with(|| text::strip(value));
        }
        let Ok(port) = port.map_or(Ok(SSH_PORT), str::parse) else {
            return Ok(None);
        };
        Ok(hostname
            .filter(|name| !name.is_empty())
            .map(|name| (name.to_owned(), port)))
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;
    use crate::base::testdir::executable;
    use crate::git::fixture::Fixture;
    use crate::rt::Deadline;

    #[test]
    fn remotes_are_listed_by_name() {
        let fx = Fixture::repo();
        assert_eq!(fx.git().remotes(fx.path()).unwrap(), Vec::<String>::new());
        fx.setup(&["remote", "add", "upstream", "https://h.example/o/n"]);
        fx.setup(&["remote", "add", "origin", "https://h.example/me/n"]);
        assert_eq!(fx.git().remotes(fx.path()).unwrap(), ["origin", "upstream"]);
    }

    #[test]
    fn remotes_outside_a_repository_are_an_error() {
        let fx = Fixture::new();
        let listed = fx.git().remotes(fx.path());
        assert!(matches!(listed, Err(Error::Failed(_))), "{listed:?}");
    }

    #[test]
    fn a_fetch_url_is_the_first_with_instead_of_applied() {
        let fx = Fixture::repo();
        fx.setup(&["config", "url.https://h.example/.insteadOf", "hx:"]);
        fx.setup(&["remote", "add", "origin", "hx:o/n"]);
        fx.setup(&[
            "config",
            "--add",
            "remote.origin.url",
            "https://h.example/o/m",
        ]);
        fx.setup(&["config", "remote.-dash.url", "https://h.example/o/d"]);
        let git = fx.git();
        let url = |name| git.remote_fetch_url(fx.path(), name).unwrap();
        assert_eq!(url("origin").as_deref(), Some("https://h.example/o/n"));
        assert_eq!(url("-dash").as_deref(), Some("https://h.example/o/d"));
        assert_eq!(url("missing"), None);
    }

    #[test]
    fn a_fetch_url_of_more_than_one_line_is_none() {
        let fx = Fixture::repo();
        for url in ["https://h.example/o/n\nx", "https://h.example/o/n\n"] {
            fx.setup(&["config", "remote.origin.url", url]);
            let got = fx.git().remote_fetch_url(fx.path(), "origin").unwrap();
            assert_eq!(got, None, "{url:?}");
        }
    }

    #[test]
    fn config_get_reads_the_repository_config_only() {
        let mut fx = Fixture::repo();
        let global = format!("{}/global", fx.path());
        fx.setup(&["config", "--file", &global, "oss-sidecar.other", "global"]);
        fx.env.retain(|(key, _)| key != "GIT_CONFIG_GLOBAL");
        fx.env.push(("GIT_CONFIG_GLOBAL".into(), global.into()));
        fx.setup(&["config", "oss-sidecar.public", "h.example/o/n"]);
        let git = fx.git();
        let get = |key| git.config_get(fx.path(), key).unwrap();
        assert_eq!(get("oss-sidecar.public").as_deref(), Some("h.example/o/n"));
        assert_eq!(get("oss-sidecar.other"), None);
        let outside = Fixture::new();
        let got = outside.git().config_get(outside.path(), "user.name");
        assert_eq!(got.unwrap(), None);
    }

    /// `ssh` that checks how it was called, then answers for the alias.
    const SSH: &str = r#"#!/bin/sh
[ "$1 $2" = "-G --" ] || exit 9
case "$3" in
gh) printf 'user git\nhostname github.com\nhostname other\nport 22\nport 2\n' ;;
alt) printf 'hostname github.com\nport 2222\n' ;;
bare) printf 'hostname  h.example \n' ;;
bad-port) printf 'hostname h.example\nport x\n' ;;
no-host) printf 'port 22\n' ;;
empty-host) printf 'hostname \nport 22\n' ;;
failing) printf 'hostname h.example\n'; exit 1 ;;
-dash) printf 'hostname %s\n' "$OSS_SIDECAR_TEST" ;;
slow) /bin/sleep 1; printf 'hostname late.example\n' ;;
*) exit 255 ;;
esac
"#;

    /// A fixture whose PATH finds `ssh` only in its directory, as `body`.
    fn with_ssh(body: Option<&str>) -> Fixture {
        let mut fx = Fixture::new();
        if let Some(body) = body {
            executable(&format!("{}/ssh", fx.path()), body, 0o755);
        }
        fx.env.retain(|(key, _)| key != "PATH");
        fx.env.push(("PATH".into(), OsString::from(fx.path())));
        fx.env
            .push(("OSS_SIDECAR_TEST".into(), "env.example".into()));
        fx
    }

    #[test]
    fn ssh_names_the_host_and_port_it_would_use() {
        let fx = with_ssh(Some(SSH));
        let git = fx.git();
        let resolve = |alias| git.ssh_hostname(alias, SSH_TIMEOUT).unwrap();
        let host = |name: &str, port| Some((name.to_owned(), port));
        assert_eq!(resolve("gh"), host("github.com", 22));
        assert_eq!(resolve("alt"), host("github.com", 2222));
        assert_eq!(resolve("bare"), host("h.example", SSH_PORT));
        assert_eq!(resolve("-dash"), host("env.example", 22));
        for alias in ["bad-port", "no-host", "empty-host", "failing", "unknown"] {
            assert_eq!(resolve(alias), None, "{alias}");
        }
    }

    #[test]
    fn ssh_that_fails_to_answer_resolves_nothing() {
        let fx = with_ssh(Some(SSH));
        let slow = fx.git().ssh_hostname("slow", Duration::from_millis(100));
        assert_eq!(slow, Ok(None));
        let missing = with_ssh(None);
        assert_eq!(missing.git().ssh_hostname("gh", SSH_TIMEOUT), Ok(None));
    }

    #[test]
    fn ssh_after_the_deadline_is_an_error() {
        let mut fx = with_ssh(Some(SSH));
        fx.deadline = Deadline::passed();
        assert_eq!(fx.git().ssh_hostname("gh", SSH_TIMEOUT), Err(Expired));
    }
}

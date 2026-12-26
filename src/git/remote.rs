//! What Git and ssh say about a repository's remotes: Python's
//! `git.remotes`, `remote_fetch_url`, `ssh_hostname` and the calls about
//! the repository's own config.

use std::collections::BTreeSet;
use std::time::Duration;

use super::run::{Call, Error, Git};
use crate::rt::Expired;
use crate::rt::proc::{self, Options};

/// The port ssh uses when nothing names another.
pub const SSH_PORT: u16 = 22;

/// The time `ssh -G` may take.
pub const SSH_TIMEOUT: Duration = Duration::from_secs(5);

impl Git<'_> {
    /// The names of the repository's remotes that have a URL, in order. Not
    /// as `git remote` lists them: it takes any key for a remote, such as a
    /// `remote.origin.prune` in the user's own config. A failure is an error,
    /// never a repository without remotes.
    pub fn remotes(&self, cwd: &str) -> Result<Vec<String>, Error> {
        let pattern = r"^remote\..*\.(push)?url$";
        let args = ["config", "-z", "--name-only", "--get-regexp", pattern];
        let Some(output) = self.ask(&args, cwd)? else {
            return Ok(Vec::new());
        };
        let mut names = BTreeSet::new();
        for key in super::decode(&output.stdout)?.split_terminator('\0') {
            let name = key
                .strip_prefix("remote.")
                .and_then(|key| key.rsplit_once('.'));
            names.extend(name.map(|(name, _)| name.to_owned()));
        }
        Ok(names.into_iter().collect())
    }

    /// The remote's first fetch URL, with `url.<base>.insteadOf` applied;
    /// None when Git names none.
    pub fn remote_fetch_url(&self, cwd: &str, name: &str) -> Result<Option<String>, Error> {
        // A name may start with `-`.
        self.find_text(&["remote", "get-url", "--", name], cwd)
    }

    /// Every URL that Git pushes to through the remote, with
    /// `url.<base>.insteadOf` and `pushInsteadOf` applied; None when Git
    /// names none, as for a remote that only the user's config names,
    /// without a URL. A line feed in a URL ends it here.
    pub fn remote_push_urls(&self, cwd: &str, name: &str) -> Result<Option<Vec<String>>, Error> {
        let args = ["remote", "get-url", "--push", "--all", "--", name];
        let urls = self.find_text(&args, cwd)?;
        Ok(urls.map(|urls| urls.split('\n').map(str::to_owned).collect()))
    }

    /// A value from the repository's own config only (`--local`); None
    /// when it is not set there. Git's other failures, such as a config it
    /// cannot read, are errors, where Python takes them for an unset value:
    /// a config that cannot be read is not one without a link.
    pub fn config_get(&self, cwd: &str, key: &str) -> Result<Option<String>, Error> {
        // The keys are the tool's own, so 1 never means an invalid one.
        let args = ["config", "--local", "--get", key];
        self.ask_text(&args, cwd)
    }

    /// The values of `keys` as [`Git::config_get`] gives them, in one call.
    /// None of the keys may have a subsection, whose case would count.
    pub fn config_values<const N: usize>(
        &self,
        cwd: &str,
        keys: [&str; N],
    ) -> Result<[Option<String>; N], Error> {
        let pattern = format!("^({})$", keys.join("|").replace('.', r"\.").to_lowercase());
        let args = ["config", "--local", "-z", "--get-regexp", &pattern];
        let mut values = [const { None }; N];
        let Some(output) = self.ask(&args, cwd)? else {
            return Ok(values);
        };
        for entry in super::decode(&output.stdout)?.split_terminator('\0') {
            // Git gives the name in lower case, and no line feed for a key
            // without a value.
            let (name, value) = entry.split_once('\n').unwrap_or((entry, ""));
            let value = value.trim_end_matches('\n');
            if let Some(at) = keys.iter().position(|key| key.eq_ignore_ascii_case(name)) {
                values[at] = Some(value.to_owned());
            }
        }
        Ok(values)
    }

    /// Sets `key` in the repository's own config, in place of any value it
    /// has there.
    pub fn config_set(&self, cwd: &str, key: &str, value: &str) -> Result<(), Error> {
        let args = ["config", "--local", "--replace-all", key, value];
        self.run(&args, cwd, Call::CHECKED).map(drop)
    }

    /// The names of the keys in the repository's own config that the
    /// regular expression `pattern` matches, each once.
    pub fn config_names(&self, cwd: &str, pattern: &str) -> Result<Vec<String>, Error> {
        let args = [
            "config",
            "--local",
            "-z",
            "--name-only",
            "--get-regexp",
            pattern,
        ];
        let Some(output) = self.ask(&args, cwd)? else {
            return Ok(Vec::new());
        };
        let mut names: Vec<String> = Vec::new();
        for name in output.stdout.split(|byte| *byte == 0) {
            let name = super::decode(name)?;
            if !name.is_empty() && !names.iter().any(|seen| seen == name) {
                names.push(name.to_owned());
            }
        }
        Ok(names)
    }

    /// Removes `key`, which is set there, from the repository's own config.
    pub fn config_unset(&self, cwd: &str, key: &str) -> Result<(), Error> {
        let args = ["config", "--local", "--unset-all", key];
        self.run(&args, cwd, Call::CHECKED).map(drop)
    }

    /// The hostname and port that ssh would use for `alias`, if it resolves
    /// within [`SSH_TIMEOUT`]. Only the deadline's passing is an error.
    pub fn ssh_hostname(&self, alias: &str) -> Result<Option<(String, u16)>, Expired> {
        self.ssh_destination(None, alias, None, SSH_TIMEOUT)
    }

    /// [`Git::ssh_hostname`] for a URL that also names `user` or `port`,
    /// which the user's ssh config can go by. `ssh -G` runs in the runner's
    /// environment, so that a `Match exec` sees what Git would.
    pub fn ssh_destination(
        &self,
        user: Option<&str>,
        alias: &str,
        port: Option<u16>,
        timeout: Duration,
    ) -> Result<Option<(String, u16)>, Expired> {
        let port = port.map(|port| port.to_string());
        let mut args = vec!["ssh", "-G"];
        for (option, value) in [("-l", user), ("-p", port.as_deref())] {
            if let Some(value) = value {
                args.extend([option, value]);
            }
        }
        args.extend(["--", alias]);
        let options = Options {
            env: Some(self.env),
            timeout: Some(timeout),
            ..Options::default()
        };
        let output = match proc::run(self.deadline, &args, options) {
            Ok(output) if output.code == 0 => output,
            Err(proc::Error::Expired) => return Err(Expired),
            Ok(_) | Err(_) => return Ok(None),
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let (mut hostname, mut port) = (None, None);
        for line in stdout.lines() {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            let found = match key {
                "hostname" => &mut hostname,
                "port" => &mut port,
                _ => continue,
            };
            found.get_or_insert_with(|| value.trim());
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
    use std::fs;
    use std::io::Write;

    use super::*;
    use crate::base::posix_path::join;
    use crate::git::fixture::{Fixture, UNREADABLE_CONFIG};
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
    fn what_has_no_url_is_no_remote() {
        let mut fx = Fixture::repo();
        let global = join(fx.path(), "global");
        fx.setup(&["config", "--file", &global, "remote.origin.prune", "true"]);
        let url = "remote.a.b\u{2028}.pushUrl";
        fx.setup(&["config", "--file", &global, url, "https://h.example/o/n"]);
        fx.set_env("GIT_CONFIG_GLOBAL", global);
        fx.setup(&["config", "remote.origin.fetch", "+refs/heads/*:refs/x/*"]);
        assert_eq!(fx.git().remotes(fx.path()).unwrap(), ["a.b\u{2028}"]);
    }

    #[test]
    fn remotes_that_cannot_be_read_are_an_error() {
        let fx = Fixture::repo();
        fs::write(join(fx.path(), ".git/config"), "[broken\n").unwrap();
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
    fn a_config_value_is_set_alone_and_unset() {
        let fx = Fixture::repo();
        let (git, key) = (fx.git(), "oss-sidecar.allowName");
        for value in ["a", "b"] {
            fx.setup(&["config", "--add", key, value]);
        }
        for value in ["-x y", "c"] {
            git.config_set(fx.path(), key, value).unwrap();
            let all = git.out(&["config", "--get-all", key], fx.path(), Call::CHECKED);
            assert_eq!(all.unwrap(), value);
        }
        git.config_unset(fx.path(), key).unwrap();
        assert_eq!(git.config_get(fx.path(), key).unwrap(), None);
    }

    #[test]
    fn config_get_reads_the_repository_config_only() {
        let mut fx = Fixture::repo();
        let global = join(fx.path(), "global");
        fx.setup(&["config", "--file", &global, "oss-sidecar.other", "global"]);
        fx.set_env("GIT_CONFIG_GLOBAL", global);
        fx.setup(&["config", "oss-sidecar.public", "h.example/o/n"]);
        let git = fx.git();
        let get = |key| git.config_get(fx.path(), key).unwrap();
        assert_eq!(get("oss-sidecar.public").as_deref(), Some("h.example/o/n"));
        assert_eq!(get("oss-sidecar.other"), None);
    }

    #[test]
    fn several_values_are_what_config_get_gives_for_each() {
        let mut fx = Fixture::repo();
        let global = join(fx.path(), "global");
        let keys = ["oss-sidecar.store", "oss-sidecar.allowName"];
        let same = |fx: &Fixture, want: [Option<&str>; 2]| {
            let git = fx.git();
            let got = git.config_values(fx.path(), keys).unwrap();
            assert_eq!(got.each_ref().map(Option::as_deref), want);
            assert_eq!(got, keys.map(|key| git.config_get(fx.path(), key).unwrap()));
        };
        fx.setup(&["config", "--file", &global, keys[0], "global"]);
        fx.set_env("GIT_CONFIG_GLOBAL", global);
        for other in [
            "oss-sidecar.allowNames",
            "oss-sidecar.x.store",
            "oss-sidecarx.store",
        ] {
            fx.setup(&["config", other, "other"]);
        }
        same(&fx, [None, None]);
        for value in ["/a", "/b\n= c\n\n"] {
            fx.setup(&["config", "--add", keys[0], value]);
        }
        same(&fx, [Some("/b\n= c"), None]);
        let config = join(fx.path(), ".git/config");
        let mut file = fs::OpenOptions::new().append(true).open(&config).unwrap();
        file.write_all(b"[OSS-Sidecar]\n\tALLOWNAME\n").unwrap();
        same(&fx, [Some("/b\n= c"), Some("")]);
        file.write_all(b"[broken\n").unwrap();
        let got = fx.git().config_values(fx.path(), keys);
        assert!(matches!(got, Err(Error::Failed(_))), "{got:?}");
    }

    #[test]
    fn a_config_git_cannot_read_is_an_error_not_an_unset_value() {
        let fx = Fixture::repo();
        fx.setup(&["config", "oss-sidecar.public", "h.example/o/n"]);
        let config = join(fx.path(), ".git/config");
        let mut file = fs::OpenOptions::new().append(true).open(&config).unwrap();
        file.write_all(b"[broken\n").unwrap();
        let got = fx.git().config_get(fx.path(), "oss-sidecar.public");
        assert!(matches!(got, Err(Error::Failed(_))), "{got:?}");

        let outside = Fixture::new();
        let got = outside
            .git()
            .config_get(outside.path(), "oss-sidecar.public");
        assert!(matches!(got, Err(Error::Failed(_))), "{got:?}");
    }

    #[test]
    fn any_failure_but_an_unset_key_is_an_error() {
        let fx = Fixture::with_program("git", Some(UNREADABLE_CONFIG));
        let got = fx.git().config_get(fx.path(), "oss-sidecar.public");
        assert!(matches!(got, Err(Error::Failed(_))), "{got:?}");
    }

    #[test]
    fn git_that_does_not_start_is_an_error_not_a_missing_value() {
        let fx = Fixture::new();
        let missing = join(fx.path(), "missing");
        let git = fx.git();
        let not_started = |result: &Result<Option<String>, Error>| {
            result
                .as_ref()
                .is_err_and(|e| e.to_string().contains("could not start"))
        };
        let url = git.remote_fetch_url(&missing, "origin");
        assert!(not_started(&url), "{url:?}");
        let value = git.config_get(&missing, "oss-sidecar.public");
        assert!(not_started(&value), "{value:?}");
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
        let mut fx = Fixture::with_program("ssh", body);
        fx.set_env("OSS_SIDECAR_TEST", "env.example");
        fx
    }

    #[test]
    fn ssh_names_the_host_and_port_it_would_use() {
        let fx = with_ssh(Some(SSH));
        let git = fx.git();
        let resolve = |alias| git.ssh_hostname(alias).unwrap();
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
        let slow = fx
            .git()
            .ssh_destination(None, "slow", None, Duration::from_millis(100));
        assert_eq!(slow, Ok(None));
        let missing = with_ssh(None);
        assert_eq!(missing.git().ssh_hostname("gh"), Ok(None));
    }

    #[test]
    fn ssh_after_the_deadline_is_an_error() {
        let mut fx = with_ssh(Some(SSH));
        fx.deadline = Deadline::passed();
        assert_eq!(fx.git().ssh_hostname("gh"), Err(Expired));
    }
}

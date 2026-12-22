//! `new --remote`: creates the sidecar's repository on a GitHub host,
//! private, and pushes the first commit to it.
//!
//! [`Plan::confirmed`] settles what it depends on before `new` writes
//! anything, and [`Plan::publish`] runs between the first commit and the
//! link. The push runs apart from the user's Git configuration, so that it
//! reaches the URL that was checked. See `new --remote` under CLI in
//! docs/design.md.

use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::os::unix::ffi::OsStrExt;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

use crate::base::json::{self, Value};
use crate::base::shlex::quote;
use crate::base::text;
use crate::git::{self, Call, Git};
use crate::github::{self, Repository, is_host, is_word, redact, said};
use crate::report::Report;
use crate::rt::proc::Output;

type Result<T> = std::result::Result<T, String>;

/// The time one call of `gh` may take.
const GH_TIMEOUT: Duration = Duration::from_secs(60);
const PUSH_TIMEOUT: Duration = Duration::from_secs(300);

/// The keys that `git init` writes, the only ones that the sidecar's config
/// may hold until the push is done.
const INIT_KEYS: [&str; 9] = [
    "core.repositoryformatversion",
    "core.filemode",
    "core.bare",
    "core.logallrefupdates",
    "core.ignorecase",
    "core.precomposeunicode",
    "core.symlinks",
    "extensions.objectformat",
    "extensions.refstorage",
];

/// What would change what the push runs, have it ask, or trace it, besides
/// the variables that start with one of [`REMOVED_PREFIXES`].
const REMOVED: [&str; 4] = [
    "GIT_EXEC_PATH",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_CURL_VERBOSE",
];
const REMOVED_PREFIXES: [&str; 2] = ["GIT_CONFIG", "GIT_TRACE"];

/// The first line of `gh` for a client error, with which GitHub made
/// nothing: the message of the body with the status, or the status alone
/// (gh 2.106.1, `pkg/cmd/api/api.go`). A refusal that it words in another
/// way counts as one whose outcome is unknown.
static REFUSED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^gh: (.*\(HTTP 4[0-9]{2}\)|HTTP 4[0-9]{2})$").expect("a valid pattern")
});

/// The question and what is said meanwhile go to stderr, the findings to
/// stdout at the end.
pub(super) fn require_terminal() -> Result<()> {
    if io::stdin().is_terminal() && io::stderr().is_terminal() {
        return Ok(());
    }
    Err("--remote asks before it creates the repository, and there is no terminal".to_owned())
}

/// Tells on stderr what was done and what comes next, so that it is known
/// how far a command came that Ctrl-C ends.
fn tell(what: &str) {
    let line = text::one_line(&format!("{} new: {what}", crate::NAME));
    // A terminal that is gone does not stop it halfway.
    let _ = writeln!(io::stderr(), "{line}");
}

/// The repository to create, which the user has agreed to.
#[derive(Debug)]
pub(super) struct Plan {
    repository: Repository,
    /// The URL to push to.
    url: String,
    /// Whether `gh` is set to use SSH for the host.
    ssh: bool,
}

impl Plan {
    /// Settles where the sidecar named `name` is published, and asks the
    /// user. Nothing on the host has changed.
    pub(super) fn confirmed(git: &Git, name: &str) -> Result<Plan> {
        let plan = Plan::prepare(git, name)?;
        eprint!(
            "Create the private repository {} and push the first commit to it? [y/N] ",
            plan.repository
        );
        let mut answer = String::new();
        let read = io::stdin().read_line(&mut answer);
        read.map_err(|e| format!("the answer could not be read: {e}"))?;
        match answer.trim().to_lowercase().as_str() {
            "y" | "yes" => Ok(plan),
            _ => Err(format!(
                "{} was not confirmed; nothing was written",
                plan.repository
            )),
        }
    }

    fn prepare(git: &Git, name: &str) -> Result<Plan> {
        if let Some(why) = name_problem(name) {
            let name = quote(name);
            return Err(format!(
                "--remote: GitHub {why}, unlike {name}; pass --name"
            ));
        }
        if git.var("GIT_SSL_NO_VERIFY").is_some() {
            let why = "GIT_SSL_NO_VERIFY is set, so the push would not check the host";
            return Err(format!("--remote: {why}"));
        }
        let host = git.var("GH_HOST").filter(|host| !host.is_empty());
        let host = host.map_or(github::HOST.into(), |host| host.to_string_lossy());
        let host = host.to_lowercase();
        if !is_host(&host) {
            return Err("--remote: GH_HOST is not a host name".to_owned());
        }
        let failed = |what, why| format!("--remote: {what} on {host} is not known: {why}");
        let args = ["api", "--hostname", &host, "user"];
        let user = read(git, &host, &args).map_err(|why| failed("your account", why))?;
        let login = user["login"].as_str().filter(|login| is_word(login));
        let owner = login.ok_or_else(|| failed("your account", "gh gave no login".to_owned()))?;
        let args = ["config", "get", "git_protocol", "--host", &host];
        let protocol = call(git, &host, &args).map_err(|why| failed("gh's git_protocol", why))?;
        let ssh = match text::strip(&String::from_utf8_lossy(&protocol)) {
            "" | "https" => false,
            "ssh" => true,
            _ => {
                let why = "it is neither https nor ssh".to_owned();
                return Err(format!("--remote: gh's git_protocol for {host}: {why}"));
            }
        };
        let full_name = format!("{owner}/{name}");
        Ok(Plan {
            url: format!("https://{host}/{full_name}.git"),
            repository: Repository { host, full_name },
            ssh,
        })
    }

    /// Creates the repository and pushes the first commit of the sidecar at
    /// `store` to it. What is left undone, and how to finish it, goes to
    /// `report` as what needs the user.
    pub(super) fn publish(&self, git: &Git, store: &str, report: &mut Report) {
        let env = self.push_env(git);
        let publication = Publication {
            plan: self,
            gh: git,
            git: Git::new(git.deadline(), &env),
            store,
        };
        if let Err(why) = publication.run(report) {
            report.problem("not-published", why);
        }
    }

    /// The environment of Git for the publication: with no config of the
    /// user's or the system's or from variables, no question and no trace.
    /// `gh` has it too, as Git's credential helper.
    fn push_env(&self, git: &Git) -> Vec<(OsString, OsString)> {
        let mut env = github::environment(git, &self.repository.host);
        env.retain(|(key, _)| {
            let starts = |prefix: &&str| key.as_bytes().starts_with(prefix.as_bytes());
            !REMOVED.iter().any(|name| key == name) && !REMOVED_PREFIXES.iter().any(starts)
        });
        let set = [
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_TERMINAL_PROMPT", "0"),
        ];
        env.extend(set.map(|(key, value)| (key.into(), value.into())));
        env
    }

    /// The options of Git for the push: no hooks, no redirects, and the
    /// credentials that `gh` has, for the host alone.
    fn transport(&self) -> Vec<String> {
        let host = &self.repository.host;
        let config = [
            "core.hooksPath=/dev/null",
            "http.followRedirects=false",
            "credential.helper=",
            &format!("credential.https://{host}.helper=!gh auth git-credential"),
        ];
        let options = config.iter().flat_map(|set| ["-c", set]);
        options.map(str::to_owned).collect()
    }
}

/// What GitHub keeps of a name as it is, when `name` is not such a one.
fn name_problem(name: &str) -> Option<&'static str> {
    let ends = |end: &str| name.to_lowercase().ends_with(end);
    if !is_word(name) || name.len() > 100 || matches!(name, "." | "..") {
        Some("keeps only names of 1 to 100 ASCII letters, digits, -, _ and .")
    } else if ends(".git") || ends(".wiki") {
        Some("keeps no name that ends in .git or .wiki")
    } else {
        None
    }
}

/// What `gh` prints for `args`, or why there is nothing.
fn call(git: &Git, host: &str, args: &[&str]) -> Result<Vec<u8>> {
    let output = github::run(git, host, args, GH_TIMEOUT);
    let output = output.map_err(|e| github::unanswered(&e))?;
    match output.code {
        0 => Ok(output.stdout),
        _ => Err(format!("gh failed: {}", github::failure(&output))),
    }
}

/// [`call`] for an answer in JSON.
fn read(git: &Git, host: &str, args: &[&str]) -> Result<Value> {
    json::loads_bytes(&call(git, host, args)?)
        .map_err(|_| "gh's answer could not be read".to_owned())
}

struct Publication<'p> {
    plan: &'p Plan,
    /// The user's own environment, for `gh`.
    gh: &'p Git<'p>,
    /// Apart from the user's configuration.
    git: Git<'p>,
    store: &'p str,
}

impl Publication<'_> {
    fn run(&self, report: &mut Report) -> Result<()> {
        let Plan {
            repository,
            url,
            ssh,
        } = self.plan;
        let store = self.store;
        let nothing = |why: String| format!("{why}, so {repository} was not created");
        let (commit, branch) = self.head().map_err(nothing)?;
        self.check_config().map_err(nothing)?;

        tell(&format!("{store} is made; creating {repository}"));
        let id = self.create(&branch)?;
        let kept = |why: String| {
            format!(
                "{repository} was created, but {why}; nothing was pushed to it; once that is \
                 settled, {}",
                self.by_hand(url, &branch)
            )
        };
        tell(&format!("{repository} is created; checking it"));
        let origin = self.check(id).map_err(kept)?;
        self.check_config().map_err(kept)?;
        tell(&format!("{repository} is private; pushing {branch} to it"));
        report.add("created", format!("{repository}, private, on GitHub"));

        self.push(&commit, &branch).map_err(|why| {
            format!(
                "the push to {repository} {why}; whether it reached it is unknown; to push again, {}",
                self.by_hand(&origin, &branch)
            )
        })?;
        tell(&format!("{branch} is pushed to {repository}"));
        report.add("pushed", format!("{branch} to {repository}"));

        let what = format!("origin of {store}, as the upstream of {branch}");
        if let Err(why) = self.set_origin(&origin, &commit, &branch) {
            report.problem("not-set", format!("{what}: {why}"));
            return Ok(());
        }
        report.add("set", format!("{what}, to {origin}"));
        if *ssh && origin == *url {
            let why = format!("GitHub gave no SSH URL of the expected form for {repository}");
            report.add("note", format!("origin uses HTTPS: {why}"));
        }
        Ok(())
    }

    /// How to push by hand to `url`, which also makes it the upstream. The
    /// user's config can send the push elsewhere, which `doctor` sees.
    fn by_hand(&self, url: &str, branch: &str) -> String {
        let (store, name) = (quote(self.store), crate::NAME);
        format!(
            "run git -C {store} remote add origin {url}, then {name} doctor there to see that it \
             is private, then {}",
            self.push_upstream(branch)
        )
    }

    fn push_upstream(&self, branch: &str) -> String {
        let (store, branch) = (quote(self.store), quote(branch));
        format!("git -C {store} push -u origin {branch}")
    }

    /// The commit of HEAD and the branch that it is on.
    fn head(&self) -> Result<(String, String)> {
        let args = ["rev-parse", "--verify", "HEAD^{commit}"];
        let commit = self.git.out(&args, self.store, Call::CHECKED);
        let args = ["symbolic-ref", "--quiet", "HEAD"];
        let on = self.git.ask_text(&args, self.store);
        let (commit, on) = (commit.map_err(shown)?, on.map_err(shown)?);
        match on.as_deref().and_then(|on| on.strip_prefix("refs/heads/")) {
            Some(branch) => Ok((commit, branch.to_owned())),
            None => Err(format!("HEAD of {} is on no branch", self.store)),
        }
    }

    /// Refuses a config with more than `git init` writes, which could change
    /// where the push goes.
    fn check_config(&self) -> Result<()> {
        let keys = self.git.config_names(self.store, ".");
        let mut keys = keys.map_err(shown)?;
        keys.retain(|key| !INIT_KEYS.contains(&key.to_lowercase().as_str()));
        if keys.is_empty() {
            return Ok(());
        }
        Err(format!(
            "the Git config of {} holds {}, as a Git hook of the first commit could add",
            self.store,
            // A key may hold a URL.
            redact(&keys.join(", "))
        ))
    }

    /// Creates the repository, and returns its ID.
    fn create(&self, branch: &str) -> Result<u64> {
        let repository = &self.plan.repository;
        let Repository { host, full_name } = repository;
        let name = full_name.split_once('/').map_or("", |(_, name)| name);
        let name = format!("name={name}");
        let args = [
            &["api", "--hostname", host, "--method", "POST", "user/repos"][..],
            &["-f", &name, "-F", "private=true", "-F", "auto_init=false"],
        ];
        let unknown = |why: &str| {
            format!(
                "whether {repository} was created is unknown: {why}; once it is there, {}",
                self.by_hand(&self.plan.url, branch)
            )
        };
        let output = github::run(self.gh, host, &args.concat(), GH_TIMEOUT)
            .map_err(|e| unknown(&github::unanswered(&e)))?;
        if output.code != 0 {
            let why = github::failure(&output);
            // A status on a later line is not that of the answer.
            if !said(&output)
                .first()
                .is_some_and(|line| REFUSED.is_match(line))
            {
                return Err(unknown(&why));
            }
            let reason = reason(&output).map(|reason| format!("{reason}; "));
            return Err(format!(
                "GitHub refused to create {repository}: {}{why}; to publish it by hand, create a \
                 private repository, then {}",
                reason.unwrap_or_default(),
                self.by_hand("<its URL>", branch)
            ));
        }
        let made = json::loads_bytes(&output.stdout).unwrap_or_default();
        match made["id"].as_u64() {
            Some(id) if made["full_name"] == full_name.as_str() => Ok(id),
            _ => Err(unknown("gh's answer does not name it")),
        }
    }

    /// Checks that the repository with this ID is there, private, and
    /// returns the URL for `origin`: over SSH when `gh` uses that and GitHub
    /// gives the URL that is expected.
    fn check(&self, id: u64) -> Result<String> {
        let Plan {
            repository,
            url,
            ssh,
        } = self.plan;
        let Repository { host, full_name } = repository;
        let path = format!("repos/{full_name}");
        let found = read(self.gh, host, &["api", "--hostname", host, &path])?;
        if found["id"].as_u64() != Some(id) || found["full_name"] != full_name.as_str() {
            return Err("GitHub answered for another repository".to_owned());
        }
        if found["private"] != true || found["visibility"] != "private" {
            return Err("GitHub does not say that it is private".to_owned());
        }
        if found["clone_url"] != url.as_str() {
            return Err(format!("GitHub gave another URL for it than {url}"));
        }
        let ssh_url = format!("git@{host}:{full_name}.git");
        Ok(match *ssh && found["ssh_url"] == ssh_url.as_str() {
            true => ssh_url,
            false => url.clone(),
        })
    }

    /// Pushes `commit` as `branch`, to the checked URL itself.
    fn push(&self, commit: &str, branch: &str) -> Result<()> {
        let mut args = self.plan.transport();
        let refspec = format!("{commit}:refs/heads/{branch}");
        let push = [
            "push",
            "--no-verify",
            "--no-follow-tags",
            "--recurse-submodules=no",
            "--quiet",
            &self.plan.url,
            &refspec,
        ];
        args.extend(push.map(str::to_owned));
        let call = Call {
            timeout: Some(PUSH_TIMEOUT),
            ..Call::UNCHECKED
        };
        match self.git.run(&args, self.store, call) {
            Ok(output) if output.code == 0 => Ok(()),
            Ok(output) => Err(format!("failed: {}", last_lines(&output))),
            Err(git::Error::Timeout) => Err("did not finish in time".to_owned()),
            Err(e) => Err(format!("failed: {}", shown(e))),
        }
    }

    /// Adds `origin`, with `commit` as what it has of `branch`, and makes
    /// that the branch's upstream. The error says how to go on.
    fn set_origin(&self, url: &str, commit: &str, branch: &str) -> Result<()> {
        let set = |args: &[&str]| self.git.run(args, self.store, Call::CHECKED).map_err(shown);
        set(&["remote", "add", "origin", url])
            .map_err(|why| format!("{why}; {}", self.by_hand(url, branch)))?;
        let tracking = format!("refs/remotes/origin/{branch}");
        let upstream = format!("--set-upstream-to=origin/{branch}");
        set(&["update-ref", &tracking, commit])
            .and_then(|_| set(&["branch", "--quiet", &upstream, "--", branch]))
            .map_err(|why| format!("{why}; run {}", self.push_upstream(branch)))?;
        Ok(())
    }
}

/// A failure of Git for the user, without the credentials of a URL in it.
fn shown(e: git::Error) -> String {
    redact(&e.to_string())
}

/// GitHub's reason for a refusal, such as a name already taken, which `gh`
/// leaves in the errors of the body that it prints on stdout.
fn reason(output: &Output) -> Option<String> {
    let body = json::loads_bytes(&output.stdout).ok()?;
    let mut said = body["errors"].as_array()?.iter().filter_map(|error| {
        let text = error.as_str().or_else(|| error["message"].as_str())?;
        Some(text::strip(text)).filter(|text| !text.is_empty())
    });
    said.next().map(redact)
}

/// The last lines on the stderr of a Git that failed.
fn last_lines(output: &Output) -> String {
    let lines = said(output);
    match lines.len() {
        0 => format!("exit {}", output.code),
        count => redact(&lines[count.saturating_sub(3)..].join("; ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::fixture::Fixture;
    use crate::rt::Deadline;

    #[test]
    fn names_that_github_keeps() {
        for good in ["foo-local", "a", "a.b_c-d", &"x".repeat(100)] {
            assert_eq!(name_problem(good), None, "{good}");
        }
        for bad in [
            "",
            ".",
            "..",
            &"x".repeat(101),
            "foo local",
            "f\u{f6}o",
            "foo.git",
            "foo.WIKI",
            "a/b",
        ] {
            assert!(name_problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn only_a_client_error_is_a_refusal() {
        for line in [
            "gh: Repository creation failed. (HTTP 422)",
            "gh: HTTP 422",
            "gh: HTTP 404",
        ] {
            assert!(REFUSED.is_match(line), "{line}");
        }
        for line in [
            "gh: HTTP 502",
            "gh: HTTP 4220",
            "gh: Server Error (HTTP 502)",
            "gh: upstream said (HTTP 422) earlier; Server Error (HTTP 502)",
            "gh: upstream said gh: HTTP 422",
            "gh: name already exists on this account",
            "gh: name already exists (Validation Failed)",
            "exit 1",
        ] {
            assert!(!REFUSED.is_match(line), "{line}");
        }
    }

    #[test]
    fn the_reason_is_the_first_error_that_says_something() {
        for (body, want) in [
            ("", None),
            ("not json", None),
            ("[]", None),
            (r#"{"errors": "x"}"#, None),
            (
                r#"{"errors": [{}, 3, {"code": "x"}, {"message": 4}, {"message": " "}]}"#,
                None,
            ),
            (r#"{"errors": ["", "x", "y"]}"#, Some("x")),
            (
                r#"{"errors": [{"code": "x"}, {"message": "see https://u:t@h.example/"}]}"#,
                Some("see https://h.example/"),
            ),
        ] {
            let output = Output {
                code: 1,
                stdout: body.into(),
                stderr: Vec::new(),
            };
            assert_eq!(reason(&output).as_deref(), want, "{body}");
        }
    }

    #[test]
    fn a_creation_without_an_answer_may_have_happened() {
        let fx = Fixture::new();
        let deadline = Deadline::passed();
        let git = fx.git().by(&deadline);
        let plan = plan("github.com");
        let publication = Publication {
            plan: &plan,
            gh: &git,
            git,
            store: "/s",
        };
        let why = publication.create("main").unwrap_err();
        let unknown = "whether github.com/me/foo was created is unknown: gh failed: ";
        assert!(why.starts_with(unknown), "{why}");
    }

    fn plan(host: &str) -> Plan {
        Plan {
            repository: Repository {
                host: host.to_owned(),
                full_name: "me/foo".to_owned(),
            },
            url: format!("https://{host}/me/foo.git"),
            ssh: false,
        }
    }

    #[test]
    fn a_failure_of_git_is_its_last_lines() {
        let failed = |stderr: &str| {
            last_lines(&Output {
                code: 128,
                stdout: Vec::new(),
                stderr: stderr.into(),
            })
        };
        assert_eq!(failed("\n"), "exit 128");
        assert_eq!(
            failed("a\nb\n\nc https://u:t@h/x\nd\n"),
            "b; c https://h/x; d"
        );
    }

    #[test]
    fn a_push_gets_no_token_of_another_host_and_no_git_config() {
        let mut fx = Fixture::new();
        for name in github::TOKEN_VARIABLES {
            fx.set_env(name, "x");
        }
        for name in REMOVED {
            fx.set_env(name, "x");
        }
        for name in ["GIT_CONFIG_COUNT", "GIT_TRACE_PACKET", "GH_DEBUG", "DEBUG"] {
            fx.set_env(name, "x");
        }
        for (host, token) in [("github.com", true), ("ghe.example", false)] {
            let plan = plan(host);
            let env = plan.push_env(&fx.git());
            let value = |name: &str| env.iter().find(|(key, _)| key == name).map(|(_, v)| v);
            for name in github::TOKEN_VARIABLES {
                assert_eq!(value(name).is_some(), token, "{host} {name}");
            }
            for name in REMOVED {
                assert_eq!(value(name), None, "{name}");
            }
            let of_git = |(key, value): &(OsString, OsString)| {
                let key = key.to_str().filter(|key| key.starts_with("GIT_"))?;
                Some(format!("{key}={}", value.to_str().unwrap()))
            };
            let mut of_git: Vec<String> = env.iter().filter_map(of_git).collect();
            of_git.retain(|set| !set.starts_with("GIT_CEILING"));
            let want = [
                "GIT_CONFIG_GLOBAL=/dev/null",
                "GIT_CONFIG_NOSYSTEM=1",
                "GIT_TERMINAL_PROMPT=0",
            ];
            assert_eq!(of_git, want);
            assert!(value("GH_DEBUG").or(value("DEBUG")).is_none());
        }
    }
}

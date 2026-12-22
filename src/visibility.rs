//! Whether the repositories that the sidecar's push URLs name are private.
//!
//! Only a URL in a strict GitHub form is looked up, and only on github.com
//! or a host that `gh` has stored credentials for, so that no token goes to
//! another host. See Visibility under CLI in docs/design.md.

use std::collections::HashMap;
use std::io;
use std::time::{Duration, Instant};

use crate::base::json;
use crate::git::{Git, SSH_PORT, SSH_TIMEOUT};
use crate::github::{self, Repository, redact};
use crate::rt::proc;
use crate::rt::{Deadline, Expired};

/// The time the whole check may take.
const TIMEOUT: Duration = Duration::from_secs(45);

/// GitHub's documented SSH route over the HTTPS port.
const SSH_OVER_HTTPS: (&str, u16) = ("ssh.github.com", 443);

const LATE: &str = "the check did not finish in time";

/// What the check found of one push URL, or why it could not look.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub state: State,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Private,
    NotPrivate,
    /// Whether it is private is unknown.
    Unchecked,
}

/// What is known of a repository: the state, and the visibility that GitHub
/// gave or why it is unknown.
type Answer = (State, String);

/// A finding for each push URL of the remotes of the sidecar at `store`.
/// The environment of `git` must not choose another repository, as
/// `GIT_DIR` would.
pub fn check(git: &Git, store: &str) -> Result<Vec<Finding>, Expired> {
    let deadline = Deadline::armed(Instant::now(), TIMEOUT)?;
    Ok(check_by(&git.by(&deadline), store))
}

/// [`check`] by the deadline of `git`, past which nothing more is asked.
fn check_by(git: &Git, store: &str) -> Vec<Finding> {
    let unchecked = |message| Finding {
        state: State::Unchecked,
        message,
    };
    // Without Git's own message, which may hold a URL.
    let unlisted = |what: String| {
        unchecked(format!(
            "{what} could not be listed, so whether it pushes to a private repository is unknown"
        ))
    };
    let Ok(names) = git.remotes(store) else {
        return vec![unlisted(format!("{store}: the remotes"))];
    };
    let mut checker = Checker {
        git,
        destinations: HashMap::new(),
        answers: HashMap::new(),
    };
    let mut findings = Vec::new();
    for name in &names {
        let remote = format!("{store}: remote {name}");
        let Ok(Some(urls)) = git.remote_push_urls(store, name) else {
            findings.push(unlisted(format!("{remote}: its push URLs")));
            continue;
        };
        for (index, url) in urls.iter().enumerate() {
            findings.push(match PushUrl::parse(url) {
                Some(parsed) => {
                    let (state, what) = checker.check(&parsed);
                    let message = format!("{remote} pushes to {}: {what}", redact(url));
                    Finding { state, message }
                }
                // Not shown, since a secret may be anywhere in it.
                None => unchecked(format!(
                    "{remote}: its push URL {} is no GitHub repository URL that the check reads, \
                     so whether it is private is unknown",
                    index + 1
                )),
            });
        }
    }
    findings
}

/// Asks ssh once about each destination, and GitHub about each repository.
struct Checker<'g> {
    git: &'g Git<'g>,
    /// The host of a URL's repository, or why it is unknown.
    destinations: HashMap<Destination, Result<String, &'static str>>,
    answers: HashMap<String, Answer>,
}

/// The user, the host and the port that an SSH URL gives ssh.
type Destination = (Option<String>, String, Option<u16>);

impl Checker<'_> {
    /// What is known of the repository that `url` names, and how to say so.
    fn check(&mut self, url: &PushUrl) -> Answer {
        let host = match &url.route {
            Route::Https(host) => Ok(host.to_lowercase()),
            Route::Ssh(destination) => self
                .destinations
                .entry(destination.clone())
                .or_insert_with(|| ssh_host(self.git, destination))
                .clone(),
        };
        let unknown = |why: &str| {
            let message = format!("whether it is private is unknown; {why}");
            (State::Unchecked, message)
        };
        let repository = match host {
            Ok(host) => Repository {
                host,
                full_name: url.full_name.to_owned(),
            },
            Err(why) => return unknown(why),
        };
        let (state, what) = self
            .answers
            .entry(repository.to_string().to_lowercase())
            .or_insert_with(|| look_up(self.git, &repository));
        match state {
            State::Private => (State::Private, format!("{repository} is {what}")),
            State::NotPrivate => {
                let message = format!("{repository} is {what}, not private");
                (State::NotPrivate, message)
            }
            State::Unchecked => unknown(what),
        }
    }
}

/// The GitHub host that ssh reaches at `destination`, or why it is unknown.
fn ssh_host(git: &Git, destination: &Destination) -> Result<String, &'static str> {
    let (user, host, port) = destination;
    match git.ssh_destination(user.as_deref(), host, *port, SSH_TIMEOUT) {
        Err(Expired) => Err(LATE),
        Ok(Some((host, port))) => {
            let host = host.to_lowercase();
            if (host.as_str(), port) == SSH_OVER_HTTPS {
                Ok(github::HOST.to_owned())
            } else if port == SSH_PORT {
                Ok(host)
            } else {
                Err("ssh takes it to a port that the check does not know")
            }
        }
        Ok(None) => Err("ssh names no host for it"),
    }
}

/// Asks GitHub for the visibility of `repository`.
fn look_up(git: &Git, repository: &Repository) -> Answer {
    ask(git, repository).unwrap_or_else(|why| (State::Unchecked, why))
}

/// [`look_up`], with why there is no answer as the error.
fn ask(git: &Git, repository: &Repository) -> Result<Answer, String> {
    let host = &repository.host;
    let gh = |args: &[&str], discard_stdout| {
        github::run(git, host, args, discard_stdout).map_err(|e| match e {
            proc::Error::Expired => LATE.to_owned(),
            proc::Error::Timeout => "gh did not answer in time".to_owned(),
            proc::Error::NotStarted(e) if e.kind() == io::ErrorKind::NotFound => {
                "gh is not installed".to_owned()
            }
            e => format!("gh failed: {e}"),
        })
    };
    if host != github::HOST {
        // --no-refresh keeps it local: a refresh would contact the host.
        let token = gh(
            &["auth", "token", "--no-refresh", "--hostname", host],
            // The token itself.
            true,
        )?;
        if String::from_utf8_lossy(&token.stderr).contains("unknown flag") {
            return Err(format!(
                "this gh has no auth token --no-refresh, so its credentials for {host} are not \
                 read"
            ));
        }
        if token.code != 0 {
            return Err(format!("gh has no stored credentials for {host}"));
        }
    }
    let path = format!("repos/{}", repository.full_name);
    let answer = gh(&["api", "--hostname", host, &path], false)?;
    if answer.code != 0 {
        return Err(format!("gh failed: {}", github::failure(&answer)));
    }
    let Ok(answer) = json::loads_bytes(&answer.stdout) else {
        return Err("gh's answer could not be read".to_owned());
    };
    let full_name = answer["full_name"].as_str().unwrap_or_default();
    if !repository.is_named(full_name) {
        // Anything but a name may hold anything.
        let other = match is_full_name(full_name) {
            true => format!(" {full_name}"),
            false => String::new(),
        };
        return Err(format!(
            "GitHub answered for another repository{other}, as after a rename"
        ));
    }
    match answer["visibility"].as_str() {
        Some(private @ "private") => Ok((State::Private, private.to_owned())),
        Some(open @ ("public" | "internal")) => Ok((State::NotPrivate, open.to_owned())),
        _ => Err("GitHub gave no visibility that the check knows".to_owned()),
    }
}

/// A push URL in one of the forms that the check reads, which have no place
/// for a password.
#[derive(Debug, PartialEq, Eq)]
struct PushUrl<'u> {
    route: Route,
    /// `owner/name`.
    full_name: &'u str,
}

#[derive(Debug, PartialEq, Eq)]
enum Route {
    /// The host.
    Https(String),
    Ssh(Destination),
}

impl PushUrl<'_> {
    /// Reads `https://host/owner/name`, `ssh://[user@]host[:port]/owner/name`
    /// or `[user@]host:owner/name`, each with `.git` or not.
    fn parse(url: &str) -> Option<PushUrl<'_>> {
        let ssh = |authority: &str, port| {
            let (user, host) = match authority.split_once('@') {
                Some((user, host)) => (Some(user), host),
                None => (None, authority),
            };
            // An alias in the user's ssh config may hold a `_`.
            (is_word(host) && !host.starts_with('-') && user.is_none_or(is_word))
                .then(|| Route::Ssh((user.map(str::to_owned), host.to_owned(), port)))
        };
        let (route, path) = if let Some(rest) = url.strip_prefix("https://") {
            let (host, path) = rest.split_once('/')?;
            (is_host(host).then(|| Route::Https(host.to_owned())), path)
        } else if let Some(rest) = url.strip_prefix("ssh://") {
            let (authority, path) = rest.split_once('/')?;
            let route = match authority.rsplit_once(':') {
                None => ssh(authority, None),
                Some((authority, port)) => {
                    let digits = port.bytes().all(|b| b.is_ascii_digit());
                    ssh(authority, Some(port.parse().ok().filter(|_| digits)?))
                }
            };
            (route, path)
        } else {
            let (authority, path) = url.split_once(':')?;
            (ssh(authority, None), path)
        };
        let full_name = path.strip_suffix(".git").unwrap_or(path);
        is_full_name(full_name).then_some(PushUrl {
            route: route?,
            full_name,
        })
    }
}

fn is_full_name(text: &str) -> bool {
    let component = |part: &str| is_word(part) && !matches!(part, "." | "..");
    text.split_once('/')
        .is_some_and(|(owner, name)| component(owner) && component(name))
}

fn is_host(text: &str) -> bool {
    let edge = |b: Option<&u8>| b.is_some_and(u8::is_ascii_alphanumeric);
    let bytes = text.as_bytes();
    is_word(text) && !text.contains('_') && edge(bytes.first()) && edge(bytes.last())
}

/// Whether `text` is of the characters that GitHub's names hold.
fn is_word(text: &str) -> bool {
    let known = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    !text.is_empty() && text.bytes().all(known)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::fixture::Fixture;

    const URL: &str = "https://github.com/me/foo-local.git";

    /// A sidecar whose `gh` and `ssh` are shell scripts of the test's.
    struct Sidecar(Fixture);

    impl Sidecar {
        /// One with a remote for each of `urls`, named `r1` and so on, and a
        /// `gh` that knows no repository.
        fn new(urls: &[&str]) -> Sidecar {
            let mut sidecar = Sidecar(Fixture::repo());
            // None of the machine's own.
            let env = &mut sidecar.0.env;
            env.retain(|(key, _)| !github::TOKEN_VARIABLES.iter().any(|name| key == name));
            for (index, url) in urls.iter().enumerate() {
                let name = format!("r{}", index + 1);
                sidecar.0.setup(&["remote", "add", &name, url]);
            }
            sidecar.gh("");
            sidecar.ssh("printf 'hostname github.com\\nport 22\\n'");
            sidecar
        }

        /// Has `gh` answer with `cases`, those of a shell `case` on its
        /// arguments. It logs them, and which variables it has.
        fn gh(&mut self, cases: &str) {
            let log = self.0.dir.at("gh.log");
            let script = format!(
                "echo \"$*|${{GH_HOST+host}}${{GH_TOKEN+a}}${{GITHUB_TOKEN+b}}\
                 ${{GH_ENTERPRISE_TOKEN+c}}${{GITHUB_ENTERPRISE_TOKEN+d}}|\
                 $GH_PROMPT_DISABLED${{GH_DEBUG+debug}}${{DEBUG+debug}}\" >> '{log}'\n\
                 repo() {{ printf '{{\"full_name\": \"%s\", \"visibility\": \"%s\"}}' \"$@\"; }}\n\
                 case \"$*\" in\n{cases}\n\
                 *) echo 'gh: Not Found (HTTP 404)' >&2; exit 1;;\nesac"
            );
            self.0.stub("gh", &script);
        }

        /// Has `ssh` run the shell script `body` once it has logged its
        /// arguments.
        fn ssh(&mut self, body: &str) {
            let log = self.0.dir.at("ssh.log");
            self.0
                .stub("ssh", &format!("echo \"$*\" >> '{log}'\n{body}"));
        }

        /// The lines that the program `name` logged.
        fn calls(&self, name: &str) -> Vec<String> {
            let log = fs::read_to_string(self.0.dir.at(&format!("{name}.log")));
            log.unwrap_or_default().lines().map(str::to_owned).collect()
        }

        /// The arguments of each call of `gh`.
        fn asked(&self) -> Vec<String> {
            let args = |line: &String| line.split('|').next().unwrap().to_owned();
            self.calls("gh").iter().map(args).collect()
        }

        fn check(&self) -> Vec<Finding> {
            check(&self.0.git(), self.0.path()).unwrap()
        }

        /// The state of each finding.
        fn states(&self) -> Vec<State> {
            self.check().iter().map(|finding| finding.state).collect()
        }

        /// The message of the one finding, which is unchecked.
        fn unchecked(&self) -> String {
            let findings = self.check();
            let [finding] = findings.as_slice() else {
                panic!("not one finding: {findings:?}");
            };
            assert_eq!(finding.state, State::Unchecked, "{finding:?}");
            finding.message.clone()
        }
    }

    // --- the forms of a URL ---------------------------------------------------

    #[test]
    fn only_github_repository_urls_are_read() {
        for (url, host) in [
            ("https://github.com/Me/foo-local.git", "github.com"),
            ("https://GitHub.com/Me/foo-local", "GitHub.com"),
        ] {
            let read = PushUrl {
                route: Route::Https(host.to_owned()),
                full_name: "Me/foo-local",
            };
            assert_eq!(PushUrl::parse(url), Some(read), "{url}");
        }
        for (url, user, host, port) in [
            ("git@work:me/foo.git", Some("git"), "work", None),
            ("my_work:me/foo", None, "my_work", None),
            (
                "ssh://git@work:2222/me/foo.git",
                Some("git"),
                "work",
                Some(2222),
            ),
            ("ssh://my_work/me/foo", None, "my_work", None),
        ] {
            let destination = (user.map(str::to_owned), host.to_owned(), port);
            let read = PushUrl {
                route: Route::Ssh(destination),
                full_name: "me/foo",
            };
            assert_eq!(PushUrl::parse(url), Some(read), "{url}");
        }
        for url in [
            "",
            "https://github.com:443/me/foo",
            "https://user:secret@github.com/me/foo",
            "https://github.com/me/foo/extra",
            "https://github.com//me/foo",
            "https://github.com/me/foo/",
            "https://github.com/me/%66oo",
            "https://github.com/me/..",
            "https://github.com/me/.git",
            "https://github.com/me/foo?x",
            "https://-github.com/me/foo",
            "https://my_host/me/foo",
            "http://github.com/me/foo",
            "git://github.com/me/foo",
            "file:///srv/foo",
            "/srv/foo.git",
            "../foo",
            "ext::sh -c foo",
            "ssh://u:secret@github.com/me/foo",
            "ssh://github.com:+22/me/foo",
            "ssh://github.com:/me/foo",
            "u:secret@github.com:me/foo",
            "-oProxyCommand=x:me/foo",
        ] {
            assert_eq!(PushUrl::parse(url), None, "{url}");
        }
    }

    #[test]
    fn ssh_must_reach_port_22_or_githubs_route_over_443() {
        for (ssh, host) in [
            ("hostname GitHub.com\\nport 22\\n", Some("github.com")),
            ("hostname ghe.example\\nport 22\\n", Some("ghe.example")),
            ("hostname ssh.github.com\\nport 443\\n", Some("github.com")),
            ("hostname github.com\\nport 2222\\n", None),
            ("hostname other.example\\nport 443\\n", None),
            ("", None),
        ] {
            let mut sidecar = Sidecar::new(&[]);
            sidecar.ssh(&format!("printf '{ssh}'"));
            let destination = (None, "work".to_owned(), None);
            let found = ssh_host(&sidecar.0.git(), &destination).ok();
            assert_eq!(found.as_deref(), host, "{ssh}");
        }
    }

    #[test]
    fn ssh_is_asked_once_with_the_user_and_the_port() {
        let mut sidecar = Sidecar::new(&[
            "ssh://git@work:2222/me/foo.git",
            "ssh://git@work:2222/me/bar.git",
            "work:me/foo",
        ]);
        sidecar.ssh("printf 'hostname github.com\\nport 22\\n'");
        sidecar.gh("*repos/me/foo) repo me/foo private;;\n*repos/me/bar) repo me/bar public;;");
        let states = [State::Private, State::NotPrivate, State::Private];
        assert_eq!(sidecar.states(), states);
        let calls = ["-G -l git -p 2222 -- work", "-G -- work"];
        assert_eq!(sidecar.calls("ssh"), calls);
        assert_eq!(sidecar.asked().len(), 2);
    }

    // --- what GitHub answers --------------------------------------------------

    #[test]
    fn without_a_remote_nothing_is_asked() {
        let sidecar = Sidecar::new(&[]);
        assert_eq!(sidecar.check(), []);
        assert!(sidecar.calls("gh").is_empty());
    }

    #[test]
    fn public_and_internal_are_not_private() {
        let mut sidecar = Sidecar::new(&[
            URL,
            "git@github.com:me/open.git",
            "https://github.com/co/inner",
        ]);
        sidecar.gh(
            "'api --hostname github.com repos/me/foo-local') repo me/foo-local private;;\n\
             'api --hostname github.com repos/me/open') repo me/open public;;\n\
             'api --hostname github.com repos/co/inner') repo CO/Inner internal;;",
        );
        let findings = sidecar.check();
        let store = sidecar.0.path();
        let want = [
            (
                State::Private,
                format!("{store}: remote r1 pushes to {URL}: github.com/me/foo-local is private"),
            ),
            (
                State::NotPrivate,
                format!(
                    "{store}: remote r2 pushes to git@github.com:me/open.git: github.com/me/open \
                     is public, not private"
                ),
            ),
            (
                State::NotPrivate,
                format!(
                    "{store}: remote r3 pushes to https://github.com/co/inner: \
                     github.com/co/inner is internal, not private"
                ),
            ),
        ];
        assert_eq!(
            findings,
            want.map(|(state, message)| Finding { state, message })
        );
    }

    #[test]
    fn every_push_url_counts_and_each_repository_is_asked_once() {
        let mut sidecar = Sidecar::new(&[URL]);
        for url in [
            "https://github.com/me/foo-local",
            "https://github.com/ME/Foo-Local",
            "https://github.com/me/open",
        ] {
            let args = ["remote", "set-url", "--add", "--push", "r1", url];
            sidecar.0.setup(&args);
        }
        sidecar.gh("*/me/foo-local) repo me/foo-local private;;\n*/me/open) repo me/open public;;");
        let states = [State::Private, State::Private, State::NotPrivate];
        assert_eq!(sidecar.states(), states);
        let asked =
            ["foo-local", "open"].map(|name| format!("api --hostname github.com repos/me/{name}"));
        assert_eq!(sidecar.asked(), asked);
    }

    #[test]
    fn rewrites_of_push_urls_apply() {
        for key in ["insteadOf", "pushInsteadOf"] {
            let mut sidecar = Sidecar::new(&[URL]);
            let key = format!("url.https://github.com/me/open.{key}");
            sidecar
                .0
                .setup(&["config", &key, "https://github.com/me/foo-local"]);
            sidecar.gh("*/me/open) repo me/open public;;");
            assert_eq!(sidecar.states(), [State::NotPrivate], "{key}");
        }
    }

    #[test]
    fn a_remote_name_may_start_with_a_dash() {
        let mut sidecar = Sidecar::new(&[]);
        let url = "https://github.com/me/open";
        sidecar.0.setup(&["remote", "add", "--", "-demo", url]);
        sidecar.gh("*/me/open) repo me/open public;;");
        assert_eq!(sidecar.states(), [State::NotPrivate]);
    }

    // --- what is unknown ------------------------------------------------------

    #[test]
    fn a_url_that_is_not_read_is_not_shown() {
        let sidecar = Sidecar::new(&["https://u:secret@gitlab.example/me/foo", "/srv/secret.git"]);
        let findings = sidecar.check();
        assert_eq!(findings.len(), 2);
        for (finding, name) in findings.iter().zip(["r1", "r2"]) {
            assert_eq!(finding.state, State::Unchecked);
            let says = format!("remote {name}: its push URL 1 is no GitHub repository URL");
            assert!(finding.message.contains(&says), "{finding:?}");
            assert!(!finding.message.contains("secret"), "{finding:?}");
        }
        assert!(sidecar.calls("gh").is_empty());
    }

    #[test]
    fn an_answer_that_tells_nothing_is_unchecked() {
        let deep = "[".repeat(100_000);
        for (answer, why) in [
            (
                "repo me/new-name private",
                "another repository me/new-name, as after a rename",
            ),
            (
                "repo https://u:secret@x.example/ private",
                "another repository, as after a rename",
            ),
            (
                "repo me/foo-local secret",
                "no visibility that the check knows",
            ),
            ("echo '[]'", "another repository, as after a rename"),
            ("echo '{'", "could not be read"),
            (&format!("echo '{deep}'"), "could not be read"),
        ] {
            let mut sidecar = Sidecar::new(&[URL]);
            sidecar.gh(&format!("*) {answer}; exit 0;;"));
            let message = sidecar.unchecked();
            assert!(message.contains(why), "no {why:?} in {message}");
            assert!(!message.contains("secret"), "{message}");
        }
    }

    #[test]
    fn a_scope_to_request_is_shown() {
        let mut sidecar = Sidecar::new(&[URL]);
        let hint = "gh: This API operation needs the \"repo\" scope. To request it, run:  \
                    gh auth refresh -h github.com -s repo";
        sidecar.gh(&format!(
            "*) echo 'gh: Not Found (HTTP 404)' >&2; echo '{hint}' >&2; exit 1;;"
        ));
        let message = sidecar.unchecked();
        let says = format!(
            "whether it is private is unknown; gh failed: gh: Not Found (HTTP 404); {hint}"
        );
        assert!(message.ends_with(&says), "{message}");
    }

    #[test]
    fn a_remote_without_a_url_is_unchecked() {
        let sidecar = Sidecar::new(&[]);
        let fetch = "+refs/heads/*:refs/remotes/ghost/*";
        sidecar.0.setup(&["config", "remote.ghost.fetch", fetch]);
        let message = sidecar.unchecked();
        assert!(message.contains("remote ghost"), "{message}");
    }

    #[test]
    fn without_gh_everything_is_unchecked() {
        let mut sidecar = Sidecar::new(&[URL]);
        let git = crate::base::which::which("git", None).unwrap();
        let alone = sidecar.0.dir.at("alone");
        fs::create_dir(&alone).unwrap();
        std::os::unix::fs::symlink(fs::canonicalize(git).unwrap(), format!("{alone}/git")).unwrap();
        sidecar.0.set_env("PATH", alone);
        let message = sidecar.unchecked();
        assert!(message.ends_with("; gh is not installed"), "{message}");
    }

    #[test]
    fn past_the_deadline_nothing_is_asked_and_everything_is_unchecked() {
        let sidecar = Sidecar::new(&["work:me/foo", URL]);
        let deadline = Deadline::passed();
        let git = sidecar.0.git().by(&deadline);
        let findings = check_by(&git, sidecar.0.path());
        assert!(findings.iter().all(|found| found.state == State::Unchecked));
        assert_eq!(findings.len(), 1, "{findings:?}");
        // Once the push URLs are known, too.
        let mut checker = Checker {
            git: &git,
            destinations: HashMap::new(),
            answers: HashMap::new(),
        };
        for url in ["work:me/foo", URL] {
            let (state, what) = checker.check(&PushUrl::parse(url).unwrap());
            assert_eq!(state, State::Unchecked, "{url}");
            assert!(what.ends_with(LATE), "{url}: {what}");
        }
        assert!(sidecar.calls("ssh").is_empty());
        assert!(sidecar.calls("gh").is_empty());
    }

    // --- tokens ---------------------------------------------------------------

    #[test]
    fn another_host_needs_a_stored_token_and_gets_no_other() {
        let mut sidecar = Sidecar::new(&[
            "https://ghe.example/me/foo-local",
            "https://elsewhere.example/me/foo-local",
        ]);
        for name in github::TOKEN_VARIABLES {
            sidecar.0.set_env(name, "ghe.example");
        }
        sidecar.gh(
            "'auth token --no-refresh --hostname ghe.example') echo stored;;\n\
             'api --hostname ghe.example repos/me/foo-local') repo me/foo-local private;;",
        );
        let findings = sidecar.check();
        assert_eq!(findings[0].state, State::Private, "{findings:?}");
        assert_eq!(findings[1].state, State::Unchecked, "{findings:?}");
        let why = "gh has no stored credentials for elsewhere.example";
        assert!(findings[1].message.ends_with(why), "{findings:?}");
        let calls = [
            "auth token --no-refresh --hostname ghe.example||1",
            "api --hostname ghe.example repos/me/foo-local||1",
            "auth token --no-refresh --hostname elsewhere.example||1",
        ];
        assert_eq!(sidecar.calls("gh"), calls);
    }

    #[test]
    fn github_keeps_the_tokens_and_gh_logs_nothing() {
        let mut sidecar = Sidecar::new(&["https://github.com/me/foo-local"]);
        sidecar.0.set_env("GH_TOKEN", "t");
        sidecar.0.set_env("GH_DEBUG", "api");
        sidecar.0.set_env("DEBUG", "1");
        sidecar.gh("*) repo me/foo-local private;;");
        assert_eq!(sidecar.states(), [State::Private]);
        let call = "api --hostname github.com repos/me/foo-local|a|1";
        assert_eq!(sidecar.calls("gh"), [call]);
    }

    #[test]
    fn a_gh_that_cannot_skip_refreshing_reads_no_credentials() {
        let mut sidecar = Sidecar::new(&["https://ghe.example/me/foo-local"]);
        sidecar.gh("*) echo 'unknown flag: --no-refresh' >&2; exit 1;;");
        let message = sidecar.unchecked();
        assert!(message.contains("no auth token --no-refresh"), "{message}");
        // No other try, which could refresh.
        assert_eq!(sidecar.calls("gh").len(), 1);
    }
}

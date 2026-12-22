//! The repository that a sidecar's manifest names as its public one, and
//! whether a checkout's remotes name it, from Python's `public`.
//!
//! See "Matching `public`" in docs/design.md. Remote URLs are read only in
//! their plain forms: `scheme://[user@]host[:port]/path` for HTTPS, SSH and
//! Git, and scp-like `[user@]host:path`. Unlike Python's `urlsplit`, this
//! cleans nothing up: whitespace, control characters, an empty port, a
//! second `@` and bracketed hosts make a URL that never matches.

use std::fmt;

use crate::base::text;
use crate::git::{self, Git, SSH_PORT};
use crate::rt::Expired;

/// Where an explicit `link` records the planned `public` of a checkout
/// that has no remote yet.
pub const PROVISIONAL_KEY: &str = "oss-sidecar.public";

/// The hosts whose paths name the same repository in any case.
const CASE_INSENSITIVE_PATH_HOSTS: [&str; 1] = ["github.com"];

/// What ssh resolves a host alias to: its hostname and port.
pub type Resolved = Result<Option<(String, u16)>, Expired>;

/// A repository, as a host and the path below it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoId {
    /// The host, as it was written.
    pub host: String,
    /// The owner and name, with more components for nested groups.
    pub path: Vec<String>,
    /// Whether a remote URL named it over SSH.
    pub ssh: bool,
}

impl RepoId {
    /// What the IDs of one repository share: the host in lower case, and
    /// the path, in lower case too on a host that ignores its case.
    pub fn key(&self) -> (String, Vec<String>) {
        let host = self.host.to_lowercase();
        let path = path_key(&host, &self.path);
        (host, path)
    }
}

/// The path as the key of a repository on `host`, which is in lower case.
fn path_key(host: &str, path: &[String]) -> Vec<String> {
    if CASE_INSENSITIVE_PATH_HOSTS.contains(&host) {
        path.iter().map(|p| p.to_lowercase()).collect()
    } else {
        path.to_vec()
    }
}

impl fmt::Display for RepoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.host)?;
        for part in &self.path {
            write!(f, "/{part}")?;
        }
        Ok(())
    }
}

/// Whether each part can be a host or path component.
pub fn valid_components<S: AsRef<str>>(parts: &[S]) -> bool {
    parts.iter().all(|p| valid_component(p.as_ref()))
}

/// Whether a part can be a host or path component: not empty, not `.` or
/// `..`, and without whitespace or a control character below U+0020.
fn valid_component(p: &str) -> bool {
    !p.is_empty() && p != "." && p != ".." && !p.chars().any(|c| text::is_space(c) || c < '\u{20}')
}

/// `host/owner/name`, with more path components allowed for nested groups.
/// A URL, or a leading or trailing `/`, leaves an empty component, and a host
/// has no port or user.
pub fn parse_public(value: &str) -> Option<RepoId> {
    let parts: Vec<&str> = value.split('/').collect();
    if parts.len() < 3 || !valid_components(&parts) || parts[0].contains([':', '@']) {
        return None;
    }
    Some(RepoId {
        host: parts[0].to_owned(),
        path: parts[1..].iter().map(|&p| p.to_owned()).collect(),
        ssh: false,
    })
}

/// The port that a scheme of a remote URL uses unless one is given, and
/// whether it is SSH; None for a scheme that never matches.
fn known_scheme(scheme: &str) -> Option<(u16, bool)> {
    [
        ("https", 443, false),
        ("ssh", SSH_PORT, true),
        ("git", 9418, false),
    ]
    .into_iter()
    .find(|(name, ..)| scheme.eq_ignore_ascii_case(name))
    .map(|(_, port, ssh)| (port, ssh))
}

/// The path of a remote URL as components, without leading slashes, then
/// one trailing slash, then one trailing `.git`.
fn path_components(path: &str) -> Option<Vec<String>> {
    let path = path.trim_start_matches('/');
    let path = path.strip_suffix('/').unwrap_or(path);
    let path = path.strip_suffix(".git").unwrap_or(path);
    path.split('/')
        .map(|part| valid_component(part).then(|| part.to_owned()))
        .collect()
}

/// A remote URL as host and path, or None for a URL that never matches.
///
/// HTTPS, `ssh://`, scp-like and `git://` URLs are read. The user, a
/// default port, one trailing slash and then one trailing `.git` are
/// dropped, and the host of a URL with a scheme is put in lower case. A
/// non-default port, `file://`, local paths and remote helpers never match.
pub fn parse_url(url: &str) -> Option<RepoId> {
    // A URL would end its path at `#` or `?`, while Git may pass them on
    // as part of it.
    let refused = |c| matches!(c, '#' | '?') || text::is_space(c) || char::is_control(c);
    if url.chars().any(refused) {
        return None;
    }
    let (host, path, ssh) = match url.split_once("://") {
        Some((scheme, rest)) => {
            let (default, ssh) = known_scheme(scheme)?;
            let (authority, path) = rest.split_once('/')?;
            let host_port = without_user(authority)?;
            let host = match host_port.split_once(':') {
                None => host_port,
                Some((host, port))
                    if port.bytes().all(|b| b.is_ascii_digit()) && port.parse() == Ok(default) =>
                {
                    host
                }
                Some(_) => return None,
            };
            (host.to_lowercase(), path, ssh)
        }
        None => {
            if url.contains("::") {
                return None; // a remote helper, such as `foo::bar`
            }
            let (prefix, path) = url.split_once(':')?;
            // With a slash before the colon, Git reads a local path.
            if prefix.contains('/') {
                return None;
            }
            (without_user(prefix)?.to_owned(), path, true)
        }
    };
    if host.is_empty() || host.contains(['[', ']']) {
        return None;
    }
    Some(RepoId {
        host,
        path: path_components(path)?,
        ssh,
    })
}

/// The host and port of an authority without its user, if it has no more
/// than one `@` and no empty user name.
fn without_user(authority: &str) -> Option<&str> {
    match authority.split_once('@') {
        None => Some(authority),
        Some((user, host)) if !user.is_empty() && !user.starts_with(':') && !host.contains('@') => {
            Some(host)
        }
        Some(_) => None,
    }
}

/// The host that `ssh -G` names for the host alias `host`, if it resolves
/// to the default port.
fn resolved_alias(
    host: &str,
    resolve_ssh: &mut impl FnMut(&str) -> Resolved,
) -> Result<Option<String>, Expired> {
    Ok(resolve_ssh(host)?
        .filter(|&(_, port)| port == SSH_PORT)
        .map(|(host, _)| host))
}

/// The public ID that a fetch URL names, preferring the host an SSH alias
/// resolves to.
pub fn portable_id(
    url: &str,
    mut resolve_ssh: impl FnMut(&str) -> Resolved,
) -> Result<Option<RepoId>, Expired> {
    let Some(mut remote) = parse_url(url) else {
        return Ok(None);
    };
    if remote.ssh
        && let Some(host) = resolved_alias(&remote.host, &mut resolve_ssh)?
    {
        remote.host = host;
    }
    Ok(parse_public(&remote.to_string()))
}

/// Whether the remote URL names `public`. An SSH host that matches nothing
/// is resolved with `resolve_ssh`, so that a host alias matches too.
pub fn matches(
    public: &RepoId,
    url: &str,
    mut resolve_ssh: impl FnMut(&str) -> Resolved,
) -> Result<bool, Expired> {
    let Some(remote) = parse_url(url) else {
        return Ok(false);
    };
    let key = public.key();
    if remote.key() == key {
        return Ok(true);
    }
    // An alias resolves the host only, so the path must already match
    // before `ssh -G` is worth running. With the host matching too, the
    // keys would have been equal.
    if !remote.ssh || path_key(&key.0, &remote.path) != key.1 {
        return Ok(false);
    }
    let real = resolved_alias(&remote.host, &mut resolve_ssh)?;
    Ok(real.is_some_and(|host| host.to_lowercase() == key.0))
}

/// The first of the remotes `names` whose fetch URL names `public`.
pub fn matching_remote<'n>(
    git: &Git,
    public: &RepoId,
    checkout: &str,
    names: &'n [String],
    mut resolve_ssh: impl FnMut(&str) -> Resolved,
) -> Result<Option<&'n str>, git::Error> {
    for name in names {
        if let Some(url) = git.remote_fetch_url(checkout, name)?
            && matches(public, &url, &mut resolve_ssh)?
        {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// Whether the `public` an explicit `link` recorded names `public`.
pub fn matches_provisional(public: &RepoId, recorded: &str) -> bool {
    parse_public(recorded).is_some_and(|planned| planned.key() == public.key())
}

/// Whether a checkout belongs to a sidecar's `public`, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub ok: bool,
    pub reason: String,
}

/// Whether the checkout's remotes, or its provisional binding when it has
/// no remote, match `public`. Git's failure to list the remotes or read
/// the binding is an error, never a checkout without remotes or a binding.
pub fn check_checkout(
    git: &Git,
    public: &RepoId,
    checkout: &str,
    resolve_ssh: impl FnMut(&str) -> Resolved,
) -> Result<Check, git::Error> {
    let check = |ok, reason| Ok(Check { ok, reason });
    let names = git.remotes(checkout)?;
    if names.is_empty() {
        return match git.config_get(checkout, PROVISIONAL_KEY)? {
            None => check(false, "the checkout has no remote".to_owned()),
            Some(recorded) if matches_provisional(public, &recorded) => check(
                true,
                format!("no remote yet; provisional binding to {recorded}"),
            ),
            Some(recorded) => check(
                false,
                format!("the provisional binding {recorded} does not match {public}"),
            ),
        };
    }
    match matching_remote(git, public, checkout, &names, resolve_ssh)? {
        Some(name) => check(true, format!("remote {name} matches {public}")),
        None => check(false, format!("no remote matches {public}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::fixture::{Fixture, UNREADABLE_CONFIG};

    fn foo() -> RepoId {
        parse_public("github.com/example/foo").unwrap()
    }

    /// No host is an alias.
    fn no_alias(_: &str) -> Resolved {
        Ok(None)
    }

    /// `gh` and `gh-upper` are aliases of github.com, `gh-alt` of its port
    /// 2222, and `gl` of gitlab.com.
    fn aliases(host: &str) -> Resolved {
        Ok(match host {
            "gh" => Some(("github.com".to_owned(), 22)),
            "gh-upper" => Some(("GitHub.com".to_owned(), 22)),
            "gl" => Some(("gitlab.com".to_owned(), 22)),
            "gh-alt" => Some(("github.com".to_owned(), 2222)),
            _ => None,
        })
    }

    #[test]
    fn forms_that_match() {
        let public = foo();
        for url in [
            "https://github.com/example/foo",
            "https://github.com/example/foo.git",
            "https://github.com/example/foo/",
            "https://github.com/example/foo.git/",
            "https://user@github.com/example/foo.git",
            "https://user:secret@github.com/example/foo.git",
            "https://github.com:443/example/foo",
            "https://github.com///example/foo",
            "HTTPS://github.com/example/foo",
            "ssh://git@github.com/example/foo.git",
            "ssh://git@github.com:22/example/foo.git",
            "git@github.com:example/foo.git",
            "github.com:example/foo",
            "github.com:/example/foo",
            "git://github.com/example/foo.git",
            "git://github.com:9418/example/foo",
            "https://GitHub.com/Example/Foo.git",
        ] {
            assert_eq!(matches(&public, url, no_alias), Ok(true), "{url}");
        }
    }

    #[test]
    fn forms_that_never_match() {
        let public = foo();
        for url in [
            "https://github.com:8443/example/foo",
            "ssh://git@github.com:2222/example/foo.git",
            "file:///srv/example/foo",
            "/srv/github.com/example/foo",
            "./github.com:example/foo",
            "../foo",
            "persistent-https::https://github.com/example/foo",
            "https://github.com/example/foo-bar",
            "https://github.com/example/foo/sub",
            "https://gitlab.com/example/foo",
            "http://github.com/example/foo",
            "ssh://git@github.com/example/foo#archived.git",
            "https://github.com/example/foo?x=1",
        ] {
            assert_eq!(matches(&public, url, no_alias), Ok(false), "{url}");
        }
    }

    #[test]
    fn a_url_that_is_not_plain_never_matches() {
        for url in [
            "https://github.com:/example/foo",
            "https://github.com:+443/example/foo",
            "https://github.com:443:443/example/foo",
            "https://a@b@github.com/example/foo",
            "https://@github.com/example/foo",
            "https://:token@github.com/example/foo",
            "https://user\u{7f}@github.com/example/foo",
            "https://user\u{85}@github.com/example/foo",
            "https:///example/foo",
            "https://github.com",
            "https://[github.com]/example/foo",
            "ssh://[::1]/example/foo",
            "[github.com]:example/foo",
            "a@b@github.com:example/foo",
            "@github.com:example/foo",
            ":example/foo",
            "github.com:",
            " https://github.com/example/foo",
            "https://github.com/example/foo\n",
            "https://git\u{1}hub.com/example/foo",
            "git\u{3000}hub.com:example/foo",
            "https://h.example/o/n?x=1",
            "https://h.example/o/n#x",
            "helper::github.com:example/foo",
            "./github.com:example/foo",
            "https://github.com/example//foo",
            "https://github.com/example/../foo",
        ] {
            assert_eq!(parse_url(url), None, "{url:?}");
        }
    }

    #[test]
    fn only_a_url_with_a_scheme_has_its_host_put_in_lower_case() {
        let https = parse_url("https://GitHub.com/o/n").unwrap();
        assert_eq!((https.host.as_str(), https.ssh), ("github.com", false));
        let scp = parse_url("git@GitHub.com:o/n").unwrap();
        assert_eq!((scp.host.as_str(), scp.ssh), ("GitHub.com", true));
        assert!(parse_url("SSH://h.example/o/n").unwrap().ssh);
        let double = parse_url("https://h.example/o/n.git.git").unwrap();
        assert_eq!(double.path, ["o", "n.git"]);
    }

    #[test]
    fn path_case_matters_off_github() {
        let public = parse_public("git.example.org/Group/Repo").unwrap();
        let matched = |url| matches(&public, url, no_alias).unwrap();
        assert!(matched("https://GIT.example.org/Group/Repo.git"));
        assert!(!matched("https://git.example.org/group/repo.git"));
    }

    #[test]
    fn ssh_alias() {
        let public = foo();
        let matched = |url| matches(&public, url, aliases).unwrap();
        assert!(matched("gh:example/foo.git"));
        assert!(matched("ssh://gh/example/foo"));
        assert!(matched("gh:Example/Foo.git"));
        assert!(matched("gh-upper:example/foo"));
        assert!(!matched("https://gh/example/foo"));
        assert!(!matched("other:example/foo.git"));
        assert!(!matched("gh-alt:example/foo.git"));
        assert!(!matched("gl:example/foo.git"));
    }

    #[test]
    fn ssh_alias_is_resolved_only_when_the_path_matches() {
        let public = foo();
        let resolve = |host: &str| panic!("{host} resolved");
        assert_eq!(matches(&public, "gh:example/other.git", resolve), Ok(false));
        assert_eq!(
            matches(&public, "GitHub.com:example/foo", resolve),
            Ok(true)
        );
        assert_eq!(
            matches(&public, "GitHub.com:example/bar", resolve),
            Ok(false)
        );
    }

    #[test]
    fn a_deadline_that_passes_while_resolving_is_an_error() {
        let expired = |_: &str| Err(Expired);
        assert_eq!(matches(&foo(), "gh:example/foo", expired), Err(Expired));
        assert_eq!(portable_id("gh:example/foo", expired), Err(Expired));
    }

    #[test]
    fn a_portable_id_prefers_the_host_an_alias_resolves_to() {
        let id = |url| portable_id(url, aliases).unwrap().map(|id| id.to_string());
        assert_eq!(
            id("gh:example/foo.git").as_deref(),
            Some("github.com/example/foo")
        );
        assert_eq!(
            id("gh-alt:example/foo").as_deref(),
            Some("gh-alt/example/foo")
        );
        assert_eq!(
            id("https://gh/example/foo").as_deref(),
            Some("gh/example/foo")
        );
        assert_eq!(
            id("https://h.example/o/n/").as_deref(),
            Some("h.example/o/n")
        );
        assert_eq!(id("file:///srv/o/n"), None);
    }

    #[test]
    fn a_provisional_binding_is_compared_as_a_public_repository() {
        assert!(matches_provisional(&foo(), "GitHub.com/Example/Foo"));
        assert!(!matches_provisional(&foo(), "github.com/example/bar"));
        assert!(!matches_provisional(
            &foo(),
            "https://github.com/example/foo"
        ));
    }

    /// What `check_checkout` says of the fixture's repository and `foo`.
    fn checked(fx: &Fixture) -> (bool, String) {
        let check = check_checkout(&fx.git(), &foo(), fx.path(), aliases).unwrap();
        (check.ok, check.reason)
    }

    #[test]
    fn a_checkout_without_a_remote_may_have_a_provisional_binding() {
        let fx = Fixture::repo();
        let no_remote = (false, "the checkout has no remote".to_owned());
        assert_eq!(checked(&fx), no_remote);
        fx.setup(&["config", PROVISIONAL_KEY, "github.com/Example/Foo"]);
        let reason = "no remote yet; provisional binding to github.com/Example/Foo";
        assert_eq!(checked(&fx), (true, reason.to_owned()));
        fx.setup(&["config", PROVISIONAL_KEY, "github.com/example/bar"]);
        let reason =
            "the provisional binding github.com/example/bar does not match github.com/example/foo";
        assert_eq!(checked(&fx), (false, reason.to_owned()));
    }

    #[test]
    fn any_remote_of_a_checkout_may_match() {
        let fx = Fixture::repo();
        fx.setup(&["config", PROVISIONAL_KEY, "github.com/example/foo"]);
        fx.setup(&["remote", "add", "origin", "https://github.com/me/foo"]);
        let unmatched = (false, "no remote matches github.com/example/foo".to_owned());
        assert_eq!(checked(&fx), unmatched);
        fx.setup(&["remote", "add", "upstream", "gh:example/foo"]);
        fx.setup(&["remote", "add", "web", "https://github.com/example/foo"]);
        let reason = "remote upstream matches github.com/example/foo";
        assert_eq!(checked(&fx), (true, reason.to_owned()));
    }

    #[test]
    fn a_checkout_whose_remotes_git_cannot_list_is_an_error() {
        let fx = Fixture::new();
        let check = check_checkout(&fx.git(), &foo(), fx.path(), aliases);
        assert!(matches!(check, Err(git::Error::Failed(_))), "{check:?}");
    }

    #[test]
    fn a_checkout_whose_binding_git_cannot_read_is_an_error() {
        let fx = Fixture::with_program("git", Some(UNREADABLE_CONFIG));
        let check = check_checkout(&fx.git(), &foo(), fx.path(), aliases);
        assert!(matches!(check, Err(git::Error::Failed(_))), "{check:?}");
    }

    #[test]
    fn a_public_repository_is_a_host_and_a_path() {
        let id = parse_public("github.com/example/foo").unwrap();
        assert_eq!(
            id,
            RepoId {
                host: "github.com".into(),
                path: vec!["example".into(), "foo".into()],
                ssh: false,
            }
        );
        assert_eq!(id.to_string(), "github.com/example/foo");
        assert_eq!(
            parse_public("gitlab.com/a/b/c").unwrap().path,
            ["a", "b", "c"]
        );
    }

    #[test]
    fn a_malformed_public_repository_is_none() {
        for value in [
            "",
            "github.com/foo",
            "https://github.com/example/foo",
            "/github.com/example/foo",
            "github.com/example/foo/",
            "github.com//foo",
            "github.com/../foo",
            "github.com/./foo",
            "github.com/ex ample/foo",
            "github.com/ex\u{3000}ample/foo",
            "github.com/ex\u{1}ample/foo",
            "host:22/example/foo",
            "user@github.com/example/foo",
        ] {
            assert_eq!(parse_public(value), None, "{value:?}");
        }
    }
}

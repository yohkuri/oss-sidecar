//! Finding the checkout from the sidecar: Python's `locate`, without the
//! question `link` asks when the search does not settle it.
//!
//! See "Finding the checkout" under CLI in docs/design.md. The sidecar keeps
//! no list of its clones: the search looks beside the sidecar and, when ghq
//! is installed, under every ghq root.

use std::io;
use std::path::Path;
use std::time::Duration;

use crate::base::posix_path::{dirname, join};
use crate::fsx::same_path;
use crate::git::{self, Git, SSH_TIMEOUT};
use crate::public::{RepoId, matching_remote, parse_public};
use crate::rt::Deadline;
use crate::rt::proc::{self, Options};

/// The time each call to ghq may take.
const GHQ_TIMEOUT: Duration = Duration::from_secs(10);

/// The roots of the checkouts of `public`, each once, that are beside the
/// sidecar `store` or under a ghq root. What kept the search from being
/// full goes to `notes`, also when it ends in an error.
pub fn matching(
    git: &Git,
    store: &str,
    public: &RepoId,
    notes: &mut Vec<String>,
) -> Result<Vec<String>, git::Error> {
    let mut seen: Vec<String> = Vec::new();
    let mut found = Vec::new();
    // Paths that cannot be compared are not known to be the same.
    let same = |a: &str, b: &str| same_path(a, b).unwrap_or(false);
    for path in candidates(store, public, notes) {
        if !Path::new(&path).is_dir() || seen.iter().any(|root| same(root, &path)) {
            continue;
        }
        let Some(top) = git.toplevel(&path)? else {
            continue;
        };
        if !same(&top, &path) {
            continue;
        }
        seen.push(top.clone());
        let names = git.remotes(&top)?;
        if names.is_empty() {
            notes.push(format!(
                "{top}: no remote, so it was left out of the search"
            ));
            continue;
        }
        let resolve_ssh = |host: &str| git.ssh_hostname(host, SSH_TIMEOUT);
        if matching_remote(git, public, &top, &names, resolve_ssh)?.is_some() {
            found.push(top);
        }
    }
    Ok(found)
}

/// The directories that may be the checkout by their place alone.
fn candidates(store: &str, public: &RepoId, notes: &mut Vec<String>) -> Vec<String> {
    let name = public.path.last().expect("a repository has a name");
    let mut found = vec![join(dirname(store), name)];
    match under_ghq(public) {
        Ok(listed) => found.extend(listed),
        Err(why) => notes.push(format!("{why}; looked only beside the sidecar")),
    }
    found
}

/// The repositories ghq lists at `public`'s place below one of its roots,
/// or why it listed none.
fn under_ghq(public: &RepoId) -> Result<Vec<String>, &'static str> {
    let roots = ghq(&["root", "--all"])?;
    let mut listed = ghq(&["list", "-p"])?;
    let want = public.key();
    listed.retain(|path| {
        roots.iter().any(|root| {
            let below = Path::new(path).strip_prefix(root).ok();
            let id = below.and_then(|below| parse_public(below.to_str()?));
            id.is_some_and(|id| id.key() == want)
        })
    });
    Ok(listed)
}

/// The lines ghq prints. Only commands search, and they have no deadline.
fn ghq(args: &[&str]) -> Result<Vec<String>, &'static str> {
    let options = Options {
        timeout: Some(GHQ_TIMEOUT),
        ..Options::default()
    };
    match proc::run(&Deadline::unarmed(), &[&["ghq"], args].concat(), options) {
        Ok(output) if output.code == 0 => {
            let stdout = str::from_utf8(&output.stdout).map_err(|_| "ghq failed")?;
            Ok(stdout.lines().map(str::to_owned).collect())
        }
        Err(proc::Error::NotStarted(e)) if e.kind() == io::ErrorKind::NotFound => {
            Err("ghq is not installed")
        }
        Ok(_) | Err(_) => Err("ghq failed"),
    }
}

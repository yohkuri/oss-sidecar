//! What the public repository holds already.

use std::slice;

use super::Result;
use crate::base::posix_path::below;
use crate::git::{Call, Git, SSH_TIMEOUT};
use crate::public::{RepoId, matching_remote};

/// The remote-tracking refs of the remotes that name the public repository,
/// which show what it holds.
///
/// They are the refs below `refs/remotes/<remote>/`, where only fetches and
/// pushes write. A fetch refspec that stores refs elsewhere is not read:
/// what is there counts as unpublished, so the guard only checks more.
pub struct Published {
    /// The repository's remotes.
    names: Vec<String>,
    /// The options that name the refs to `git rev-list`.
    pub refs: Vec<String>,
}

impl Published {
    /// Without `public`, no remote counts.
    pub fn new(git: &Git, top: &str, public: Option<&RepoId>) -> Result<Published> {
        let names = git.remotes(top)?;
        let mut refs = Vec::new();
        if let Some(public) = public {
            for name in &names {
                let resolve_ssh = |host: &str| git.ssh_hostname(host, SSH_TIMEOUT);
                let one = slice::from_ref(name);
                if matching_remote(git, public, top, one, resolve_ssh)?.is_some() {
                    refs.extend(refs_of(name, &names));
                }
            }
        }
        Ok(Published { names, refs })
    }

    /// The options that name the refs of the remote `name`, which show what
    /// a push to `url` finds there, if `url` is also what `name` fetches
    /// from; none otherwise.
    pub fn refs_at(&self, git: &Git, top: &str, name: &str, url: &str) -> Result<Vec<String>> {
        if git.remote_fetch_url(top, name)?.as_deref() == Some(url) {
            return Ok(refs_of(name, &self.names));
        }
        Ok(Vec::new())
    }

    /// Whether the public repository holds the commit `rev`, or the commit
    /// a tag `rev` names.
    pub fn holds(&self, git: &Git, top: &str, rev: &str) -> Result<bool> {
        let mut args = vec!["rev-list", "-n1", rev, "--not"];
        args.extend(self.refs.iter().map(String::as_str));
        Ok(git.run(&args, top, Call::CHECKED)?.stdout.is_empty())
    }
}

/// The options that name the refs of the remote `name`, one of `names`.
/// Another remote's refs are among them too when its name goes on from this
/// one's, so those are left out.
fn refs_of(name: &str, names: &[String]) -> Vec<String> {
    let inside = names.iter().filter(|other| below(other, name).is_some());
    let mut refs: Vec<String> = inside.map(|other| format!("--exclude={other}/*")).collect();
    refs.push(format!("--remotes={name}"));
    refs
}

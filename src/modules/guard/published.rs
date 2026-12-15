//! What the public repository holds already.

use super::Result;
use crate::git::{Call, Error, Git, SSH_TIMEOUT};
use crate::public::{self, RepoId};

/// The remote-tracking refs of the remotes that name the public repository,
/// which show what it holds.
///
/// They are the refs below `refs/remotes/<remote>/`, where only fetches and
/// pushes write. A fetch refspec that stores refs elsewhere is not read:
/// what is there counts as unpublished, so the guard only checks more.
pub struct Published {
    /// The options that name the refs to `git rev-list`.
    refs: Vec<String>,
}

impl Published {
    pub fn new(git: &Git, top: &str, public: &RepoId) -> Result<Published> {
        let names = git.remotes(top)?;
        let mut refs = Vec::new();
        for name in &names {
            let Some(url) = git.remote_fetch_url(top, name)? else {
                continue;
            };
            let resolve_ssh = |host: &str| git.ssh_hostname(host, SSH_TIMEOUT);
            if public::matches(public, &url, resolve_ssh).map_err(Error::from)? {
                // Another remote's refs are there too when its name goes on
                // from this one's.
                let inside = names.iter().filter(|other| {
                    let rest = other.strip_prefix(name.as_str());
                    rest.is_some_and(|rest| rest.starts_with('/'))
                });
                refs.extend(inside.map(|other| format!("--exclude={other}/*")));
                refs.push(format!("--remotes={name}"));
            }
        }
        Ok(Published { refs })
    }

    /// Whether the public repository holds the commit `rev`, or the commit
    /// a tag `rev` names.
    pub fn holds(&self, git: &Git, top: &str, rev: &str) -> Result<bool> {
        if self.refs.is_empty() {
            return Ok(false);
        }
        let refs = self.refs.iter().map(String::as_str);
        let args: Vec<&str> = ["rev-list", "-n1", rev, "--not"]
            .into_iter()
            .chain(refs)
            .collect();
        Ok(git.run(&args, top, Call::CHECKED)?.stdout.is_empty())
    }
}

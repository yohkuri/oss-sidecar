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
    /// The options that name the refs to `git rev-list`.
    refs: Vec<String>,
}

impl Published {
    pub fn new(git: &Git, top: &str, public: &RepoId) -> Result<Published> {
        let names = git.remotes(top)?;
        let mut refs = Vec::new();
        for name in &names {
            let resolve_ssh = |host: &str| git.ssh_hostname(host, SSH_TIMEOUT);
            let one = slice::from_ref(name);
            if matching_remote(git, public, top, one, resolve_ssh)?.is_some() {
                // Another remote's refs are there too when its name goes on
                // from this one's.
                let inside = names.iter().filter(|other| below(other, name).is_some());
                refs.extend(inside.map(|other| format!("--exclude={other}/*")));
                refs.push(format!("--remotes={name}"));
            }
        }
        Ok(Published { refs })
    }

    /// Whether the public repository holds the commit `rev`, or the commit
    /// a tag `rev` names.
    pub fn holds(&self, git: &Git, top: &str, rev: &str) -> Result<bool> {
        let mut args = vec!["rev-list", "-n1", rev, "--not"];
        args.extend(self.refs.iter().map(String::as_str));
        Ok(git.run(&args, top, Call::CHECKED)?.stdout.is_empty())
    }
}

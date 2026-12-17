//! What the public repository holds already.

use super::Result;
use super::diff::Matches;
use crate::base::posix_path::below;
use crate::git::{self, Call, Git, SSH_TIMEOUT};
use crate::public::{RepoId, matches};

/// The remote-tracking refs of the remotes that name the public repository,
/// which show what it holds.
///
/// They are the refs below `refs/remotes/<remote>/`, where only fetches and
/// pushes write. A fetch refspec that stores refs elsewhere is not read:
/// what is there counts as unpublished, so the guard only checks more.
pub struct Published<'a> {
    git: &'a Git<'a>,
    top: &'a str,
    /// The repository's remotes and the URL each fetches from.
    remotes: Vec<(String, Option<String>)>,
    /// The options that name the refs to `git rev-list`.
    pub refs: Vec<String>,
}

impl<'a> Published<'a> {
    /// Without `public`, no remote counts.
    pub fn new(git: &'a Git, top: &'a str, public: Option<&RepoId>) -> Result<Published<'a>> {
        let mut published = Published {
            git,
            top,
            remotes: Vec::new(),
            refs: Vec::new(),
        };
        for name in git.remotes(top)? {
            let url = git.remote_fetch_url(top, &name)?;
            published.remotes.push((name, url));
        }
        for (name, url) in &published.remotes {
            let resolve_ssh = |host: &str| git.ssh_hostname(host, SSH_TIMEOUT);
            if let (Some(public), Some(url)) = (public, url)
                && matches(public, url, resolve_ssh).map_err(git::Error::from)?
            {
                published.refs.extend(published.refs_of(name));
            }
        }
        Ok(published)
    }

    /// The options that name the refs of the remote `name`, which show what
    /// a push to `url` finds there, if `url` is also what `name` fetches
    /// from; none otherwise.
    pub fn refs_at(&self, name: &str, url: &str) -> Vec<String> {
        let fetches = |(remote, from): &(String, Option<String>)| {
            remote == name && from.as_deref() == Some(url)
        };
        if self.remotes.iter().any(fetches) {
            self.refs_of(name)
        } else {
            Vec::new()
        }
    }

    /// The options that name the refs of the remote `name`. Another remote's
    /// refs are among them too when its name goes on from this one's, so
    /// those are left out.
    fn refs_of(&self, name: &str) -> Vec<String> {
        let others = self.remotes.iter().map(|(other, _)| other);
        let inside = others.filter(|other| below(other, name).is_some());
        let mut refs: Vec<String> = inside.map(|other| format!("--exclude={other}/*")).collect();
        refs.push(format!("--remotes={name}"));
        refs
    }

    /// Whether the public repository holds the commit `rev`, or the commit
    /// a tag `rev` names.
    fn holds(&self, rev: &str) -> Result<bool> {
        let mut args = vec!["rev-list", "-n1", rev, "--not"];
        args.extend(self.refs.iter().map(String::as_str));
        let walked = self.git.run(&args, self.top, Call::CHECKED)?;
        Ok(walked.stdout.is_empty())
    }

    /// Leaves of a merge's `matches` only what is new against those of the
    /// merged commits `heads` that are published too. `compare` gives the
    /// comparison with one of them.
    pub fn keep_new(
        &self,
        matches: &mut Matches,
        heads: &[impl AsRef<str>],
        compare: impl Fn(&str) -> Result<Vec<u8>>,
    ) -> Result<()> {
        for head in heads.iter().map(AsRef::as_ref) {
            // Ask no more than needed: in a partial clone, another comparison
            // can fetch.
            if matches.is_empty() {
                break;
            }
            if self.holds(head)? {
                matches.keep_added(&compare(head)?)?;
            }
        }
        Ok(())
    }
}

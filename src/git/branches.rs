//! The branches a clone knows of, which name its handoff notes and sets of
//! translations.

use std::collections::BTreeSet;

use super::run::{Call, Error, Git};
use super::worktree::Worktree;

impl Git<'_> {
    /// The full refs of the clone's branches: the local ones, those that the
    /// `worktrees` are on, unborn ones included, and those that a remote's
    /// refs under `refs/remotes/<remote>/` stand for, its symbolic `HEAD`
    /// left out.
    ///
    /// Unlike Python, a fetch refspec that stores a remote's branches
    /// elsewhere is not followed back, and one that excludes some is not
    /// applied.
    pub fn branch_refs(
        &self,
        cwd: &str,
        worktrees: &[Worktree],
    ) -> Result<BTreeSet<String>, Error> {
        // A prunable worktree is gone but for what Git keeps of it.
        let mut branches: BTreeSet<String> = worktrees
            .iter()
            .filter(|worktree| !worktree.prunable)
            .filter_map(|worktree| worktree.branch.clone())
            .collect();
        let remotes: Vec<String> = self
            .remotes(cwd)?
            .into_iter()
            .map(|remote| format!("refs/remotes/{remote}/"))
            .collect();
        let mut args = vec![
            "for-each-ref",
            "--format=%(symref) %(refname)",
            "refs/heads/",
        ];
        args.extend(remotes.iter().map(String::as_str));
        for line in self.out(&args, cwd, Call::CHECKED)?.lines() {
            let Some(("", name)) = line.split_once(' ') else {
                continue;
            };
            if name.starts_with("refs/heads/") {
                branches.insert(name.to_owned());
            }
            // A remote whose name is a prefix of another's takes its refs too,
            // which keeps more names live, never fewer.
            for prefix in &remotes {
                if let Some(branch) = name.strip_prefix(prefix.as_str()) {
                    branches.insert(format!("refs/heads/{branch}"));
                }
            }
        }
        Ok(branches)
    }
}

#[cfg(test)]
mod tests {
    use crate::git::fixture::Fixture;

    #[test]
    fn branches_are_local_of_worktrees_and_of_remotes() {
        let fx = Fixture::repo_with_commit();
        let head = fx.head();
        fx.setup(&["branch", "local"]);
        fx.setup(&["remote", "add", "origin", "https://example.invalid/o.git"]);
        fx.setup(&["remote", "add", "other", "https://example.invalid/t.git"]);
        let refs = [
            "refs/remotes/origin/a/b",
            "refs/remotes/other/d",
            // Not of a remote, or stored outside refs/remotes/.
            "refs/remotes/mirror/c",
            "refs/keep/release",
            "refs/tags/v1",
        ];
        for name in refs {
            fx.setup(&["update-ref", name, &head]);
        }
        fx.setup(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/a/b",
        ]);
        fx.setup(&["worktree", "add", "-q", "--orphan", "-b", "unborn", "new"]);
        // Gone, on a branch that no ref holds.
        fx.setup(&["worktree", "add", "-q", "--orphan", "-b", "gone", "gone"]);
        std::fs::remove_dir_all(fx.dir.at("gone")).unwrap();
        let git = fx.git();
        let worktrees = git.worktrees(fx.path()).unwrap();
        assert!(worktrees.iter().any(|w| w.prunable), "{worktrees:?}");
        let found = git.branch_refs(fx.path(), &worktrees).unwrap();
        let want = [
            "refs/heads/a/b",
            "refs/heads/d",
            "refs/heads/local",
            "refs/heads/main",
            "refs/heads/unborn",
        ];
        assert_eq!(found.iter().collect::<Vec<_>>(), want);
    }
}

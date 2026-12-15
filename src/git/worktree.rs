//! Where a repository's worktrees and shared Git directory are.

use super::run::{Call, Error, Git, decode, failed, stdout_text};
use crate::fsx::same_path;

/// A worktree as `git worktree list` gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: String,
    /// The repository has no main worktree; only the first can be.
    pub bare: bool,
}

impl Git<'_> {
    /// The root of the worktree that holds `cwd`, or None when Git finds
    /// none there.
    ///
    /// Git exits alike outside a repository, in a Git directory and where it
    /// cannot read the config, so all of these are None. That suits a
    /// search; what must stop when Git fails, as the guard, asks otherwise.
    pub fn toplevel(&self, cwd: &str) -> Result<Option<String>, Error> {
        let args = ["rev-parse", "--show-toplevel"];
        let output = self.run(&args, cwd, Call::UNCHECKED)?;
        match output.code {
            0 => Ok(Some(stdout_text(output.stdout)?).filter(|top| !top.is_empty())),
            // A signal ended it, so it gave no answer.
            ..0 => Err(failed(&args, &output)),
            _ => Ok(None),
        }
    }

    /// The absolute path of the Git directory the worktrees share.
    pub fn common_dir(&self, cwd: &str) -> Result<String, Error> {
        let args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
        self.out(&args, cwd, Call::CHECKED)
    }

    /// The repository's worktrees, the main one first, with those whose
    /// directory is gone.
    pub fn worktrees(&self, cwd: &str) -> Result<Vec<Worktree>, Error> {
        let args = ["worktree", "list", "--porcelain", "-z"];
        let output = self.run(&args, cwd, Call::CHECKED)?;
        let mut worktrees: Vec<Worktree> = Vec::new();
        for field in decode(&output.stdout)?.split('\0') {
            if let Some(path) = field.strip_prefix("worktree ") {
                worktrees.push(Worktree {
                    path: path.to_owned(),
                    bare: false,
                });
            } else if field == "bare"
                && let Some(worktree) = worktrees.last_mut()
            {
                worktree.bare = true;
            }
        }
        Ok(worktrees)
    }

    /// The main worktree's root, where `listed` is [`Git::worktrees`] and
    /// `common` is [`Git::common_dir`] of the worktree at `top`. None when
    /// it cannot be known from there.
    ///
    /// With `git init --separate-git-dir`, Git lists the Git directory as
    /// the main worktree, and only the main worktree itself knows its root.
    pub fn main_root(
        &self,
        top: &str,
        common: &str,
        listed: &[Worktree],
    ) -> Result<Option<String>, Error> {
        let Some(main) = listed.first().filter(|main| !main.bare) else {
            return Ok(None);
        };
        let same = |a: &str, b: &str| same_path(a, b).map_err(|e| Error::Failed(e.to_string()));
        if !same(&main.path, common)? {
            return Ok(Some(main.path.clone()));
        }
        let at_main = same(&self.git_dir(top)?, common)?;
        Ok(at_main.then(|| top.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::fixture::Fixture;

    /// `name` in the fixture's directory, as Git spells it.
    fn at(fx: &Fixture, name: &str) -> String {
        let dir = fs::canonicalize(fx.path()).unwrap();
        dir.join(name).to_str().unwrap().to_owned()
    }

    #[test]
    fn the_root_of_the_worktree_around_a_directory() {
        let fx = Fixture::new();
        fx.setup(&["init", "-q", "a b\n"]);
        let top = at(&fx, "a b\n");
        fs::create_dir(format!("{top}/sub")).unwrap();
        // Trailing line feeds are lost, as in Python.
        let found = fx.git().toplevel(&format!("{top}/sub")).unwrap();
        assert_eq!(found.as_deref(), Some(top.trim_end()));
        let git = fx.git();
        assert_eq!(git.toplevel(fx.path()).unwrap(), None);
        assert_eq!(git.toplevel(&format!("{top}/.git")).unwrap(), None);
        fs::write(format!("{top}/.git/config"), "[bad").unwrap();
        assert_eq!(git.toplevel(&top).unwrap(), None);
    }

    #[test]
    fn a_git_that_gave_no_answer_is_an_error_not_no_worktree() {
        let fx = Fixture::with_program("git", None);
        let missing = fx.git().toplevel(fx.path());
        assert!(matches!(missing, Err(Error::Child { .. })), "{missing:?}");
        let fx = Fixture::with_program("git", Some("#!/bin/sh\nkill -KILL $$\n"));
        let killed = fx.git().toplevel(fx.path());
        assert!(matches!(killed, Err(Error::Failed(_))), "{killed:?}");
    }

    #[test]
    fn worktrees_are_listed_from_any_of_them_the_main_one_first() {
        let fx = Fixture::repo_with_commit();
        for name in ["one two", "gone"] {
            fx.setup(&["worktree", "add", "-q", "--detach", name]);
        }
        fs::remove_dir_all(at(&fx, "gone")).unwrap();
        let top = at(&fx, "");
        let top = top.trim_end_matches('/');
        let git = fx.git();
        let listed = git.worktrees(&at(&fx, "one two")).unwrap();
        let paths: Vec<&str> = listed.iter().map(|w| w.path.as_str()).collect();
        assert_eq!(paths[0], top);
        let mut linked = paths[1..].to_vec();
        linked.sort_unstable();
        assert_eq!(linked, [at(&fx, "gone"), at(&fx, "one two")]);
        assert!(listed.iter().all(|w| !w.bare));
        let common = git.common_dir(&at(&fx, "one two")).unwrap();
        assert_eq!(common, at(&fx, ".git"));
        assert_eq!(git.common_dir(top).unwrap(), common);
        let main = git.main_root(&at(&fx, "one two"), &common, &listed);
        assert_eq!(main.unwrap().as_deref(), Some(top));
    }

    #[test]
    fn a_bare_repository_has_no_main_worktree() {
        let fx = Fixture::new();
        fx.setup(&["init", "-q", "--bare", "bare"]);
        let bare = at(&fx, "bare");
        let listed = fx.git().worktrees(&bare).unwrap();
        assert_eq!(
            listed,
            [Worktree {
                path: bare.clone(),
                bare: true
            }]
        );
        assert_eq!(fx.git().main_root(&bare, &bare, &listed).unwrap(), None);
    }

    #[test]
    fn only_the_main_worktree_knows_its_root_with_a_separate_git_dir() {
        let fx = Fixture::new();
        fx.setup(&["init", "-q", "--separate-git-dir", "meta", "main"]);
        let (meta, main, linked) = (at(&fx, "meta"), at(&fx, "main"), at(&fx, "linked"));
        fx.setup(&["-C", "main", "worktree", "add", "-q", "--orphan", &linked]);
        let git = fx.git();
        let root_from = |top: &str| {
            let listed = git.worktrees(top).unwrap();
            assert_eq!(listed[0].path, meta);
            git.main_root(top, &git.common_dir(top).unwrap(), &listed)
                .unwrap()
        };
        assert_eq!(root_from(&main), Some(main.clone()));
        assert_eq!(root_from(&linked), None);
    }
}

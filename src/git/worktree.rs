//! Where a repository's worktrees and shared Git directory are.

use std::fmt;
use std::path::Path;

use super::run::{Call, Error, Git, decode, stdout_text};
use crate::fsx::same_path;

/// A worktree as `git worktree list` gives it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Worktree {
    pub path: String,
    /// The repository has no main worktree; only the first can be.
    pub bare: bool,
    /// The full ref of its branch, also an unborn one; None when HEAD is
    /// detached.
    pub branch: Option<String>,
    /// Its directory is gone but for what Git keeps of it.
    pub prunable: bool,
}

/// Why a directory is not usable as the worktree that Git lists there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoWorktree {
    /// Removed without `git worktree remove`, or on a disk that is away.
    Missing,
    NotARoot,
    OtherRepository,
    /// Another worktree of the same repository.
    OtherWorktree,
}

impl fmt::Display for NoWorktree {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NoWorktree::Missing => "its directory is missing",
            NoWorktree::NotARoot => "the directory is not the root of a worktree",
            NoWorktree::OtherRepository => "the directory now belongs to another repository",
            NoWorktree::OtherWorktree => "the directory now belongs to another worktree",
        })
    }
}

impl Git<'_> {
    /// The root of the worktree that holds `cwd`, or None when Git finds
    /// none there.
    ///
    /// Git exits alike outside a repository, in a Git directory and where it
    /// cannot read the config, so all of these are None. That suits a
    /// search; a command that runs in the worktree asks with
    /// [`Git::toplevel`].
    pub fn find_toplevel(&self, cwd: &str) -> Result<Option<String>, Error> {
        let args = ["rev-parse", "--show-toplevel"];
        let Some(output) = self.find(&args, cwd)? else {
            return Ok(None);
        };
        Ok(Some(stdout_text(output.stdout)?).filter(|top| !top.is_empty()))
    }

    /// [`Git::find_toplevel`] with the worktree's own Git directory and
    /// [`Git::common_dir`], in one call.
    pub fn find_worktree(&self, cwd: &str) -> Result<Option<[String; 3]>, Error> {
        let options = ["--show-toplevel", "--git-dir", "--git-common-dir"];
        let found = self.find_paths(options, cwd)?;
        Ok(found.filter(|[top, ..]| !top.is_empty()))
    }

    /// What `git rev-parse` gives for `options`, each an absolute path, or
    /// None when it finds no repository at `cwd` that has them all.
    fn find_paths<const N: usize>(
        &self,
        options: [&str; N],
        cwd: &str,
    ) -> Result<Option<[String; N]>, Error> {
        let args = [&["rev-parse", "--path-format=absolute"], &options[..]].concat();
        let Some(text) = self.find_text(&args, cwd)? else {
            return Ok(None);
        };
        let paths: Vec<String> = text.split('\n').map(str::to_owned).collect();
        match paths.try_into() {
            Ok(paths) => Ok(Some(paths)),
            Err(_) => Err(Error::Failed(format!(
                "{cwd}: a Git path holds a line feed"
            ))),
        }
    }

    /// [`Git::find_toplevel`], but a config that Git cannot read is an error, not
    /// the lack of a worktree.
    pub fn toplevel(&self, cwd: &str) -> Result<Option<String>, Error> {
        let top = self.find_toplevel(cwd)?;
        if top.is_none() {
            // Unlike `git config --list`, it also fails for a value that Git
            // does not take. Its answer needs no repository.
            self.run(&["var", "GIT_DEFAULT_BRANCH"], cwd, Call::CHECKED)?;
        }
        Ok(top)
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
            // A label may give its reason after a space.
            let (label, value) = field.split_once(' ').unwrap_or((field, ""));
            if label == "worktree" {
                worktrees.push(Worktree {
                    path: value.to_owned(),
                    ..Worktree::default()
                });
                continue;
            }
            let Some(worktree) = worktrees.last_mut() else {
                continue;
            };
            match label {
                "bare" => worktree.bare = true,
                "branch" => worktree.branch = Some(value.to_owned()),
                "prunable" => worktree.prunable = true,
                _ => {}
            }
        }
        Ok(worktrees)
    }

    /// The Git directory of the worktree at `path`, if that is the root of
    /// one whose common Git directory is `common`. With `git_dir`, it has to
    /// be the worktree with that Git directory.
    pub fn worktree_at(
        &self,
        path: &str,
        common: &str,
        git_dir: Option<&str>,
    ) -> Result<Result<String, NoWorktree>, Error> {
        if !Path::new(path).is_dir() {
            return Ok(Err(NoWorktree::Missing));
        }
        let options = ["--show-toplevel", "--git-common-dir", "--git-dir"];
        let Some([top, common_dir, found]) = self.find_paths(options, path)? else {
            return Ok(Err(NoWorktree::NotARoot));
        };
        if !same(&top, path)? {
            return Ok(Err(NoWorktree::NotARoot));
        }
        if !same(&common_dir, common)? {
            return Ok(Err(NoWorktree::OtherRepository));
        }
        match git_dir {
            Some(git_dir) if !same(&found, git_dir)? => Ok(Err(NoWorktree::OtherWorktree)),
            _ => Ok(Ok(found)),
        }
    }

    /// The main worktree's root, where `listed` is [`Git::worktrees`] and
    /// `common` is [`Git::common_dir`] of the worktree at `top`. None when
    /// it cannot be known from there.
    ///
    /// With `git init --separate-git-dir`, Git lists the Git directory as
    /// the main worktree, and with `core.worktree`, the directory around the
    /// Git directory; only the main worktree itself knows its root.
    pub fn main_root(
        &self,
        top: &str,
        common: &str,
        listed: &[Worktree],
    ) -> Result<Option<String>, Error> {
        let Some(main) = listed.first().filter(|main| !main.bare) else {
            return Ok(None);
        };
        let apart = same(&main.path, common)?;
        // One that Git lists where it is needs no further call.
        let is_top = |tree: &Worktree| same_path(&tree.path, top).unwrap_or(false);
        if (apart || !listed.iter().any(is_top)) && same(&self.git_dir(top)?, common)? {
            return Ok(Some(top.to_owned()));
        }
        Ok((!apart).then(|| main.path.clone()))
    }
}

/// [`same_path`], with its failure as Git's.
fn same(a: &str, b: &str) -> Result<bool, Error> {
    same_path(a, b).map_err(|e| Error::Failed(e.to_string()))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::fixture::Fixture;

    /// The fixture's directory, as Git spells it.
    fn root(fx: &Fixture) -> String {
        let root = fs::canonicalize(fx.path()).unwrap();
        root.to_str().unwrap().to_owned()
    }

    #[test]
    fn the_root_of_the_worktree_around_a_directory() {
        let fx = Fixture::new();
        fx.setup(&["init", "-q", "a b\n"]);
        let top = format!("{}/a b\n", root(&fx));
        fs::create_dir(format!("{top}/sub")).unwrap();
        // Trailing line feeds are lost, as in Python.
        let git = fx.git();
        let found = git.find_toplevel(&format!("{top}/sub")).unwrap();
        assert_eq!(found.as_deref(), Some(top.trim_end()));
        assert_eq!(git.find_toplevel(fx.path()).unwrap(), None);
        assert_eq!(git.find_toplevel(&format!("{top}/.git")).unwrap(), None);
        fs::write(format!("{top}/.git/config"), "[bad").unwrap();
        assert_eq!(git.find_toplevel(&top).unwrap(), None);
    }

    #[test]
    fn a_git_that_gave_no_answer_is_an_error_not_no_worktree() {
        let fx = Fixture::with_program("git", None);
        let missing = fx.git().find_toplevel(fx.path());
        assert!(matches!(missing, Err(Error::Failed(_))), "{missing:?}");
        let fx = Fixture::with_program("git", Some("#!/bin/sh\nkill -KILL $$\n"));
        let killed = fx.git().find_toplevel(fx.path());
        assert!(matches!(killed, Err(Error::Failed(_))), "{killed:?}");
    }

    #[test]
    fn a_worktree_and_its_git_directories_are_found_in_one_call() {
        let fx = Fixture::repo_with_commit();
        fx.setup(&["worktree", "add", "-q", "--detach", "one two"]);
        let top = root(&fx);
        let git = fx.git();
        let common_dir = format!("{top}/.git");
        let linked = format!("{common_dir}/worktrees/one-two");
        let trees = [
            (top.clone(), &common_dir),
            (format!("{top}/one two"), &linked),
        ];
        for (tree, git_dir) in trees {
            let sub = format!("{tree}/sub");
            fs::create_dir(&sub).unwrap();
            for cwd in [&tree, &sub] {
                let found = git.find_worktree(cwd).unwrap();
                assert_eq!(
                    found,
                    Some([tree.clone(), git_dir.clone(), common_dir.clone()])
                );
            }
        }
        assert_eq!(git.find_worktree(&format!("{top}/.git")).unwrap(), None);
        fx.setup(&["init", "-q", "a\nb"]);
        let odd = git.find_worktree(&format!("{top}/a\nb"));
        assert!(matches!(odd, Err(Error::Failed(_))), "{odd:?}");
    }

    #[test]
    fn worktrees_are_listed_from_any_of_them_the_main_one_first() {
        let fx = Fixture::repo_with_commit();
        for name in ["one two", "gone"] {
            fx.setup(&["worktree", "add", "-q", "--detach", name]);
        }
        let top = root(&fx);
        let [topic, gone] = ["one two", "gone"].map(|name| format!("{top}/{name}"));
        fs::remove_dir_all(&gone).unwrap();
        let git = fx.git();
        let listed = git.worktrees(&topic).unwrap();
        assert!(listed.iter().all(|w| !w.bare));
        assert_eq!(listed[0].path, top);
        let mut linked: Vec<_> = listed[1..].iter().map(|w| &w.path).collect();
        linked.sort_unstable();
        assert_eq!(linked, [&gone, &topic]);
        let common = git.common_dir(&topic).unwrap();
        assert_eq!(common, format!("{top}/.git"));
        assert_eq!(git.common_dir(&top).unwrap(), common);
        let main = git.main_root(&topic, &common, &listed).unwrap();
        assert_eq!(main, Some(top));
    }

    #[test]
    fn a_directory_is_a_worktree_only_at_its_root_and_of_the_repository() {
        let fx = Fixture::repo_with_commit();
        let top = root(&fx);
        for name in ["one", "two", "gone", "plain"] {
            fx.setup(&["worktree", "add", "-q", "--detach", name]);
        }
        let common = format!("{top}/.git");
        let git_dir = |name: &str| format!("{common}/worktrees/{name}");
        let at = |name: &str, git_dir: Option<&str>| {
            let path = format!("{top}/{name}");
            fx.git().worktree_at(&path, &common, git_dir).unwrap()
        };
        assert_eq!(at("", Some(&common)), Ok(common.clone()));
        assert_eq!(at("one", None), Ok(git_dir("one")));
        assert_eq!(at("one", Some(&git_dir("one"))), Ok(git_dir("one")));
        assert_eq!(
            at("one", Some(&git_dir("two"))),
            Err(NoWorktree::OtherWorktree)
        );
        fs::remove_dir_all(format!("{top}/gone")).unwrap();
        assert_eq!(at("gone", None), Err(NoWorktree::Missing));
        // Without its .git, the directory is part of the main worktree.
        fs::remove_file(format!("{top}/plain/.git")).unwrap();
        assert_eq!(at("plain", None), Err(NoWorktree::NotARoot));
        assert_eq!(at(".git", None), Err(NoWorktree::NotARoot));
        fx.setup(&["init", "-q", "other"]);
        assert_eq!(at("other", None), Err(NoWorktree::OtherRepository));
    }

    #[test]
    fn a_bare_repository_has_no_main_worktree() {
        let fx = Fixture::new();
        fx.setup(&["init", "-q", "--bare", "bare"]);
        let bare = format!("{}/bare", root(&fx));
        let listed = fx.git().worktrees(&bare).unwrap();
        assert_eq!(
            listed,
            [Worktree {
                path: bare.clone(),
                bare: true,
                ..Worktree::default()
            }]
        );
        assert_eq!(fx.git().main_root(&bare, &bare, &listed).unwrap(), None);
    }

    #[test]
    fn only_the_main_worktree_knows_its_root_with_a_separate_git_dir() {
        let fx = Fixture::new();
        fx.setup(&["init", "-q", "--separate-git-dir", "meta", "main"]);
        let root = root(&fx);
        let [meta, main, linked] = ["meta", "main", "linked"].map(|name| format!("{root}/{name}"));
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

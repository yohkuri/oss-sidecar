//! The `.git` marker of a worktree, read without starting Git, for hooks
//! that run after every tool call.

use std::fs;
use std::io::ErrorKind;

use crate::base::posix_path::{dirname, join, realpath};

/// The Git directory that the `.git` of the worktree at `top` names: the
/// directory itself, or where a `gitdir:` file leads. None when there is no
/// marker or it cannot be read.
pub fn git_dir_from_marker(top: &str) -> Option<String> {
    let dot = realpath(&join(top, ".git")).ok()?;
    if fs::metadata(&dot).ok()?.is_dir() {
        return Some(dot);
    }
    let text = fs::read_to_string(&dot).ok()?;
    let target = text
        .trim_end_matches(['\r', '\n'])
        .strip_prefix("gitdir: ")?;
    // As Git does: relative to the worktree, symlinks resolved before `..`.
    realpath(&join(top, target)).ok()
}

/// The Git directory that the worktree at `top` shares with the others of its
/// clone, which only that of a linked one names. None as for its own.
pub fn common_dir_from_marker(top: &str) -> Option<String> {
    let own = git_dir_from_marker(top)?;
    match fs::read_to_string(join(&own, "commondir")) {
        Ok(text) => realpath(&join(&own, text.trim_end_matches('\n'))).ok(),
        Err(e) if e.kind() == ErrorKind::NotFound => Some(own),
        Err(_) => None,
    }
}

/// The nearest of `directory` and its parents that holds a `.git` marker
/// of any kind, as Git looks for one, without starting it.
pub fn nearest_dot_git(directory: &str) -> Option<String> {
    let mut directory = directory;
    loop {
        if fs::symlink_metadata(join(directory, ".git")).is_ok() {
            return Some(directory.to_owned());
        }
        let parent = dirname(directory);
        if parent == directory {
            return None;
        }
        directory = parent;
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::{common_dir_from_marker, git_dir_from_marker};
    use crate::base::testdir::TestDir;

    #[test]
    fn a_directory_is_the_git_directory() {
        let dir = TestDir::new();
        fs::create_dir_all(dir.at("wt/.git")).unwrap();
        let real = fs::canonicalize(dir.at("wt/.git")).unwrap();
        let real = real.to_str().map(str::to_owned);
        assert_eq!(git_dir_from_marker(&dir.at("wt")), real);
        // Also where a symlink leads to it.
        fs::create_dir(dir.at("other")).unwrap();
        symlink("../wt/.git", dir.at("other/.git")).unwrap();
        assert_eq!(git_dir_from_marker(&dir.at("other")), real);
        assert_eq!(git_dir_from_marker(&dir.at("none")), None);
    }

    #[test]
    fn a_relative_gitdir_resolves_symlinks_before_dot_dot() {
        let dir = TestDir::new();
        let root = fs::canonicalize(dir.path()).unwrap();
        let root = root.to_str().unwrap();
        fs::create_dir_all(dir.at("real/sub")).unwrap();
        fs::create_dir(dir.at("real/meta")).unwrap();
        symlink(dir.at("real/sub"), dir.at("link")).unwrap();
        // From link, which is real/sub, `..` is real.
        fs::write(dir.at("link/.git"), "gitdir: ../meta\r\n").unwrap();
        assert_eq!(
            git_dir_from_marker(&dir.at("link")),
            Some(format!("{root}/real/meta"))
        );
        fs::write(dir.at("link/.git"), "not a marker\n").unwrap();
        assert_eq!(git_dir_from_marker(&dir.at("link")), None);
    }

    /// Also where the clones are in a directory of that name.
    #[test]
    fn only_the_worktrees_of_a_clone_share_a_directory() {
        let dir = TestDir::new();
        for name in ["a", "b"] {
            fs::create_dir_all(dir.at(&format!("worktrees/{name}/.git/worktrees/wt"))).unwrap();
        }
        let own = dir.at("worktrees/a/.git/worktrees/wt");
        fs::write(format!("{own}/commondir"), "../..\n").unwrap();
        fs::create_dir(dir.at("wt")).unwrap();
        fs::write(dir.at("wt/.git"), format!("gitdir: {own}\n")).unwrap();
        let common = |name: &str| common_dir_from_marker(&dir.at(name));
        let real = fs::canonicalize(dir.at("worktrees/a/.git")).unwrap();
        assert_eq!(common("wt").as_deref(), real.to_str());
        assert_eq!(common("worktrees/a"), common("wt"));
        assert_ne!(common("worktrees/b"), common("wt"));
        assert_eq!(common("none"), None);
    }
}

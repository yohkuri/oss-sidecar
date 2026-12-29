//! The `.git` marker of a worktree, read without starting Git, for hooks
//! that run after every tool call.

use std::fs;
use std::io;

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

/// The Git directory that the worktrees of the one with `git_dir` share: what
/// its `commondir` file names, or itself without one. None when that cannot be
/// read.
pub fn shared_git_dir(git_dir: &str) -> Option<String> {
    match fs::read_to_string(join(git_dir, "commondir")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(git_dir.to_owned()),
        named => realpath(&join(git_dir, named.ok()?.trim_end_matches(['\r', '\n']))).ok(),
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

    use super::git_dir_from_marker;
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
}

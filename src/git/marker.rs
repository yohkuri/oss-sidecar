//! The `.git` marker of a worktree, read without starting Git, for hooks
//! that run after every tool call.

use std::fs;

use crate::base::posix_path::{join, realpath};

/// The Git directory that the `.git` of the worktree at `top` names: the
/// directory itself, or where a `gitdir:` file leads. None when there is no
/// marker or it cannot be read.
pub fn git_dir_from_marker(top: &str) -> Option<String> {
    let dot = join(top, ".git");
    let data = match fs::metadata(&dot) {
        Ok(found) if found.is_dir() => return Some(dot),
        Ok(_) => fs::read(&dot).ok()?,
        Err(_) => return None,
    };
    let text = std::str::from_utf8(&data).ok()?;
    let target = text
        .trim_end_matches(['\r', '\n'])
        .strip_prefix("gitdir: ")?;
    // As Git does: relative to the worktree, symlinks resolved before `..`.
    realpath(&join(top, target)).ok()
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
        assert_eq!(git_dir_from_marker(&dir.at("wt")), Some(dir.at("wt/.git")));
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

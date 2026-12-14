//! What Git says about the repository around a directory: Python's
//! `git.git_dir`, `has_head` and `OBJECT_ID`.

use super::run::{Call, Error, Git};

/// Whether `text` is a full object id: 40 or 64 lowercase hex digits.
pub fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Git<'_> {
    /// The absolute path of the worktree's Git directory.
    pub fn git_dir(&self, cwd: &str) -> Result<String, Error> {
        let args = ["rev-parse", "--path-format=absolute", "--git-dir"];
        self.out(&args, cwd, Call::CHECKED)
    }

    /// Whether HEAD names an object, which it does not on an unborn branch.
    /// Unlike Python, Git's failure is an error, not an unborn branch.
    pub fn has_head(&self, cwd: &str) -> Result<bool, Error> {
        let args = ["rev-parse", "--verify", "--quiet", "HEAD"];
        Ok(self.ask(&args, cwd)?.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::fixture::Fixture;

    #[test]
    fn object_ids_are_full_lowercase_hex() {
        assert!(is_object_id(&"a".repeat(40)));
        assert!(is_object_id(&"0123456789abcdef".repeat(4)));
        assert!(!is_object_id(&"A".repeat(40)));
        assert!(!is_object_id(&"a".repeat(39)));
        assert!(!is_object_id(&"a".repeat(41)));
        assert!(!is_object_id(&"g".repeat(40)));
    }

    #[test]
    fn the_git_dir_is_absolute() {
        let fx = Fixture::repo();
        let git_dir = fx.git().git_dir(fx.path()).unwrap();
        assert_eq!(
            std::fs::canonicalize(git_dir).unwrap(),
            std::fs::canonicalize(format!("{}/.git", fx.path())).unwrap()
        );
        assert!(fx.git().git_dir(Fixture::new().path()).is_err());
    }

    #[test]
    fn an_unborn_branch_has_no_head() {
        let fx = Fixture::repo();
        assert!(!fx.git().has_head(fx.path()).unwrap());
        fx.commit();
        assert!(fx.git().has_head(fx.path()).unwrap());
        // Git fails with 128 outside a repository.
        let outside = fx.git().has_head(Fixture::new().path());
        assert!(matches!(outside, Err(Error::Failed(_))), "{outside:?}");
    }
}

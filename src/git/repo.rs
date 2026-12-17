//! What Git says about itself and the repository around a directory:
//! Python's `git.version`, `git_dir`, `has_head` and `OBJECT_ID`.

use regex::Regex;

use super::run::{Call, Error, Git};
use crate::base::text;

/// The oldest Git the tool works with, as major and minor.
const MIN_VERSION: (u32, u32) = (2, 45);

/// A commit as a walk of the history sees it.
pub struct Commit {
    pub id: String,
    /// Where the walk goes on from it: none at the end of a shallow clone's
    /// history, whatever the commit itself names.
    pub parents: Vec<String>,
}

/// Whether `text` is a full object id: 40 or 64 lowercase hex digits.
pub fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The version in `git --version`, as its first `major.minor[.patch]`,
/// with a missing patch level read as 0.
fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let pattern = Regex::new(r"([0-9]+)\.([0-9]+)(?:\.([0-9]+))?").expect("a valid pattern");
    let found = pattern.captures(text)?;
    let number = |i| found.get(i).map_or(Ok(0), |m| m.as_str().parse());
    Some((number(1).ok()?, number(2).ok()?, number(3).ok()?))
}

impl Git<'_> {
    /// The version of Git, asked from `/` so that no repository's config
    /// is read.
    pub fn version(&self) -> Result<(u32, u32, u32), Error> {
        let text = self.out(&["--version"], "/", Call::CHECKED)?;
        parse_version(&text).ok_or_else(|| {
            Error::Failed(format!(
                "cannot read the Git version from {}",
                text::repr(&text)
            ))
        })
    }

    /// Refuses a Git older than [`MIN_VERSION`].
    pub fn require(&self) -> Result<(), Error> {
        let (major, minor, patch) = self.version()?;
        if (major, minor) >= MIN_VERSION {
            return Ok(());
        }
        Err(Error::Failed(format!(
            "Git {major}.{minor}.{patch} is too old; {} needs Git {}.{} or later",
            crate::NAME,
            MIN_VERSION.0,
            MIN_VERSION.1
        )))
    }

    /// The commits that `git rev-list` walks for `range`. The walk fetches
    /// nothing: a commit that is missing is an error.
    pub fn commits(&self, cwd: &str, range: &[&str]) -> Result<Vec<Commit>, Error> {
        let mut env = self.env.to_vec();
        env.push(("GIT_NO_LAZY_FETCH".into(), "1".into()));
        let call = Call {
            env: Some(&env),
            ..Call::CHECKED
        };
        let walked = self.out(&[&["rev-list", "--parents"], range].concat(), cwd, call)?;
        let commit = |line: &str| {
            let mut ids = line.split(' ').map(str::to_owned);
            Commit {
                id: ids.next().unwrap_or_default(),
                parents: ids.collect(),
            }
        };
        Ok(walked.lines().map(commit).collect())
    }

    /// The absolute path of the worktree's Git directory.
    pub fn git_dir(&self, cwd: &str) -> Result<String, Error> {
        let args = ["rev-parse", "--path-format=absolute", "--git-dir"];
        self.out(&args, cwd, Call::CHECKED)
    }

    /// The files of the worktree at `top`, tracked or neither tracked nor
    /// ignored, as paths from there that each end in a NUL. No pathspec
    /// selects them, so the variables that change how Git reads one do not
    /// matter.
    pub fn files(&self, top: &str) -> Result<Vec<u8>, Error> {
        let args = [
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            // Else a path with conflicts is there for each stage.
            "--deduplicate",
        ];
        Ok(self.run(&args, top, Call::CHECKED)?.stdout)
    }

    /// Whether Git found the file system at `cwd` to ignore case.
    pub fn ignore_case(&self, cwd: &str) -> Result<bool, Error> {
        let args = ["config", "--type=bool", "--get", "core.ignorecase"];
        Ok(self.ask_text(&args, cwd)?.as_deref() == Some("true"))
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
    fn the_version_is_the_first_dotted_number() {
        assert_eq!(parse_version("git version 2.54.0"), Some((2, 54, 0)));
        assert_eq!(
            parse_version("git version 2.50.1 (Apple Git-155)"),
            Some((2, 50, 1))
        );
        assert_eq!(parse_version("git version 2.54"), Some((2, 54, 0)));
        assert_eq!(parse_version("git version 2.54.0.rc1.3"), Some((2, 54, 0)));
        assert_eq!(parse_version("git version two"), None);
        assert_eq!(parse_version("git version 4294967296.0"), None);
    }

    #[test]
    fn the_version_comes_from_git() {
        let (major, minor, _) = Fixture::new().git().version().unwrap();
        assert!((major, minor) >= MIN_VERSION, "{major}.{minor}");
        let failing = "#!/bin/sh\necho 'git version 2.54.0'\nexit 3\n";
        let fx = Fixture::with_program("git", Some(failing));
        assert!(matches!(fx.git().version(), Err(Error::Failed(_))));
        let fx = Fixture::with_program("git", Some("#!/bin/sh\necho 'git version x'\n"));
        let unread = fx.git().version().unwrap_err();
        assert_eq!(
            unread.to_string(),
            "cannot read the Git version from 'git version x'"
        );
    }

    #[test]
    fn an_old_git_is_refused() {
        for (version, old) in [("2.44.1", true), ("2.45.0", false), ("3.0.0", false)] {
            let body = format!("#!/bin/sh\necho 'git version {version}'\n");
            let required = Fixture::with_program("git", Some(&body)).git().require();
            let want = format!("Git {version} is too old; oss-sidecar needs Git 2.45 or later");
            let why = required.err().map(|e| e.to_string());
            assert_eq!(why, old.then_some(want));
        }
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

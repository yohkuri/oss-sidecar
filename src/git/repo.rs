//! What Git says about itself and the repository around a directory:
//! Python's `git.version`, `git_dir`, `has_head` and `OBJECT_ID`.

use super::run::{Call, Error, Git};

/// The oldest Git the tool works with, as major and minor: the first that
/// runs hooks named in its config, as the guard is registered.
const MIN_VERSION: (u32, u32) = (2, 54);

/// Lists the files of a worktree, tracked or neither tracked nor ignored.
const FILES: [&str; 6] = [
    "ls-files",
    "-z",
    "--cached",
    "--others",
    "--exclude-standard",
    // Else a path with conflicts is there for each stage.
    "--deduplicate",
];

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
    let version = text.split(' ').find(|word| word.contains('.'))?;
    let mut parts = version.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((
        major,
        minor,
        parts.next().and_then(|n| n.parse().ok()).unwrap_or(0),
    ))
}

impl Git<'_> {
    /// The version of Git, asked from `/` so that no repository's config
    /// is read.
    fn version(&self) -> Result<(u32, u32, u32), Error> {
        let text = self.out(&["--version"], "/", Call::CHECKED)?;
        parse_version(&text)
            .ok_or_else(|| Error::Failed(format!("cannot read the Git version from '{text}'")))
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

    /// The absolute path of the worktree's Git directory.
    pub fn git_dir(&self, cwd: &str) -> Result<String, Error> {
        let args = ["rev-parse", "--path-format=absolute", "--git-dir"];
        self.out(&args, cwd, Call::CHECKED)
    }

    /// The files of the worktree at `top`, tracked or neither tracked nor
    /// ignored, as paths from there that each end in a NUL.
    pub fn files(&self, top: &str) -> Result<Vec<u8>, Error> {
        Ok(self.run(&FILES, top, Call::CHECKED)?.stdout)
    }

    /// Those of `paths`, relative to the worktree's root `top`, that are
    /// among its [`Git::files`], in Git's order.
    pub fn files_among(&self, top: &str, paths: &[&str]) -> Result<Vec<String>, Error> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let specs: Vec<String> = paths.iter().map(|p| format!(":(literal){p}")).collect();
        let mut args = FILES.to_vec();
        args.push("--");
        args.extend(specs.iter().map(String::as_str));
        let output = self.run(&args, top, Call::CHECKED)?.stdout;
        let found = output.split(|&b| b == 0);
        let named = found.filter_map(|name| paths.iter().find(|p| p.as_bytes() == name));
        Ok(named.map(|&path| path.to_owned()).collect())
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
        for (version, old) in [("2.53.1", true), ("2.54.0", false), ("3.0.0", false)] {
            let body = format!("#!/bin/sh\necho 'git version {version}'\n");
            let required = Fixture::with_program("git", Some(&body)).git().require();
            let want = format!("Git {version} is too old; oss-sidecar needs Git 2.54 or later");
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

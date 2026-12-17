//! Where the tool may write in a worktree: only at a path that the project
//! does not have and Git ignores, so that nothing of the sidecar's reaches
//! the public repository. See "Ignore checks" in docs/design.md.

use crate::base::posix_path::{join, split};
use crate::fsx::{FileType, path_kind};
use crate::git::{self, Git};

/// What stands at one path, or would, as far as Git is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// The project has it, or something below it, in the index or at HEAD.
    Tracked,
    /// Something else is where the path needs a directory, such as a
    /// symlink, beyond which Git does not look.
    Blocked,
    /// Git would show it to the user as a new file.
    Shown,
    /// The tool may write there.
    Ignored,
}

/// The standing of each of `paths` in the worktree at `top`, in order. A
/// path that ends in a slash is a directory's.
///
/// It holds only until someone switches branches or edits an ignore file,
/// so the tool asks again right before it writes.
pub fn standings<const N: usize>(
    git: &Git,
    top: &str,
    paths: [&str; N],
) -> Result<[Standing; N], git::Error> {
    let tracked = git.tracked_among(top, &paths)?;
    let mut blocked = Vec::new();
    for path in paths {
        if blocks(&join(top, split(path).0))? {
            blocked.push(path);
        }
    }
    let mut asked = paths.to_vec();
    asked.retain(|path| !tracked.contains(path) && !blocked.contains(path));
    let ignored = git.ignored_among(top, &asked)?;
    Ok(paths.map(|path| {
        if tracked.contains(&path) {
            Standing::Tracked
        } else if blocked.contains(&path) {
            Standing::Blocked
        } else if ignored.contains(&path) {
            Standing::Ignored
        } else {
            Standing::Shown
        }
    }))
}

/// Whether something that is no directory is at `directory`.
fn blocks(directory: &str) -> Result<bool, git::Error> {
    let directory = directory.trim_end_matches('/');
    match path_kind(directory) {
        Ok(kind) => Ok(kind.is_some_and(|kind| kind != FileType::Directory)),
        Err(e) => Err(git::Error::Failed(format!("{directory}: {e}"))),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::connection::{codex, gemini, settings};
    use crate::git::fixture::Fixture;

    fn all(fx: &Fixture) -> [Standing; 3] {
        let paths = [gemini::PATH, codex::PATH, settings::PATH];
        standings(&fx.git(), fx.path(), paths).unwrap()
    }

    #[test]
    fn each_path_stands_on_its_own() {
        let fx = Fixture::repo();
        assert_eq!(all(&fx), [Standing::Shown; 3]);
        fs::write(fx.dir.at(".gitignore"), "/.codex/\n/GEMINI.md\n").unwrap();
        fs::write(fx.dir.at("GEMINI.md"), "").unwrap();
        fx.setup(&["add", "-f", "GEMINI.md"]);
        assert_eq!(
            all(&fx),
            [Standing::Tracked, Standing::Ignored, Standing::Shown]
        );
    }

    #[test]
    fn a_symlink_or_a_file_in_place_of_a_directory_is_told_apart() {
        let fx = Fixture::repo();
        symlink("elsewhere", fx.dir.at(".claude")).unwrap();
        fs::write(fx.dir.at(".codex"), "").unwrap();
        let [gemini, rest @ ..] = all(&fx);
        assert_eq!((gemini, rest), (Standing::Shown, [Standing::Blocked; 2]));
        // What the project has is the project's, whatever its type.
        fx.setup(&["add", ".claude", ".codex"]);
        assert_eq!(all(&fx)[1], Standing::Tracked);
    }

    #[test]
    fn a_path_the_tool_may_write_to_costs_three_calls() {
        let log = Fixture::new();
        let mut fx = Fixture::repo_with_commit();
        let real = crate::base::which::which("git", None).unwrap();
        let spy = format!(
            "#!/bin/sh\necho >> '{}'\nexec '{real}' \"$@\"\n",
            log.dir.at("log")
        );
        crate::base::testdir::executable(&log.dir.at("git"), &spy, 0o755);
        let path = format!("{}:{}", log.path(), std::env::var("PATH").unwrap());
        fx.set_env("PATH", path);
        all(&fx);
        assert_eq!(
            fs::read_to_string(log.dir.at("log"))
                .unwrap()
                .lines()
                .count(),
            3
        );
    }
}

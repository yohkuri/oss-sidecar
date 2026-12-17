//! Where the tool may write in a worktree: only at a path that the project
//! does not have and Git ignores, so that nothing of the sidecar's reaches
//! the public repository. See "Ignore checks" in docs/design.md.

use super::{codex, gemini, settings};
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

/// The standing of each item in one worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Standings {
    pub gemini: Standing,
    pub codex: Standing,
    pub settings: Standing,
}

/// The standing of each item in the worktree at `top`.
///
/// It holds only until someone switches branches or edits an ignore file,
/// so the tool asks again right before it writes.
pub fn standings(git: &Git, top: &str) -> Result<Standings, git::Error> {
    let items: [&[&str]; 3] = [
        &[gemini::PATH],
        // Git may ignore the directory and still show the file, as under
        // `/.codex/*` with `!/.codex/config.toml`.
        &[codex::PATH, codex::CONFIG_PATH],
        &[settings::PATH],
    ];
    let [gemini, codex, settings] = each(git, top, items)?;
    Ok(Standings {
        gemini,
        codex,
        settings,
    })
}

/// The standing of each of `items`, in order: its own path, then those below
/// it that the tool writes, of which Git has to ignore every one. A path that
/// ends in a slash is a directory's.
fn each<const N: usize>(
    git: &Git,
    top: &str,
    items: [&[&str]; N],
) -> Result<[Standing; N], git::Error> {
    let tracked = git.tracked_among(top, &items.map(|paths| paths[0]))?;
    let mut blocked = Vec::new();
    for paths in items {
        if blocks(&join(top, split(paths[0]).0))? {
            blocked.push(paths[0]);
        }
    }
    let mut asked = items.to_vec();
    asked.retain(|paths| !tracked.contains(&paths[0]) && !blocked.contains(&paths[0]));
    let ignored = git.ignored_among(top, &asked.concat())?;
    Ok(items.map(|paths| {
        if tracked.contains(&paths[0]) {
            Standing::Tracked
        } else if blocked.contains(&paths[0]) {
            Standing::Blocked
        } else if paths.iter().all(|path| ignored.contains(path)) {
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
    use crate::base::shlex::quote;
    use crate::git::fixture::Fixture;

    /// The standings of `GEMINI.md`, `.codex/` and the settings, in order.
    fn all(fx: &Fixture) -> [Standing; 3] {
        let found = standings(&fx.git(), fx.path()).unwrap();
        [found.gemini, found.codex, found.settings]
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
    fn a_directory_is_ignored_only_with_the_file_the_tool_writes_there() {
        let fx = Fixture::repo();
        let rules = "/.codex/*\n!/.codex/config.toml\n";
        fs::write(fx.dir.at(".gitignore"), rules).unwrap();
        assert_eq!(all(&fx)[1], Standing::Shown);
        // Git looks at no rule for a file below a directory that is ignored
        // itself, as by the pattern the tool adds.
        fs::write(fx.dir.at(".git/info/exclude"), "/.codex/\n").unwrap();
        assert_eq!(all(&fx)[1], Standing::Ignored);
        fs::write(fx.dir.at(".gitignore"), "!/.codex/\n").unwrap();
        assert_eq!(all(&fx)[1], Standing::Shown);
    }

    #[test]
    fn the_users_pathspec_variables_change_nothing() {
        let mut fx = Fixture::repo();
        fs::write(fx.dir.at(".gitignore"), "/.codex/\n").unwrap();
        fs::write(fx.dir.at("GEMINI.md"), "").unwrap();
        fx.setup(&["add", "GEMINI.md"]);
        let want = [Standing::Tracked, Standing::Ignored, Standing::Shown];
        for mode in ["LITERAL", "GLOB", "NOGLOB", "ICASE"] {
            let variable = format!("GIT_{mode}_PATHSPECS");
            fx.set_env(&variable, "1");
            assert_eq!(all(&fx), want, "{variable}");
            fx.env.retain(|(key, _)| key != variable.as_str());
        }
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
            "#!/bin/sh\necho >> {}\nexec {} \"$@\"\n",
            quote(&log.dir.at("log")),
            quote(&real)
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

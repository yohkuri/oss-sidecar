//! Where the tool may write in a worktree: only at a path that the project
//! does not have and Git ignores, so that nothing of the sidecar's reaches
//! the public repository. See "Ignore checks" in docs/design.md.

use super::{codex, gemini, settings};
use crate::base::posix_path::{dirname, join};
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

/// The paths of each item: its own, then those below it that the tool
/// writes, of which Git has to ignore every one. One that ends in a slash is
/// a directory's.
pub(crate) type Paths = &'static [&'static str];

pub(crate) const GEMINI: Paths = &[gemini::PATH];
/// Git may ignore the directory and still show the file, as under
/// `/.codex/*` with `!/.codex/config.toml`.
pub(crate) const CODEX: Paths = &[codex::PATH, codex::CONFIG_PATH];
/// The file alone, where the project may track others beside it.
pub(crate) const CODEX_CONFIG: Paths = &[codex::CONFIG_PATH];
pub(crate) const SETTINGS: Paths = &[settings::PATH];

/// The sidecar's own directories for what stays on this machine.
pub(crate) const STATE: Paths = &[".state/"];
pub(crate) const TRANSLATIONS: Paths = &["translations/"];

/// The standing of each item in the worktree at `top`.
///
/// It holds only until someone switches branches or edits an ignore file,
/// so the tool asks for the [`standing`] again right before it writes.
pub fn standings(git: &Git, top: &str) -> Result<Standings, git::Error> {
    let [gemini, codex, settings] = each(git, top, [GEMINI, CODEX, SETTINGS])?;
    Ok(Standings {
        gemini,
        codex,
        settings,
    })
}

/// The standing of the one item with these paths in the worktree at `top`.
pub(crate) fn standing(git: &Git, top: &str, paths: Paths) -> Result<Standing, git::Error> {
    each(git, top, [paths]).map(|[standing]| standing)
}

/// The standing of each of `items` in the worktree at `top`.
pub(crate) fn each<const N: usize>(
    git: &Git,
    top: &str,
    items: [Paths; N],
) -> Result<[Standing; N], git::Error> {
    let tracked = git.tracked_among(top, &items.map(|paths| paths[0]))?;
    let mut found = [Standing::Shown; N];
    let mut asked = Vec::new();
    for (standing, paths) in found.iter_mut().zip(items) {
        if tracked.contains(&paths[0]) {
            *standing = Standing::Tracked;
        } else if blocks(&join(top, dirname(paths[0])))? {
            *standing = Standing::Blocked;
        } else {
            asked.extend_from_slice(paths);
        }
    }
    let ignored = git.ignored_among(top, &asked)?;
    for (standing, paths) in found.iter_mut().zip(items) {
        if paths.iter().all(|path| ignored.contains(path)) {
            *standing = Standing::Ignored;
        }
    }
    Ok(found)
}

/// Whether something that is no directory is at `directory`.
fn blocks(directory: &str) -> Result<bool, git::Error> {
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
        // Nor is the file enough: the tool owns the whole directory.
        fs::write(fx.dir.at(".gitignore"), "/.codex/config.toml\n").unwrap();
        assert_eq!(all(&fx)[1], Standing::Shown);
        fs::write(fx.dir.at(".gitignore"), rules).unwrap();
        // Git looks at no rule for a file below a directory that is ignored
        // itself, as by the pattern the tool adds.
        fs::write(fx.dir.at(".git/info/exclude"), "/.codex/\n").unwrap();
        assert_eq!(all(&fx)[1], Standing::Ignored);
        fs::write(fx.dir.at(".gitignore"), "!/.codex/\n").unwrap();
        assert_eq!(all(&fx)[1], Standing::Shown);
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
    fn where_nothing_is_tracked_it_costs_two_calls() {
        let mut fx = Fixture::repo_with_commit();
        fx.stub(
            "git",
            "echo >> \"${0%/*}/log\"\nPATH=$REAL_PATH exec git \"$@\"",
        );
        all(&fx);
        let log = fs::read_to_string(fx.dir.at("bin/log")).unwrap();
        assert_eq!(log.lines().count(), 2);
    }
}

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
    /// The settings are in a `.claude` that is a repository of its own, whose
    /// Git goes by its own rules.
    Apart,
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

/// The paths by which Git is asked about an item. One that ends in a slash is
/// a directory's.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Paths {
    /// The item's own. The project has the item once it tracks this, or
    /// something below it.
    pub(crate) item: &'static str,
    /// What the tool writes there, which Git has to ignore. It is all that
    /// may be hidden: Git overwrites a file that it ignores without asking,
    /// also one that the user put beside the tool's.
    pub(crate) written: &'static str,
}

impl Paths {
    const fn only(path: &'static str) -> Paths {
        Paths {
            item: path,
            written: path,
        }
    }

    /// What the worktree's record lists the item as.
    pub(crate) fn name(self) -> &'static str {
        self.item.trim_end_matches('/')
    }

    /// The pattern by which `link` has Git ignore what the tool writes.
    pub(crate) fn pattern(self) -> String {
        format!("/{}", self.written)
    }

    /// Whether `pattern` is the one that `link` adds for the item, or that
    /// earlier versions did, `/.codex/`, which hid the whole directory.
    pub(crate) fn hidden_by(self, pattern: &str) -> bool {
        let path = pattern.strip_prefix('/');
        path.is_some_and(|path| path == self.written || path == self.item)
    }
}

pub(crate) const GEMINI: Paths = Paths::only(gemini::PATH);
pub(crate) const CODEX: Paths = Paths {
    item: codex::PATH,
    written: codex::CONFIG_PATH,
};
/// The file alone, where the project may track others beside it.
pub(crate) const CODEX_CONFIG: Paths = Paths::only(codex::CONFIG_PATH);
pub(crate) const SETTINGS: Paths = Paths::only(settings::PATH);
/// What the tool makes in a worktree.
pub(crate) const ITEMS: [Paths; 3] = [GEMINI, CODEX, SETTINGS];

/// The sidecar's own directories for what stays on this machine.
pub(crate) const STATE: Paths = Paths::only(".state/");
pub(crate) const TRANSLATIONS: Paths = Paths::only("translations/");

/// The standing of each item in the worktree at `top`.
///
/// It holds only until someone switches branches or edits an ignore file,
/// so the tool asks for the [`standing`] again right before it writes.
pub fn standings(git: &Git, top: &str) -> Result<Standings, git::Error> {
    let [gemini, codex, settings] = each(git, top, ITEMS)?;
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
    let tracked = git.tracked_among(top, &items.map(|paths| paths.item))?;
    let mut found = [Standing::Shown; N];
    let mut asked = Vec::new();
    for (standing, paths) in found.iter_mut().zip(items) {
        let directory = join(top, dirname(paths.item));
        if tracked.contains(&paths.item) {
            *standing = Standing::Tracked;
        } else if blocks(&directory)? {
            *standing = Standing::Blocked;
        } else if paths.item == settings::PATH && in_repository(&directory)? {
            *standing = Standing::Apart;
        } else {
            asked.push(paths.written);
        }
    }
    let ignored = git.ignored_among(top, &asked)?;
    for (standing, paths) in found.iter_mut().zip(items) {
        if ignored.contains(&paths.written) {
            *standing = Standing::Ignored;
        }
    }
    Ok(found)
}

/// Whether something that is no directory is at `directory`.
fn blocks(directory: &str) -> Result<bool, git::Error> {
    Ok(kind_of(directory)?.is_some_and(|kind| kind != FileType::Directory))
}

/// Whether `directory`, one in a worktree, is a repository of its own, such
/// as a submodule.
pub(crate) fn in_repository(directory: &str) -> Result<bool, git::Error> {
    Ok(kind_of(&join(directory, ".git"))?.is_some())
}

fn kind_of(path: &str) -> Result<Option<FileType>, git::Error> {
    path_kind(path).map_err(|e| git::Error::Failed(format!("{path}: {e}")))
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
    fn a_codex_is_ignored_with_the_file_the_tool_writes_there() {
        let fx = Fixture::repo();
        let rules = "/.codex/*\n!/.codex/config.toml\n";
        fs::write(fx.dir.at(".gitignore"), rules).unwrap();
        assert_eq!(all(&fx)[1], Standing::Shown);
        // The pattern that the tool adds does not outrank that.
        let own = |pattern: &str| fs::write(fx.dir.at(".git/info/exclude"), pattern).unwrap();
        own(&CODEX.pattern());
        assert_eq!(all(&fx)[1], Standing::Shown);
        // The file is enough: what others put beside it stays in sight.
        fs::write(fx.dir.at(".gitignore"), "!/.codex/\n").unwrap();
        assert_eq!(all(&fx)[1], Standing::Ignored);
        fs::write(fx.dir.at(".gitignore"), rules).unwrap();
        // Git looks at no rule for a file below a directory that is ignored
        // itself, as by the pattern that earlier versions added.
        own("/.codex/\n");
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

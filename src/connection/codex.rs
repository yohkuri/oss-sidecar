//! `.codex/` at the worktree's root, which holds only the `config.toml` that
//! lets Codex write to the sidecar. Codex loads everything in that
//! directory, so the tool owns it whole or not at all. Here is only what is
//! there and whose it is. See "Keeping `.codex/` the tool's own" in
//! docs/design.md.

use std::io;

use super::standing::Standing;
use crate::base::digest::sha256;
use crate::base::json::Value;
use crate::base::posix_path::join;
use crate::fsx::{Component, Dir, Errno, Found, fstat};
use crate::ownership::{Entry, fingerprint_matches, is_pending};

/// The directory in the worktree, as Git is asked about it.
pub const PATH: &str = ".codex/";
/// The directory's name, under which the record lists it.
pub const NAME: &str = ".codex";
pub const CONFIG: Component = Component::of("config.toml");
/// The file in the worktree, as Git is asked about it.
pub const CONFIG_PATH: &str = ".codex/config.toml";

/// What is at the path, in the order it is decided.
#[derive(Debug)]
pub enum State {
    /// The project has files there.
    Tracked,
    /// A symlink or a file.
    NotADirectory,
    /// Git would show what the tool writes there.
    Shown,
    Absent,
    /// The directory that the tool made.
    Ours(Ours),
    /// Exactly what the tool would make, but made by someone else.
    Used,
    Foreign,
}

/// What the tool's `config.toml` is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Config {
    /// As the tool writes it now.
    Current,
    Missing,
    /// As the tool wrote it before, such as for a sidecar that moved.
    Stale,
    /// What someone else wrote, or no regular file.
    Changed,
}

/// The tool's `.codex/`, held open: what is asked of it stays about the
/// directory that was found to be the tool's, whatever the path leads to by
/// then. Each call looks again.
#[derive(Debug)]
pub struct Ours {
    dir: Dir,
    want: String,
    /// The digests of what the tool may have written before.
    earlier: Vec<String>,
}

impl Ours {
    /// The names in the directory other than that of `config.toml`, in
    /// order.
    pub fn extra(&self) -> io::Result<Vec<String>> {
        let mut names = self.dir.names()?;
        names.retain(|name| name != CONFIG.as_str());
        Ok(names)
    }

    pub fn config(&self) -> io::Result<Config> {
        Ok(match self.dir.read(CONFIG)? {
            Found::Missing => Config::Missing,
            Found::File(data) if data == self.want.as_bytes() => Config::Current,
            Found::File(data) if self.earlier.contains(&sha256(&data)) => Config::Stale,
            Found::File(_) | Found::Other => Config::Changed,
        })
    }
}

/// The tool's `config.toml` for the sidecar at `store`. The Python version
/// compares it byte for byte.
pub fn config(store: &str) -> String {
    // A JSON string is a valid TOML basic string.
    let root = Value::from(store);
    format!("[sandbox_workspace_write]\nwritable_roots = [{root}]\n")
}

/// What is there in the worktree at `top`, for the sidecar at `store`.
/// `item` is what the worktree's record says of [`NAME`]. `previous` is the
/// sidecar that the clone was linked to before, if another: the tool may
/// have written for that one, and have been cut off before it recorded so.
///
/// A directory that cannot be read is an error, which says nothing about
/// whose it is.
pub fn inspect(
    top: &str,
    standing: Standing,
    item: Option<&Entry>,
    store: &str,
    previous: Option<&str>,
) -> io::Result<State> {
    match standing {
        Standing::Tracked => return Ok(State::Tracked),
        Standing::Blocked => return Ok(State::NotADirectory),
        Standing::Shown => return Ok(State::Shown),
        Standing::Ignored => {}
    }
    let dir = match Dir::open(&join(top, NAME)) {
        Ok(dir) => dir,
        Err(e) => {
            return match Errno::from_io_error(&e) {
                Some(Errno::NOENT) => Ok(State::Absent),
                Some(Errno::LOOP | Errno::NOTDIR) => Ok(State::NotADirectory),
                _ => Err(e),
            };
        }
    };
    let want = config(store);
    let previous = previous.filter(|previous| *previous != store).map(config);
    let names = dir.names()?;
    let alone = if names == [CONFIG.as_str()] {
        dir.read(CONFIG)?
    } else {
        Found::Missing
    };
    let holds_only =
        |content: &str| matches!(&alone, Found::File(data) if data == content.as_bytes());
    let ours = match item {
        None => false,
        Some(item) if is_pending(item) => {
            names.is_empty() || holds_only(&want) || previous.as_deref().is_some_and(holds_only)
        }
        Some(item) => fingerprint_matches(&fstat(&dir)?, item),
    };
    if !ours {
        return Ok(if holds_only(&want) {
            State::Used
        } else {
            State::Foreign
        });
    }
    let recorded = item.and_then(|item| item.get("sha256")?.as_str());
    let mut earlier: Vec<String> = recorded.map(str::to_owned).into_iter().collect();
    earlier.extend(previous.map(|previous| sha256(previous.as_bytes())));
    Ok(State::Ours(Ours { dir, want, earlier }))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::base::json::Map;
    use crate::base::testdir::TestDir;
    use crate::ownership::fingerprint;

    const STORE: &str = "/s";
    const OLD: &str = "/old";

    /// A worktree whose `.codex/config.toml` is `content`, if any.
    fn holding(content: Option<&str>) -> TestDir {
        let dir = TestDir::new();
        fs::create_dir(dir.at(NAME)).unwrap();
        if let Some(content) = content {
            fs::write(dir.at(".codex/config.toml"), content).unwrap();
        }
        dir
    }

    /// The record of the `.codex/` that is there now, as holding `content`.
    fn done(dir: &TestDir, content: &str) -> Entry {
        let mut item = fingerprint(&fstat(&Dir::open(&dir.at(NAME)).unwrap()).unwrap());
        item.insert("state".to_owned(), "done".into());
        item.insert("sha256".to_owned(), sha256(content.as_bytes()).into());
        item
    }

    fn pending() -> Entry {
        Map::from_iter([("state".to_owned(), "pending".into())])
    }

    fn look(dir: &TestDir, item: Option<&Entry>, previous: Option<&str>) -> State {
        inspect(dir.path(), Standing::Ignored, item, STORE, previous).unwrap()
    }

    fn ours(dir: &TestDir, item: &Entry, previous: Option<&str>) -> Ours {
        match look(dir, Some(item), previous) {
            State::Ours(ours) => ours,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_config_names_the_sidecar_as_toml() {
        for store in ["/s", "/a \"b\"\\c", "/d\u{e9}\t"] {
            let table = crate::base::toml::parse(&config(store)).unwrap();
            let roots = &table["sandbox_workspace_write"]["writable_roots"];
            assert_eq!(roots.as_array().unwrap()[0].as_str(), Some(store));
        }
        // What the Python version writes, and compares byte for byte.
        assert_eq!(
            config("/a \"b\"/d\u{e9}"),
            "[sandbox_workspace_write]\nwritable_roots = [\"/a \\\"b\\\"/d\u{e9}\"]\n"
        );
    }

    #[test]
    fn nothing_is_looked_at_where_the_tool_may_not_write() {
        let dir = holding(Some(&config(STORE)));
        let item = done(&dir, &config(STORE));
        let at = |standing| inspect(dir.path(), standing, Some(&item), STORE, None).unwrap();
        assert!(matches!(at(Standing::Tracked), State::Tracked));
        assert!(matches!(at(Standing::Blocked), State::NotADirectory));
        assert!(matches!(at(Standing::Shown), State::Shown));
    }

    #[test]
    fn what_is_no_directory_is_not_gone_through() {
        let dir = TestDir::new();
        let elsewhere = holding(None);
        assert!(matches!(look(&dir, Some(&pending()), None), State::Absent));
        // As when it appears after Git was asked.
        symlink(elsewhere.at(NAME), dir.at(NAME)).unwrap();
        assert!(matches!(
            look(&dir, Some(&pending()), None),
            State::NotADirectory
        ));
        fs::remove_file(dir.at(NAME)).unwrap();
        fs::write(dir.at(NAME), "").unwrap();
        assert!(matches!(look(&dir, None, None), State::NotADirectory));
    }

    #[test]
    fn without_a_record_it_is_not_the_tools() {
        let dir = holding(Some(&config(STORE)));
        assert!(matches!(look(&dir, None, None), State::Used));
        fs::write(dir.at(".codex/extra"), "").unwrap();
        assert!(matches!(look(&dir, None, None), State::Foreign));
        for content in [None, Some("model = 'x'\n"), Some(&config(OLD))] {
            let dir = holding(content);
            assert!(matches!(look(&dir, None, Some(OLD)), State::Foreign));
        }
    }

    #[test]
    fn a_directory_made_in_place_of_the_recorded_one_is_not_the_tools() {
        let dir = holding(Some(&config(STORE)));
        let item = done(&dir, &config(STORE));
        fs::rename(dir.at(NAME), dir.at("aside")).unwrap();
        fs::create_dir(dir.at(NAME)).unwrap();
        assert!(matches!(look(&dir, Some(&item), None), State::Foreign));
        fs::write(dir.at(".codex/config.toml"), config(STORE)).unwrap();
        assert!(matches!(look(&dir, Some(&item), None), State::Used));
    }

    #[test]
    fn a_directory_that_cannot_be_read_is_an_error() {
        if rustix::process::getuid().is_root() {
            return; // Root reads it all the same.
        }
        let dir = holding(Some(&config(STORE)));
        let item = done(&dir, &config(STORE));
        fs::set_permissions(dir.at(NAME), fs::Permissions::from_mode(0o000)).unwrap();
        let found = inspect(dir.path(), Standing::Ignored, Some(&item), STORE, None);
        fs::set_permissions(dir.at(NAME), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(found.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn the_recorded_directory_tells_what_became_of_its_files() {
        let now = config(STORE);
        let dir = holding(Some(&now));
        let item = done(&dir, &now);
        let path = dir.at(".codex/config.toml");
        let found = ours(&dir, &item, Some(OLD));
        assert_eq!(found.config().unwrap(), Config::Current);
        assert!(found.extra().unwrap().is_empty());

        fs::write(&path, config(OLD)).unwrap();
        assert_eq!(found.config().unwrap(), Config::Stale);
        // Written by the tool only if it was for the sidecar linked before.
        let unlinked = ours(&dir, &item, None).config().unwrap();
        assert_eq!(unlinked, Config::Changed);
        let recorded = ours(&dir, &done(&dir, &config(OLD)), None);
        assert_eq!(recorded.config().unwrap(), Config::Stale);

        fs::write(&path, now.clone() + "x").unwrap();
        assert_eq!(found.config().unwrap(), Config::Changed);
        fs::remove_file(&path).unwrap();
        assert_eq!(found.config().unwrap(), Config::Missing);
        // With the right content elsewhere, still not the tool's file.
        fs::write(dir.at("real"), &now).unwrap();
        symlink(dir.at("real"), &path).unwrap();
        assert_eq!(found.config().unwrap(), Config::Changed);

        fs::create_dir(dir.at(".codex/rules")).unwrap();
        fs::write(dir.at(".codex/a.toml"), "").unwrap();
        assert_eq!(found.extra().unwrap(), ["a.toml", "rules"]);
    }

    #[test]
    fn a_pending_record_takes_only_what_the_cut_off_call_may_have_left() {
        let empty = holding(None);
        let before = ours(&empty, &pending(), None);
        assert_eq!(before.config().unwrap(), Config::Missing);
        let written = holding(Some(&config(STORE)));
        let before = ours(&written, &pending(), None);
        assert_eq!(before.config().unwrap(), Config::Current);
        let old = holding(Some(&config(OLD)));
        let before = ours(&old, &pending(), Some(OLD));
        assert_eq!(before.config().unwrap(), Config::Stale);
        assert!(matches!(look(&old, Some(&pending()), None), State::Foreign));
        for extra in [None, Some(&config(STORE)), Some(&config(OLD))] {
            let dir = holding(extra.map(String::as_str));
            fs::write(dir.at(".codex/mine"), "").unwrap();
            let found = look(&dir, Some(&pending()), Some(OLD));
            assert!(matches!(found, State::Foreign), "{extra:?}");
        }
    }
}

//! `.codex/` at the worktree's root, which holds only the `config.toml` that
//! lets Codex write to the sidecar. Codex loads everything in that
//! directory, so the tool owns it whole or not at all. See "Keeping
//! `.codex/` the tool's own" in docs/design.md.

use std::fs;
use std::io;

use super::aside::Aside;
use super::{Error, not_made};
use crate::base::digest::sha256;
use crate::base::json::Value;
use crate::base::posix_path::join;
use crate::fsx::{Component, Dir, FileType, Found, fstat, path_kind, read_regular};
use crate::ownership::{
    Entry, Records, entry, fingerprint, fingerprint_matches, has_fingerprint, is_pending, text,
};

/// The directory in the worktree, as Git is asked about it.
pub const PATH: &str = ".codex/";
/// The directory's name, under which the record lists it.
pub const NAME: &str = ".codex";
pub const CONFIG: Component = Component::of("config.toml");
/// The file in the worktree, as Git is asked about it.
pub const CONFIG_PATH: &str = ".codex/config.toml";

/// What is at the path, whatever Git makes of it: whether the tool may write
/// there is its [`Standing`](super::standing::Standing).
#[derive(Debug)]
pub enum State {
    Absent,
    /// A symlink or a file.
    NotADirectory,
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

    /// Moves `name` out of the directory, and returns its new path.
    pub fn move_aside(&self, name: &str, aside: &Aside) -> io::Result<String> {
        let name = Component::new(name).ok_or(io::ErrorKind::InvalidFilename)?;
        aside.take(&self.dir, name)
    }

    /// Removes `config.toml`.
    pub fn remove_config(&self) -> io::Result<()> {
        self.dir.unlink(CONFIG)
    }

    /// Writes `config.toml` where there is none, or one that the tool wrote
    /// before. Any other stays, also one made just now.
    pub fn write(&self) -> io::Result<()> {
        match self.config()? {
            Config::Current => return Ok(()),
            Config::Missing => {}
            Config::Stale => self.dir.unlink(CONFIG)?,
            Config::Changed => return Err(not_made(io::ErrorKind::AlreadyExists.into())),
        }
        self.dir
            .create(CONFIG, self.want.as_bytes())
            .map_err(not_made)
    }

    /// Records the directory as the tool's, with the `config.toml` that it
    /// writes there now, in the record of the worktree with `git_dir`.
    pub fn record_done(&self, git_dir: &str, records: &mut Records) -> Result<(), Error> {
        let done = self.done()?;
        records.change_worktree(git_dir, |record| record.put_item(NAME, done))?;
        Ok(())
    }

    /// What the record says of the directory, with the `config.toml` that
    /// the tool writes there now.
    pub fn done(&self) -> io::Result<Entry> {
        let mut item = fingerprint(&fstat(&self.dir)?);
        item.extend(entry([
            ("kind", "codex".into()),
            ("state", "done".into()),
            ("sha256", sha256(self.want.as_bytes()).into()),
        ]));
        Ok(item)
    }
}

/// Makes the directory with its `config.toml` in the worktree at `top`, with
/// the Git directory `git_dir`, where [`inspect`] found nothing. The caller
/// has asked Git about the path just before.
///
/// The record says what is about to be made first, and which directory it is
/// as soon as it is there, so that a call cut off midway leaves nothing that
/// is not known as the tool's, a part of the file included. It stays pending
/// until the file is there, so that a hook completes it only where Claude
/// Code may not edit it (see "Worktree self-repair" in docs/design.md).
pub fn create(top: &str, git_dir: &str, store: &str, records: &mut Records) -> Result<(), Error> {
    let path = join(top, NAME);
    let pending = entry([("kind", "codex".into()), ("state", "pending".into())]);
    records.change_worktree(git_dir, |record| record.put_item(NAME, pending.clone()))?;
    if let Err(e) = fs::create_dir(&path) {
        records.change_worktree(git_dir, |record| record.drop_item(NAME))?;
        return Err(not_made(e).into());
    }
    let made = Ours {
        dir: Dir::open(&path)?,
        want: config(store),
        earlier: Vec::new(),
    };
    let mut found = fingerprint(&fstat(&made.dir)?);
    found.extend(pending);
    records.change_worktree(git_dir, |record| record.put_item(NAME, found))?;
    made.write()?;
    made.record_done(git_dir, records)
}

/// The tool's `config.toml` for the sidecar at `store`. The Python version
/// compares it byte for byte.
pub fn config(store: &str) -> String {
    // A JSON string is a valid TOML basic string.
    let root = Value::from(store);
    format!("[sandbox_workspace_write]\nwritable_roots = [{root}]\n")
}

/// Whether the `config.toml` in the worktree at `top` is what the tool writes
/// for the sidecar at `store`, whoever made it.
pub fn is_config(top: &str, store: &str) -> io::Result<bool> {
    let found = read_regular(top, CONFIG_PATH)?;
    Ok(matches!(found, Found::File(data) if data == config(store).as_bytes()))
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
    item: Option<&Entry>,
    store: &str,
    previous: Option<&str>,
) -> io::Result<State> {
    let path = join(top, NAME);
    match path_kind(&path)? {
        None => return Ok(State::Absent),
        Some(FileType::Directory) => {}
        Some(_) => return Ok(State::NotADirectory),
    }
    let dir = Dir::open(&path)?;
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
        // Cut off before it recorded which directory it is: whatever that
        // call may have left. Once it has, the directory says.
        Some(item) if is_pending(item) && !has_fingerprint(item) => {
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
    let recorded = item.and_then(|item| text(item, "sha256"));
    let mut earlier: Vec<String> = recorded.map(str::to_owned).into_iter().collect();
    earlier.extend(previous.map(|previous| sha256(previous.as_bytes())));
    Ok(State::Ours(Ours { dir, want, earlier }))
}

/// Whether the tool's `.codex/` in the worktree at `top`, which `item`
/// records, holds anything but what the tool last wrote there, or, given the
/// sidecar `store` that the link names, what it would write for that one.
/// Starts no Git, so that it can be asked after every tool call.
pub fn drifted(top: &str, item: &Entry, store: Option<&str>) -> bool {
    let recorded = text(item, "sha256");
    if store.is_some_and(|store| recorded != Some(&sha256(config(store).as_bytes()))) {
        return true; // written for another sidecar, as by a relink cut off
    }
    if is_pending(item) {
        return true;
    }
    let held = || -> io::Result<bool> {
        let dir = Dir::open(&join(top, NAME))?;
        if !fingerprint_matches(&fstat(&dir)?, item) || dir.names()? != [CONFIG.as_str()] {
            return Ok(false);
        }
        let found = dir.read(CONFIG)?;
        Ok(matches!(found, Found::File(data) if Some(sha256(&data).as_str()) == recorded))
    };
    !held().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::base::json::Map;
    use crate::base::testdir::{TestDir, names};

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
    /// What the record says of which directory `.codex` in `dir` is.
    fn directory_fingerprint(dir: &TestDir) -> Entry {
        fingerprint(&fstat(&Dir::open(&dir.at(NAME)).unwrap()).unwrap())
    }

    fn done(dir: &TestDir, content: &str) -> Entry {
        let mut item = directory_fingerprint(dir);
        item.insert("state".to_owned(), "done".into());
        item.insert("sha256".to_owned(), sha256(content.as_bytes()).into());
        item
    }

    fn pending() -> Entry {
        Map::from_iter([("state".to_owned(), "pending".into())])
    }

    fn look(dir: &TestDir, item: Option<&Entry>, previous: Option<&str>) -> State {
        inspect(dir.path(), item, STORE, previous).unwrap()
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
    fn what_is_no_directory_is_not_gone_through() {
        let dir = TestDir::new();
        let elsewhere = holding(None);
        assert!(matches!(look(&dir, Some(&pending()), None), State::Absent));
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
        let found = inspect(dir.path(), Some(&item), STORE, None);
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
    fn the_directory_is_made_with_its_file_and_recorded() {
        let dir = TestDir::new();
        let mut records = Records::load(dir.path(), [dir.path()]).unwrap();
        create(dir.path(), dir.path(), STORE, &mut records).unwrap();
        assert_eq!(names(&dir.at(NAME)), [CONFIG.as_str()]);
        let item = records.common().item(NAME).unwrap();
        assert!(!is_pending(item));
        let found = ours(&dir, item, None);
        assert_eq!(found.config().unwrap(), Config::Current);
        assert_eq!(
            text(item, "sha256"),
            Some(&*sha256(config(STORE).as_bytes()))
        );
    }

    #[test]
    fn a_directory_someone_made_meanwhile_stays_and_is_not_recorded() {
        let dir = holding(None);
        let mut records = Records::load(dir.path(), [dir.path()]).unwrap();
        let failed = create(dir.path(), dir.path(), STORE, &mut records);
        assert!(matches!(failed, Err(Error::Item(_))), "{failed:?}");
        assert!(names(&dir.at(NAME)).is_empty());
        assert_eq!(records.common().item(NAME), None);
    }

    #[test]
    fn only_what_the_tool_wrote_is_written_over() {
        let dir = holding(Some(&config(OLD)));
        let path = dir.at(CONFIG_PATH);
        let item = done(&dir, &config(OLD));
        let found = ours(&dir, &item, None);
        found.write().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), config(STORE));
        fs::write(&path, "mine").unwrap();
        assert!(found.write().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"mine");
        fs::remove_file(&path).unwrap();
        symlink(dir.at("elsewhere"), &path).unwrap();
        assert!(found.write().is_err());
        assert_eq!(names(dir.path()), [NAME]);
        // What the path leads to by now is not written to either.
        fs::remove_file(&path).unwrap();
        fs::rename(dir.at(NAME), dir.at("aside")).unwrap();
        fs::create_dir(dir.at(NAME)).unwrap();
        found.write().unwrap();
        assert!(names(&dir.at(NAME)).is_empty());
        assert_eq!(names(&dir.at("aside")), [CONFIG.as_str()]);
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

    #[test]
    fn a_pending_record_of_the_directory_takes_a_file_written_in_part() {
        let part = holding(Some("[sandbox_wo"));
        assert!(matches!(
            look(&part, Some(&pending()), None),
            State::Foreign
        ));
        let mut item = directory_fingerprint(&part);
        item.extend(pending());
        let found = ours(&part, &item, None);
        assert_eq!(found.config().unwrap(), Config::Changed);
        // Another directory in its place is not the tool's, empty or not.
        assert!(matches!(
            look(&holding(None), Some(&item), None),
            State::Foreign
        ));
        let same = holding(Some(&config(STORE)));
        assert!(matches!(look(&same, Some(&item), None), State::Used));
    }
}

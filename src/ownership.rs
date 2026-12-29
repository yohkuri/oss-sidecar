//! The ownership records, in which the tool keeps what it created in a
//! clone, and the lock that every change of them is made under.
//!
//! Each worktree has a record in its Git directory of what the tool made
//! there. The one in the common Git directory also has the sidecar that the
//! last `link` verified. A record left with nothing to keep is deleted. See
//! "Ownership" in docs/design.md.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::base::json::Value;
use crate::base::posix_path::{dirname, isabs, join};
use crate::fsx::{self, Dir};
use crate::prelude::RECORD_PATH;

/// The version of the records that this one reads and writes.
const VERSION: u64 = 2;

/// The lock's file, under the common Git directory. It is never deleted, so
/// that two processes cannot lock different files.
const LOCK_PATH: &str = "oss-sidecar/lock";
/// Where the last run of `before-stop` is recorded, under the Git directory
/// of the worktree that it checked.
pub const CHECK_PATH: &str = "oss-sidecar/before-stop.json";

/// A record that cannot be read or written, or a lock that cannot be taken.
#[derive(Debug)]
pub struct Error(String);

impl Error {
    fn new(path: &str, why: impl fmt::Display) -> Error {
        Error(format!("{path}: {why}"))
    }

    /// Of a record that holds what the tool does not write, with the way out.
    fn broken(path: &str, why: impl fmt::Display) -> Error {
        let name = crate::NAME;
        Error(format!(
            "{path}: {why}; to start over, move this file away and run {name} link: it then takes \
             what the tool made in that worktree for yours, so a later {name} unlink leaves that \
             for you to remove: GEMINI.md, .codex/, and the sidecar and Edit(/.codex/**) in \
             .claude/settings.local.json"
        ))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// What a record holds: what the tool made in its worktree and, in the common
/// one, the sidecars.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)] // one that has more is no record of the tool's
pub struct Record {
    version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gemini: Option<Gemini>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex: Option<Codex>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>,
    /// Whether something there, though not the tool's, leads to the sidecar or
    /// may do so, and so needs hiding, as an `unlink` that is not over left it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unsettled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    store: Option<String>,
    /// The sidecars that the clone was linked to before, since a `link` that
    /// could not write an item left their paths in it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    earlier: Vec<String>,
    /// The patterns in the tool's block in `info/exclude` that it put there.
    /// None where there is no block, or one of a record that was lost: nothing
    /// says all that it hides then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude: Option<BTreeSet<String>>,
}

/// The tool's `GEMINI.md`, or the one that a call was about to make.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gemini {
    pub target: String,
    /// Where the symlink points that this one takes the place of, until that
    /// is done.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
}

/// The tool's `.codex/`, or the one that a call was about to make.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Codex {
    /// Which directory it is, once that is there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<Fingerprint>,
    /// The digest of its `config.toml`, once that is written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// What tells a directory from another made later in its place. Not the
/// device's number, which changes when a volume is mounted again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    ino: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    made: Option<Duration>,
}

impl Fingerprint {
    pub fn of(directory: &Dir) -> io::Result<Fingerprint> {
        Ok(Fingerprint {
            ino: directory.metadata()?.ino(),
            made: directory.made(),
        })
    }
}

/// The tool's entries in the worktree's `settings.local.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// By the list they are in.
    pub added: BTreeMap<String, Vec<String>>,
    /// Whether the tool made the file.
    pub created: bool,
}

impl Record {
    fn empty() -> Record {
        Record {
            version: VERSION,
            gemini: None,
            codex: None,
            settings: None,
            unsettled: false,
            store: None,
            earlier: Vec::new(),
            exclude: None,
        }
    }

    /// The record in `git_dir`, empty when there is none.
    pub(crate) fn load(git_dir: &str) -> Result<Record, Error> {
        let path = join(git_dir, RECORD_PATH);
        let Some(data) = fsx::read_file(&path).map_err(|e| Error::new(&path, e))? else {
            return Ok(Record::empty());
        };
        let broken = |e: serde_json::Error| Error::broken(&path, e);
        let data: Value = serde_json::from_slice(&data).map_err(broken)?;
        // First, since another version may have another shape.
        match data["version"].as_u64() {
            Some(VERSION) => {
                let mut record: Record = serde_json::from_value(data).map_err(broken)?;
                record.earlier.retain(|store| may_be_store(store));
                Ok(record)
            }
            Some(newer) if newer > VERSION => {
                let name = crate::NAME;
                let why = format!(
                    "record version {newer} is newer than this tool supports; upgrade {name}"
                );
                Err(Error::new(&path, why))
            }
            _ => {
                let why = format!("not an ownership record of version {VERSION}");
                Err(Error::broken(&path, why))
            }
        }
    }

    /// Writes the record to `git_dir`, or deletes it when nothing is left in
    /// it.
    fn save(&self, git_dir: &str) -> Result<(), Error> {
        let path = join(git_dir, RECORD_PATH);
        let saved = if self.is_empty() {
            match fs::remove_file(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                removed => removed,
            }
        } else {
            // Not create_dir_all: the Git directory of a worktree that was
            // removed meanwhile is not made again.
            fsx::make_dir(dirname(&path)).and_then(|_| {
                let text = serde_json::to_string_pretty(self)? + "\n";
                fsx::replace_file(&path, text.as_bytes())
            })
        };
        saved.map_err(|e| Error::new(&path, e))
    }

    /// Changes the record and saves it, unless the change leaves it as it
    /// was. When it cannot be saved, it stays as it was, so that no later
    /// save writes the change after all.
    fn change(&mut self, git_dir: &str, change: impl FnOnce(&mut Record)) -> Result<(), Error> {
        let mut changed = self.clone();
        change(&mut changed);
        if changed == *self {
            return Ok(());
        }
        changed.save(git_dir)?;
        *self = changed;
        Ok(())
    }

    /// Whether nothing of the tool's is left, nor a sidecar that what is
    /// left in another worktree may name.
    pub fn is_empty(&self) -> bool {
        *self == Record::empty()
    }

    /// Whether anything of the tool's is in the worktree, or may be.
    pub fn has_items(&self) -> bool {
        self.gemini.is_some() || self.codex.is_some() || self.settings.is_some() || self.unsettled
    }

    /// The real path of the sidecar that the last `link` verified.
    pub fn store(&self) -> Option<&str> {
        self.store.as_deref()
    }

    /// The real paths of the sidecars that the clone was linked to before,
    /// which what was left then may still name.
    pub fn earlier(&self) -> &[String] {
        &self.earlier
    }

    /// The real paths of the sidecar, if any, and of those before it: what
    /// the tool made names one of them.
    pub fn stores(&self) -> impl Iterator<Item = &str> {
        self.store.iter().chain(&self.earlier).map(String::as_str)
    }

    /// Names the sidecar that a `link` verified. The one it takes the place
    /// of stays as an earlier one.
    pub fn set_store(&mut self, store: &str) {
        let previous = self.store.replace(store.to_owned());
        self.earlier
            .retain(|path| path != store && previous.as_ref() != Some(path));
        self.earlier.extend(previous.filter(|path| path != store));
    }

    /// Lists `store` among the earlier sidecars while a `link` writes for
    /// it, so that one cut off midway leaves its path known even after the
    /// sidecar moves on; [`Record::set_store`] takes it out again.
    pub fn plan_store(&mut self, store: &str) {
        if may_be_store(store) && !self.stores().any(|path| path == store) {
            self.earlier.push(store.to_owned());
        }
    }

    /// Forgets the sidecar, the earlier ones and the patterns.
    fn close(&mut self) {
        self.exclude = None;
        self.store = None;
        self.earlier.clear();
    }
}

/// Whether `path` may be a sidecar's: an absolute path, and not the root. The
/// root, or an empty value in the Git config, would be found in nearly every
/// file.
fn may_be_store(path: &str) -> bool {
    isabs(path) && !path.trim_matches('/').is_empty()
}

/// The records of a clone: the one in its common Git directory, and those of
/// its worktrees. The main worktree's is the common one, held once, so that
/// saving what was changed for the one keeps what was changed for the other.
#[derive(Debug)]
pub struct Records {
    common_dir: String,
    common: Record,
    /// By Git directory; None where the record is the common one.
    worktrees: BTreeMap<String, Option<Record>>,
}

impl Records {
    /// Reads the records of the worktrees with these Git directories, all of
    /// them before anything is changed.
    pub fn load<'a>(
        common_dir: &str,
        git_dirs: impl IntoIterator<Item = &'a str>,
    ) -> Result<Records, Error> {
        let common = Record::load(common_dir)?;
        let mut worktrees = BTreeMap::new();
        for git_dir in git_dirs {
            let shared = fsx::same_path(git_dir, common_dir).map_err(|e| Error::new(git_dir, e))?;
            let record = (!shared).then(|| Record::load(git_dir)).transpose()?;
            worktrees.insert(git_dir.to_owned(), record);
        }
        Ok(Records {
            common_dir: common_dir.to_owned(),
            common,
            worktrees,
        })
    }

    pub fn common(&self) -> &Record {
        &self.common
    }

    /// Changes the common record and writes it.
    pub fn change_common(&mut self, change: impl FnOnce(&mut Record)) -> Result<(), Error> {
        self.common.change(&self.common_dir, change)
    }

    /// The Git directories whose records were loaded, in order.
    pub fn git_dirs(&self) -> impl Iterator<Item = &str> {
        self.worktrees.keys().map(String::as_str)
    }

    /// Whether no record loaded has anything of the tool's left, nor names a
    /// sidecar.
    pub fn is_empty(&self) -> bool {
        self.common.is_empty() && self.worktrees.values().flatten().all(Record::is_empty)
    }

    /// Forgets the sidecar and the earlier ones, once no record lists
    /// anything of the tool's. Until then what is left may name them, so the
    /// guard looks for their paths. Only `unlink` loads the records of every
    /// worktree, as this needs.
    pub fn close(&mut self) -> Result<(), Error> {
        let mut worktrees = self.worktrees.values().flatten();
        if self.common.has_items() || worktrees.any(Record::has_items) {
            return Ok(());
        }
        self.change_common(Record::close)
    }

    /// The record of the worktree with this Git directory, one of those
    /// loaded.
    pub fn worktree(&self, git_dir: &str) -> &Record {
        self.worktrees[git_dir].as_ref().unwrap_or(&self.common)
    }

    /// Changes the record of that worktree and writes it.
    pub fn change_worktree(
        &mut self,
        git_dir: &str,
        change: impl FnOnce(&mut Record),
    ) -> Result<(), Error> {
        let record = self.worktrees.get_mut(git_dir);
        match record.expect("a worktree whose record was loaded") {
            Some(record) => record.change(git_dir, change),
            None => self.change_common(change),
        }
    }
}

/// The clone's lock, held until it is dropped. What was read before it was
/// taken may have changed since.
#[derive(Debug)]
#[must_use = "the lock is given up as soon as this is dropped"]
pub struct Lock {
    _file: File,
}

/// Takes the lock of the clone with this common Git directory, waiting for
/// as long as another process holds it.
pub fn lock(common_dir: &str) -> Result<Lock, Error> {
    let path = join(common_dir, LOCK_PATH);
    let file = open_lock(&path)?;
    fsx::lock_exclusive(&file).map_err(|e| Error::new(&path, e))?;
    Ok(Lock { _file: file })
}

/// Takes the lock as [`lock`] does, or gives up, with None, when it is still
/// taken after `wait`.
pub fn lock_within(common_dir: &str, wait: Duration) -> Result<Option<Lock>, Error> {
    let path = join(common_dir, LOCK_PATH);
    let file = open_lock(&path)?;
    let taken = fsx::lock_exclusive_within(&file, Some(wait)).map_err(|e| Error::new(&path, e))?;
    Ok(taken.then_some(Lock { _file: file }))
}

fn open_lock(path: &str) -> Result<File, Error> {
    fsx::make_dir(dirname(path))
        .and_then(|_| {
            let mut options = File::options();
            options.write(true).create(true).truncate(false).open(path)
        })
        .map_err(|e| Error::new(path, e))
}

/// The Git directories of a clone that may hold a record: the common one,
/// `common_dir`, then that of each linked worktree in order, also one whose
/// worktree is gone.
pub fn git_dirs(common_dir: &str) -> io::Result<Vec<String>> {
    let mut git_dirs = vec![common_dir.to_owned()];
    let base = join(common_dir, "worktrees");
    let entries = match fs::read_dir(&base) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(git_dirs),
        entries => entries.map_err(|e| io::Error::new(e.kind(), format!("{base}: {e}")))?,
    };
    for entry in entries {
        let path = entry?.path();
        // Not one beside them, such as a .DS_Store, nor a symlink that leads
        // nowhere.
        match fs::metadata(&path) {
            Ok(found) if found.is_dir() => {}
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            Ok(_) | Err(_) => continue,
        }
        // One whose name is not UTF-8 would go unseen.
        let Some(path) = path.to_str() else {
            let why = format!("{base}: a worktree whose name is not UTF-8");
            return Err(io::Error::new(io::ErrorKind::InvalidData, why));
        };
        git_dirs.push(path.to_owned());
    }
    git_dirs[1..].sort();
    Ok(git_dirs)
}

/// Whether any worktree of the clone has a record, also one that cannot be
/// read.
pub fn any(common_dir: &str) -> io::Result<bool> {
    for git_dir in git_dirs(common_dir)? {
        // Not `exists`, which is false for a symlink that leads nowhere.
        match fs::symlink_metadata(join(&git_dir, RECORD_PATH)) {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;

    use serde_json::json;

    use super::*;
    use crate::base::testdir::TestDir;

    const STORE: &str = r#"{"version": 2, "codex": {}, "store": "/s/foo-local"}"#;

    fn git_dir(record: &str) -> TestDir {
        let dir = TestDir::new();
        fs::create_dir(dir.at("oss-sidecar")).unwrap();
        fs::write(dir.at(RECORD_PATH), record).unwrap();
        dir
    }

    fn load(dir: &TestDir) -> Record {
        Record::load(dir.path()).unwrap()
    }

    fn gemini(target: &str) -> Option<Gemini> {
        let (target, previous) = (target.to_owned(), None);
        Some(Gemini { target, previous })
    }

    #[test]
    fn a_record_reads_as_it_was_written() {
        let dir = TestDir::new();
        assert!(load(&dir).is_empty());
        fs::create_dir(dir.at(".codex")).unwrap();
        let mut record = Record::empty();
        record.set_store("/s/\u{e9}");
        record.save(dir.path()).unwrap();
        let text = fs::read_to_string(dir.at(RECORD_PATH)).unwrap();
        let written: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(written, json!({"version": 2, "store": "/s/\u{e9}"}));

        record.plan_store("/old");
        record.gemini = Some(Gemini {
            target: "/s/config.md".to_owned(),
            previous: Some("/old/config.md".to_owned()),
        });
        record.codex = Some(Codex {
            directory: Some(Fingerprint::of(&Dir::open(&dir.at(".codex")).unwrap()).unwrap()),
            sha256: Some("00".to_owned()),
        });
        record.settings = Some(Settings {
            added: BTreeMap::from([("deny".to_owned(), vec!["x".to_owned()])]),
            created: true,
        });
        record.save(dir.path()).unwrap();
        assert_eq!(load(&dir), record);
        let left = fs::read_dir(dir.at("oss-sidecar")).unwrap().count();
        assert_eq!(left, 1);
    }

    #[test]
    fn a_record_that_cannot_be_read_is_an_error() {
        let error = |record: &str| {
            let dir = git_dir(record);
            let path = format!("{}: ", dir.at(RECORD_PATH));
            let why = Record::load(dir.path()).unwrap_err().to_string();
            why.strip_prefix(&path).unwrap().to_owned()
        };
        let old = r#"{"version": 1, "items": [], "store": "/s"}"#;
        for (record, why) in [
            ("{", "EOF"),
            ("", "EOF"),
            ("[]", "not an ownership record of version 2"),
            ("{}", "not an ownership record of version 2"),
            (old, "not an ownership record of version 2"),
            (r#"{"version": 2, "store": 1}"#, "invalid type"),
            (r#"{"version": 2, "gemini": {}}"#, "missing field `target`"),
        ] {
            let found = error(record);
            assert!(found.starts_with(why), "{found}");
            assert!(
                found.contains("; to start over, move this file away and run oss-sidecar link")
            );
        }
        // One of a newer version is in order, whatever its shape.
        let newer = error(r#"{"version": 3, "store": 1}"#);
        assert!(newer.contains("upgrade") && !newer.contains("start over"));
    }

    #[test]
    fn a_record_in_any_worktree_counts() {
        let dir = TestDir::new();
        assert!(!any(dir.path()).unwrap());
        fs::create_dir_all(dir.at("worktrees/one/oss-sidecar")).unwrap();
        fs::write(dir.at("worktrees/.DS_Store"), "").unwrap();
        assert!(!any(dir.path()).unwrap());
        fs::write(dir.at("worktrees/one/oss-sidecar/owned.json"), "").unwrap();
        assert!(any(dir.path()).unwrap());
    }

    #[test]
    fn the_sidecars_linked_before_stay_until_it_is_closed() {
        let mut record = Record::empty();
        for (store, earlier) in [
            ("/a", ""),
            ("/a", ""),
            ("/b", "/a"),
            ("/c", "/a /b"),
            ("/b", "/a /c"),
        ] {
            record.plan_store(store);
            record.set_store(store);
            assert_eq!(record.store(), Some(store));
            assert_eq!(record.earlier().join(" "), earlier);
        }
        assert_eq!(record.stores().collect::<Vec<_>>(), ["/b", "/a", "/c"]);
        record.close();
        assert!(record.is_empty());
    }

    #[test]
    fn a_record_with_nothing_left_is_deleted() {
        let dir = git_dir(STORE);
        let exists = || fs::exists(dir.at(RECORD_PATH)).unwrap();
        let mut record = load(&dir);
        record.codex = None;
        record.save(dir.path()).unwrap();
        // The guard takes its names from the store until it is closed.
        assert_eq!(load(&dir).store(), Some("/s/foo-local"));
        record.close();
        record.save(dir.path()).unwrap();
        assert!(!exists());
        record.save(dir.path()).unwrap();
        assert!(load(&dir).is_empty());
    }

    #[test]
    fn a_record_out_of_reach_is_not_a_missing_one() {
        let dir = TestDir::new();
        fs::create_dir(dir.at("oss-sidecar")).unwrap();
        symlink(dir.at("gone"), dir.at(RECORD_PATH)).unwrap();
        assert!(Records::load(dir.path(), []).is_err());
        assert!(any(dir.path()).unwrap());
    }

    #[test]
    fn a_change_that_was_not_saved_is_not_saved_later() {
        let dir = git_dir(STORE);
        let mut records = Records::load(dir.path(), [dir.path()]).unwrap();
        // A directory in its place keeps the record from being written.
        fs::remove_file(dir.at(RECORD_PATH)).unwrap();
        fs::create_dir(dir.at(RECORD_PATH)).unwrap();
        let put = |record: &mut Record| record.gemini = gemini("/a");
        assert!(records.change_worktree(dir.path(), put).is_err());
        assert_eq!(records.common().gemini, None);
        fs::remove_dir(dir.at(RECORD_PATH)).unwrap();
        let put = |record: &mut Record| record.settings = Some(Settings::default());
        records.change_common(put).unwrap();
        let again = load(&dir);
        assert!(again.settings.is_some() && again.codex.is_some());
        assert_eq!(again.gemini, None);
    }

    #[test]
    fn a_change_to_what_is_there_already_writes_nothing() {
        let dir = git_dir(STORE);
        let mut records = Records::load(dir.path(), []).unwrap();
        fs::remove_file(dir.at(RECORD_PATH)).unwrap();
        let put = |record: &mut Record| record.codex = Some(Codex::default());
        records.change_common(put).unwrap();
        assert!(!fs::exists(dir.at(RECORD_PATH)).unwrap());
    }

    #[test]
    fn the_main_worktree_and_the_clone_share_one_record() {
        let common = git_dir(STORE);
        let linked = common.at("worktrees/one");
        fs::create_dir_all(&linked).unwrap();
        let main = format!("{}/.", common.path());
        let mut records = Records::load(common.path(), [main.as_str(), &linked]).unwrap();
        let put = |target| move |record: &mut Record| record.gemini = gemini(target);
        records.change_worktree(&main, put("/main")).unwrap();
        records
            .change_common(|record| record.set_store("/s"))
            .unwrap();
        let drop_codex = |record: &mut Record| record.codex = None;
        records.change_worktree(&main, drop_codex).unwrap();
        records.change_worktree(&linked, put("/linked")).unwrap();

        let again = Records::load(common.path(), [linked.as_str()]).unwrap();
        assert_eq!(again.common().store(), Some("/s"));
        assert_eq!(again.common().gemini, gemini("/main"));
        assert_eq!(again.common().codex, None);
        assert_eq!(again.worktree(&linked).gemini, gemini("/linked"));
        assert_eq!(again.worktree(&linked).codex, None);
    }

    #[test]
    fn a_record_under_a_symlinked_git_directory_is_found() {
        let common = TestDir::new();
        let elsewhere = TestDir::new();
        fs::create_dir_all(common.at("worktrees")).unwrap();
        fs::create_dir_all(elsewhere.at("oss-sidecar")).unwrap();
        symlink(elsewhere.path(), common.at("worktrees/one")).unwrap();
        symlink("nowhere", common.at("worktrees/gone")).unwrap();
        fs::write(common.at("worktrees/.DS_Store"), "").unwrap();
        let found = git_dirs(common.path()).unwrap();
        assert_eq!(
            found,
            [common.path().to_owned(), common.at("worktrees/one")]
        );
        assert!(!any(common.path()).unwrap());
        fs::write(elsewhere.at(RECORD_PATH), "{}").unwrap();
        assert!(any(common.path()).unwrap());
    }

    #[test]
    fn the_sidecars_are_forgotten_once_no_record_lists_anything() {
        // As after a first link cut off: no store, and nothing else but the
        // sidecar that the worktree's item may name.
        let common = git_dir(r#"{"version": 2, "earlier": ["/b"]}"#);
        let linked = common.at("worktrees/one");
        fs::create_dir_all(&linked).unwrap();
        let mut records = Records::load(common.path(), [linked.as_str()]).unwrap();
        let put = |record: &mut Record| record.gemini = gemini("/b/config.md");
        records.change_worktree(&linked, put).unwrap();
        records.close().unwrap();
        assert_eq!(load(&common).earlier(), ["/b"]);
        records
            .change_worktree(&linked, |record| record.gemini = None)
            .unwrap();
        records.close().unwrap();
        assert!(!fs::exists(common.at(RECORD_PATH)).unwrap());
    }

    #[test]
    fn the_git_directory_of_a_removed_worktree_is_not_made_again() {
        let dir = TestDir::new();
        let gone = dir.at("worktrees/gone");
        let mut record = Record::load(&gone).unwrap();
        record.set_store("/s");
        assert!(record.save(&gone).is_err());
        assert!(lock(&gone).is_err());
        assert!(!fs::exists(dir.at("worktrees")).unwrap());
    }

    #[test]
    fn a_fingerprint_is_of_one_directory() {
        let dir = TestDir::new();
        let made = |name: &str| {
            fs::create_dir(dir.at(name)).unwrap();
            Dir::open(&dir.at(name)).unwrap()
        };
        let (one, other) = (made("one"), made("other"));
        let of = |made: &Dir| Fingerprint::of(made).unwrap();
        assert_eq!(of(&one), of(&one));
        assert_ne!(of(&one), of(&other));
        // The file system may give the inode to the next one made.
        let later = Fingerprint {
            made: Some(Duration::new(1_765_432_109, 5)),
            ..of(&one)
        };
        assert_ne!(of(&one), later);
    }

    #[test]
    fn the_lock_is_given_up_on_after_the_wait() {
        let dir = TestDir::new();
        let held = lock(dir.path()).unwrap();
        for wait in [0, 50] {
            let wait = Duration::from_millis(wait);
            let started = Instant::now();
            assert!(lock_within(dir.path(), wait).unwrap().is_none());
            assert!(started.elapsed() >= wait);
        }
        drop(held);
        // A child that another test forks holds it too until it runs its
        // program.
        let taken = lock_within(dir.path(), Duration::from_secs(60));
        assert!(taken.unwrap().is_some());
        assert!(fs::exists(dir.at("oss-sidecar/lock")).unwrap());
    }

    #[test]
    fn a_free_lock_is_taken_without_a_wait() {
        let dir = TestDir::new();
        let taken = lock_within(dir.path(), Duration::ZERO);
        assert!(taken.unwrap().is_some());
    }

    #[test]
    fn a_waiting_lock_is_taken_once_free() {
        let dir = TestDir::new();
        let wait = Duration::from_secs(60);
        let takes: [fn(&str, Duration) -> Lock; 2] = [
            |dir, _| lock(dir).unwrap(),
            |dir, wait| lock_within(dir, wait).unwrap().unwrap(),
        ];
        for take in takes {
            let held = lock(dir.path()).unwrap();
            let (sender, receiver) = mpsc::channel();
            thread::scope(|scope| {
                scope.spawn(|| {
                    sender.send(None).unwrap();
                    sender.send(Some(take(dir.path(), wait))).unwrap();
                });
                assert!(receiver.recv().unwrap().is_none());
                assert!(receiver.recv_timeout(Duration::from_millis(50)).is_err());
                drop(held);
                let taken = receiver.recv_timeout(wait).unwrap();
                let another = lock_within(dir.path(), Duration::ZERO).unwrap();
                assert!(taken.is_some() && another.is_none());
            });
        }
    }
}

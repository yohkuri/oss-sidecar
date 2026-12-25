//! The ownership records, in which the tool keeps what it created in a
//! clone, and the lock that every change of them is made under: Python's
//! `ownership`.
//!
//! Each worktree has a record in its Git directory, which lists the items
//! the tool created there. The one in the common Git directory also has the
//! entries in shared files and the sidecar that the last `link` verified. A
//! record left with nothing to keep is deleted. See "Ownership" in
//! docs/design.md.
//!
//! A clone that the Python version linked has records of the same form.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io;
use std::time::{Duration, Instant};

use crate::base::json::{self, Map, Value};
use crate::base::posix_path::{dirname, join};
use crate::fsx::{self, Stat};
use crate::prelude::RECORD_PATH;
use crate::rt::proc::pause_until;

/// The only version of the records so far.
const VERSION: u64 = 1;

/// The lock's file, under the common Git directory. It is never deleted, so
/// that two processes cannot lock different files.
const LOCK_PATH: &str = "oss-sidecar/lock";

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
             what the tool made before for yours, so a later {name} unlink leaves that for you to \
             remove: GEMINI.md and .codex/ in each worktree, the sidecar and Edit(/.codex/**) in \
             .claude/settings.local.json, and the tool's block in .git/info/exclude"
        ))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// One thing a record lists: an item or an entry in a shared file.
pub type Entry = Map<String, Value>;

/// An entry of these fields.
pub fn entry<const N: usize>(fields: [(&str, Value); N]) -> Entry {
    let owned = |(key, value): (&str, Value)| (key.to_owned(), value);
    fields.into_iter().map(owned).collect()
}

/// The text an entry has at `key`, if any.
pub fn text<'e>(entry: &'e Entry, key: &str) -> Option<&'e str> {
    entry.get(key)?.as_str()
}

/// What a record holds. Keys this version does not know stay as they are.
#[derive(Clone, Debug, PartialEq)]
pub struct Record(Map<String, Value>);

impl Record {
    fn empty() -> Record {
        Record(Map::from_iter([
            ("version".to_owned(), VERSION.into()),
            (ITEMS.name.to_owned(), Value::Array(Vec::new())),
        ]))
    }

    /// The record in `git_dir`, empty when there is none.
    pub(crate) fn load(git_dir: &str) -> Result<Record, Error> {
        let path = join(git_dir, RECORD_PATH);
        let Some(data) = read(&path)? else {
            return Ok(Record::empty());
        };
        match shape_problem(&data) {
            Some(problem) => Err(Error::broken(&path, problem)),
            None => Ok(Record(data)),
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
                let text = serde_json::to_string_pretty(&self.0)? + "\n";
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
        !self.has_entries() && self.store().is_none() && self.list(EARLIER).is_empty()
    }

    /// Whether the record lists an item or an entry in a shared file.
    fn has_entries(&self) -> bool {
        self.items().next().is_some() || self.shared().next().is_some()
    }

    /// The real path of the sidecar that the last `link` verified.
    pub fn store(&self) -> Option<&str> {
        self.0.get("store")?.as_str()
    }

    /// The real paths of the sidecar, if any, and of those before it: what
    /// the tool made names one of them.
    pub fn stores(&self) -> impl Iterator<Item = &str> {
        let earlier = self.list(EARLIER).iter().filter_map(Value::as_str);
        self.store().into_iter().chain(earlier)
    }

    /// Names the sidecar that a `link` verified. The one it takes the place
    /// of stays as an earlier one.
    pub fn set_store(&mut self, store: &str) {
        let previous = self.0.insert("store".to_owned(), store.into());
        let mut earlier = self.list(EARLIER).to_vec();
        earlier.retain(|path| path != store && previous.as_ref() != Some(path));
        earlier.extend(previous.filter(|path| path != store));
        if earlier.is_empty() {
            self.0.shift_remove(EARLIER);
        } else {
            self.0.insert(EARLIER.to_owned(), earlier.into());
        }
    }

    /// Lists `store` among the earlier sidecars while a `link` writes for
    /// it, so that one cut off midway leaves its path known even after the
    /// sidecar moves on; [`Record::set_store`] takes it out again.
    pub fn plan_store(&mut self, store: &str) {
        let earlier = self.list_mut(EARLIER);
        if !earlier.iter().any(|path| path == store) {
            earlier.push(store.into());
        }
    }

    /// Forgets the sidecar, the earlier ones, and what was moved into them.
    fn close(&mut self) {
        self.0.shift_remove("store");
        self.0.shift_remove(EARLIER);
        self.0.shift_remove("moved");
    }

    /// Where `link` moved content it did not write, in the sidecar.
    pub fn moved(&self) -> impl Iterator<Item = &str> {
        self.list("moved").iter().filter_map(Value::as_str)
    }

    pub fn add_moved(&mut self, path: &str) {
        self.list_mut("moved").push(path.into());
    }

    /// The items the tool created in the worktree.
    pub fn items(&self) -> impl Iterator<Item = &Entry> {
        self.entries(ITEMS)
    }

    /// The item at `path`, relative to the worktree's root.
    pub fn item(&self, path: &str) -> Option<&Entry> {
        self.items().find(|item| ITEMS.names(item, path))
    }

    /// Puts `item` at `path`, in place of the one there.
    pub fn put_item(&mut self, path: &str, item: Entry) {
        self.put(ITEMS, path, item);
    }

    pub fn drop_item(&mut self, path: &str) {
        self.drop(ITEMS, path);
    }

    /// The tool's entries in files it shares with others.
    pub fn shared(&self) -> impl Iterator<Item = &Entry> {
        self.entries(SHARED)
    }

    /// The entry `id`, such as `exclude` or `settings:<Git directory>`.
    pub fn shared_entry(&self, id: &str) -> Option<&Entry> {
        self.shared().find(|entry| SHARED.names(entry, id))
    }

    /// Puts `entry` as `id`, in place of the one there.
    pub fn put_shared(&mut self, id: &str, entry: Entry) {
        self.put(SHARED, id, entry);
    }

    pub fn drop_shared(&mut self, id: &str) {
        self.drop(SHARED, id);
    }

    fn list(&self, name: &str) -> &[Value] {
        self.0
            .get(name)
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice)
    }

    fn list_mut(&mut self, name: &str) -> &mut Vec<Value> {
        self.0
            .entry(name)
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .expect("a list, as load checked")
    }

    fn entries(&self, list: List) -> impl Iterator<Item = &Entry> {
        self.list(list.name).iter().filter_map(Value::as_object)
    }

    fn put(&mut self, list: List, id: &str, mut entry: Entry) {
        entry.insert(list.key.to_owned(), id.into());
        let entry = Value::Object(entry);
        let entries = self.list_mut(list.name);
        match entries.iter_mut().find(|entry| list.holds(entry, id)) {
            Some(there) => *there = entry,
            None => entries.push(entry),
        }
    }

    fn drop(&mut self, list: List, id: &str) {
        self.list_mut(list.name)
            .retain(|entry| !list.holds(entry, id));
    }
}

/// A list of entries in a record, and the key that tells them apart.
#[derive(Clone, Copy)]
struct List {
    name: &'static str,
    key: &'static str,
}

const ITEMS: List = List {
    name: "items",
    key: "path",
};
const SHARED: List = List {
    name: "shared",
    key: "id",
};

impl List {
    fn names(self, entry: &Entry, id: &str) -> bool {
        text(entry, self.key) == Some(id)
    }

    fn holds(self, value: &Value, id: &str) -> bool {
        value.as_object().is_some_and(|entry| self.names(entry, id))
    }
}

/// The object in the record at `path`, of a version this one knows; None
/// when there is no record.
fn read(path: &str) -> Result<Option<Map<String, Value>>, Error> {
    let Some(data) = fsx::read_file(path).map_err(|e| Error::new(path, e))? else {
        return Ok(None);
    };
    let unknown = || Error::broken(path, "not an ownership record");
    let Value::Object(record) = json::loads_text(&data).map_err(|e| Error::broken(path, e))? else {
        return Err(unknown());
    };
    match record.get("version").map_or(Some(VERSION), Value::as_u64) {
        Some(VERSION) => Ok(Some(record)),
        None | Some(0) => Err(unknown()),
        Some(newer) => {
            let name = crate::NAME;
            let why =
                format!("record version {newer} is newer than this tool supports; upgrade {name}");
            Err(Error::new(path, why))
        }
    }
}

/// Where the common record keeps the sidecars that the clone was linked to
/// before, since a `link` that could not write an item left their paths in
/// it.
const EARLIER: &str = "earlier";

/// Whether `value`, where there is one, is a list whose every element is
/// `valid`.
fn list_of(value: Option<&Value>, valid: impl Fn(&Value) -> bool) -> bool {
    value.is_none_or(|list| list.as_array().is_some_and(|all| all.iter().all(valid)))
}

fn strings(value: &Value) -> bool {
    list_of(Some(value), Value::is_string)
}

/// Why a record is not one that the tool wrote, so that nothing it lists is
/// taken for the tool's.
fn shape_problem(record: &Map<String, Value>) -> Option<&'static str> {
    let texts = |entry: &Value, keys: &[&str]| {
        keys.iter()
            .all(|key| entry.get(key).is_none_or(Value::is_string))
    };
    let item = |item: &Value| {
        let keys = ["kind", "state", "target", "previous", "sha256"];
        item[ITEMS.key].is_string() && texts(item, &keys)
    };
    if !list_of(record.get(ITEMS.name), item) {
        return Some("items is not a list of entries with a path");
    }
    let shared = |entry: &Value| {
        entry[SHARED.key].is_string()
            && texts(entry, &["kind", "file", "git_dir", "rel"])
            && entry.get("patterns").is_none_or(strings)
            && entry.get("added").is_none_or(|added| {
                let added = added.as_object();
                added.is_some_and(|added| added.values().all(strings))
            })
    };
    if !list_of(record.get(SHARED.name), shared) {
        return Some("shared is not a list of entries with an id");
    }
    if !record.get("store").is_none_or(Value::is_string) {
        return Some("store is not a path");
    }
    if !record.get("moved").is_none_or(strings) {
        return Some("moved is not a list of paths");
    }
    if !record.get(EARLIER).is_none_or(strings) {
        return Some("earlier is not a list of paths");
    }
    None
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

    /// Records `planned` as the shared entry `id` before `write` changes
    /// the file, so that a call cut off in between leaves what it was to
    /// add known as the tool's. When `write` fails, having changed nothing,
    /// the entry is put back as it was, so that an entry the user makes
    /// later stays the user's. Returns what `write` did.
    pub fn plan_shared<T, E>(
        &mut self,
        id: &str,
        planned: Entry,
        write: impl FnOnce() -> Result<T, E>,
    ) -> Result<Result<T, E>, Error> {
        let before = self.common.shared_entry(id).cloned();
        self.change_common(|record| record.put_shared(id, planned))?;
        let written = write();
        if written.is_err() {
            self.change_common(|record| match before {
                Some(entry) => record.put_shared(id, entry),
                None => record.drop_shared(id),
            })?;
        }
        Ok(written)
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

    /// Forgets the sidecars, the earlier ones and what was moved into them,
    /// once no record lists anything of the tool's. Until then what is left
    /// may name them, so the guard looks for their paths. Only `unlink`
    /// loads the records of every worktree, as this needs.
    pub fn close(&mut self) -> Result<(), Error> {
        let mut worktrees = self.worktrees.values().flatten();
        if self.common.has_entries() || worktrees.any(Record::has_entries) {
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

/// Whether the call that recorded `item` was cut off before it was done, so
/// that what it was to leave may be there in part, or not at all.
pub fn is_pending(item: &Entry) -> bool {
    text(item, "state") == Some("pending")
}

/// What tells a directory from another made later in its place, to be kept
/// in its item.
pub fn fingerprint(directory: &Stat) -> Entry {
    let mut fingerprint = entry([
        ("dev", directory.dev().into()),
        ("ino", directory.ino().into()),
    ]);
    if let Some(birth) = directory.birth() {
        fingerprint.insert("birth".to_owned(), birth.into());
    }
    fingerprint
}

/// Whether `item` says which directory it was recorded for.
pub fn has_fingerprint(item: &Entry) -> bool {
    item.contains_key("ino")
}

/// Whether `item` was recorded for this very directory.
pub fn fingerprint_matches(directory: &Stat, item: &Entry) -> bool {
    fingerprint(directory)
        .iter()
        .all(|(key, value)| item.get(key) == Some(value))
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
    let taken = pause_until(Some(Instant::now() + wait), || {
        Ok(fsx::try_lock_exclusive(&file)?.then_some(()))
    });
    let taken = taken.map_err(|e| Error::new(&path, e))?;
    Ok(taken.map(|()| Lock { _file: file }))
}

fn open_lock(path: &str) -> Result<File, Error> {
    fsx::make_dir(dirname(path))
        .and_then(|_| {
            let mut options = File::options();
            options.write(true).create(true).truncate(false).open(path)
        })
        .map_err(|e| Error::new(path, e))
}

/// The sidecars of a clone, by their real paths.
#[derive(Debug, PartialEq, Eq)]
pub struct Stores {
    /// The one that the last `link` verified.
    pub current: String,
    /// Those linked before it, which what was left then may still name.
    pub earlier: Vec<String>,
}

/// The sidecars that the record in the common Git directory `common_dir`
/// names; None without a record, or when it names no current one.
pub fn stores(common_dir: &str) -> Result<Option<Stores>, Error> {
    let record = Record::load(common_dir)?;
    let earlier = record.list(EARLIER).iter().filter_map(Value::as_str);
    Ok(record.store().map(|current| Stores {
        current: current.to_owned(),
        earlier: earlier.map(str::to_owned).collect(),
    }))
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
    use std::sync::mpsc;
    use std::thread;

    use serde_json::json;

    use super::*;
    use crate::base::testdir::TestDir;

    fn read(record: &str) -> Result<Option<String>, String> {
        let dir = git_dir(record);
        let path = format!("{}: ", dir.at(RECORD_PATH));
        let stores = stores(dir.path()).map_err(|e| e.to_string().replace(&path, ""))?;
        Ok(stores.map(|stores| stores.current))
    }

    /// Why the record does not read, before the way out.
    fn broken(record: &str) -> String {
        let why = read(record).unwrap_err();
        let (why, how) = why.split_once("; to start over, ").unwrap();
        assert!(how.contains("move this file away and run oss-sidecar link"));
        why.to_owned()
    }

    #[test]
    fn the_record_names_the_sidecar() {
        let record = r#"{"items": [], "store": "/s/foo-local", "version": 1}"#;
        assert_eq!(read(record), Ok(Some("/s/foo-local".to_owned())));
        assert_eq!(read(r#"{"items": [], "version": 1}"#), Ok(None));
        assert_eq!(stores(TestDir::new().path()).unwrap(), None);
    }

    #[test]
    fn a_record_that_cannot_be_read_is_an_error() {
        for record in ["[]", r#"{"version": 0}"#, r#"{"version": "1"}"#] {
            assert_eq!(broken(record), "not an ownership record");
        }
        assert_eq!(broken(r#"{"store": 1}"#), "store is not a path");
        assert_eq!(
            broken(r#"{"store": "/s", "earlier": "/old"}"#),
            "earlier is not a list of paths"
        );
        // One of a newer version is in order.
        let newer = read(r#"{"version": 2}"#).unwrap_err();
        assert!(newer.contains("upgrade") && !newer.contains("start over"));
        for record in ["{", ""] {
            broken(record);
        }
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

    /// A record as the Python version wrote it, with a key no version knows.
    const PYTHON: &str = r#"{
  "items": [
    {
      "birth": 1765432109.8123457,
      "dev": 16777234,
      "ino": 12345678901,
      "kind": "codex",
      "path": ".codex",
      "sha256": "00",
      "state": "done"
    }
  ],
  "moved": [
    "/s/foo-local/.state/moved/\u00e9"
  ],
  "new": {
    "b": 1,
    "a": 2
  },
  "shared": [
    {
      "file": "/c/.git/info/exclude",
      "id": "exclude",
      "kind": "exclude",
      "patterns": [
        "/GEMINI.md"
      ]
    }
  ],
  "store": "/s/foo-local",
  "version": 1
}
"#;

    fn object(fields: Value) -> Entry {
        fields.as_object().unwrap().clone()
    }

    fn git_dir(record: &str) -> TestDir {
        let dir = TestDir::new();
        fs::create_dir(dir.at("oss-sidecar")).unwrap();
        fs::write(dir.at(RECORD_PATH), record).unwrap();
        dir
    }

    fn written(git_dir: &TestDir) -> Value {
        json::loads_text(&fs::read(git_dir.at(RECORD_PATH)).unwrap()).unwrap()
    }

    #[test]
    fn a_change_keeps_everything_else_in_the_record() {
        let dir = git_dir(PYTHON);
        let mut record = Record::load(dir.path()).unwrap();
        assert_eq!(record.moved().count(), 1);
        record.put_item(
            "GEMINI.md",
            object(json!({"kind": "symlink", "state": "pending"})),
        );
        record.put_item(
            "GEMINI.md",
            object(json!({"kind": "symlink", "state": "done"})),
        );
        record.put_shared("exclude", object(json!({"patterns": ["/.codex/"]})));
        record.add_moved("/s/foo-local/.state/moved/x");
        record.save(dir.path()).unwrap();

        let mut want = json::loads_text(PYTHON.as_bytes()).unwrap();
        let item = json!({"path": "GEMINI.md", "kind": "symlink", "state": "done"});
        want["items"].as_array_mut().unwrap().push(item);
        want["shared"] = json!([{"id": "exclude", "patterns": ["/.codex/"]}]);
        let moved = json!("/s/foo-local/.state/moved/x");
        want["moved"].as_array_mut().unwrap().push(moved);
        assert_eq!(written(&dir), want);
        let left = fs::read_dir(dir.at("oss-sidecar")).unwrap().count();
        assert_eq!(left, 1);
    }

    #[test]
    fn the_sidecars_linked_before_stay_until_it_is_closed() {
        let dir = git_dir(PYTHON);
        let mut record = Record::load(dir.path()).unwrap();
        for (store, earlier) in [
            ("/s/foo-local", ""),
            ("/b", "/s/foo-local"),
            ("/c", "/s/foo-local /b"),
            ("/b", "/s/foo-local /c"),
        ] {
            record.plan_store(store);
            record.set_store(store);
            record.save(dir.path()).unwrap();
            let named = stores(dir.path()).unwrap().unwrap();
            assert_eq!(
                (named.current.as_str(), &*named.earlier.join(" ")),
                (store, earlier)
            );
        }
        record.close();
        assert!(!record.0.contains_key(EARLIER));
    }

    #[test]
    fn a_record_with_nothing_left_is_deleted() {
        let dir = git_dir(PYTHON);
        let exists = || fs::exists(dir.at(RECORD_PATH)).unwrap();
        let mut record = Record::load(dir.path()).unwrap();
        record.drop_item(".codex");
        record.save(dir.path()).unwrap();
        record.drop_shared("exclude");
        record.save(dir.path()).unwrap();
        // The guard takes its names from the store until it is closed.
        let named = stores(dir.path()).unwrap().unwrap();
        assert_eq!(named.current, "/s/foo-local");
        record.close();
        assert!(record.is_empty());
        record.save(dir.path()).unwrap();
        assert!(!exists());
        record.save(dir.path()).unwrap();
        assert!(Record::load(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn an_item_an_entry_or_a_store_alone_keeps_the_record() {
        let keeps = |change: fn(&mut Record)| {
            let mut record = Record::empty();
            change(&mut record);
            !record.is_empty()
        };
        assert!(keeps(|record| record.put_item("a", Entry::new())));
        assert!(keeps(|record| record.put_shared("a", Entry::new())));
        assert!(keeps(|record| record.set_store("/s")));
        assert!(keeps(|record| record.plan_store("/s")));
        // What was moved aside is the user's, not the tool's.
        assert!(!keeps(|record| record.add_moved("/s/x")));
    }

    #[test]
    fn a_record_out_of_reach_is_not_a_missing_one() {
        let dir = TestDir::new();
        fs::create_dir(dir.at("oss-sidecar")).unwrap();
        std::os::unix::fs::symlink(dir.at("gone"), dir.at(RECORD_PATH)).unwrap();
        assert!(stores(dir.path()).is_err());
        assert!(Records::load(dir.path(), []).is_err());
        assert!(any(dir.path()).unwrap());
    }

    #[test]
    fn a_change_that_was_not_saved_is_not_saved_later() {
        let dir = git_dir(PYTHON);
        let mut records = Records::load(dir.path(), [dir.path()]).unwrap();
        // A directory in its place keeps the record from being written.
        fs::remove_file(dir.at(RECORD_PATH)).unwrap();
        fs::create_dir(dir.at(RECORD_PATH)).unwrap();
        let put =
            |path: &'static str| move |record: &mut Record| record.put_item(path, Entry::new());
        assert!(records.change_worktree(dir.path(), put("a")).is_err());
        assert!(records.common().item("a").is_none());
        fs::remove_dir(dir.at(RECORD_PATH)).unwrap();
        records.change_common(put("b")).unwrap();

        let again = Records::load(dir.path(), []).unwrap();
        let paths: Vec<_> = again.common().items().map(|item| &item["path"]).collect();
        assert_eq!(paths, [".codex", "b"]);
    }

    #[test]
    fn a_change_to_what_is_there_already_writes_nothing() {
        let dir = git_dir(PYTHON);
        let mut records = Records::load(dir.path(), []).unwrap();
        let codex = records.common().item(".codex").unwrap().clone();
        records
            .change_common(|record| record.put_item("a", Entry::new()))
            .unwrap();
        fs::remove_file(dir.at(RECORD_PATH)).unwrap();
        records
            .change_common(|record| record.put_item(".codex", codex))
            .unwrap();
        assert!(!fs::exists(dir.at(RECORD_PATH)).unwrap());
    }

    #[test]
    fn a_first_record_has_the_version_and_an_empty_list() {
        let dir = TestDir::new();
        let mut record = Record::load(dir.path()).unwrap();
        record.set_store("/s/foo-local");
        record.save(dir.path()).unwrap();
        let want = json!({"version": 1, "items": [], "store": "/s/foo-local"});
        assert_eq!(written(&dir), want);
    }

    #[test]
    fn a_record_of_another_shape_is_not_used() {
        let problem = |record: Value| {
            let dir = git_dir(&record.to_string());
            Record::load(dir.path()).unwrap_err().to_string()
        };
        for (record, why) in [
            (json!({"items": {}}), "items is not"),
            (json!({"items": [null]}), "items is not"),
            (
                json!({"items": [{"path": "a"}, {"kind": "codex"}]}),
                "items is not",
            ),
            (
                json!({"items": [{"path": "a", "target": 1}]}),
                "items is not",
            ),
            (json!({"shared": [{"kind": "exclude"}]}), "shared is not"),
            (
                json!({"shared": [{"id": "a", "patterns": [1]}]}),
                "shared is not",
            ),
            (
                json!({"shared": [{"id": "a", "added": {"deny": "x"}}]}),
                "shared is not",
            ),
            (
                json!({"shared": [{"id": "a", "added": []}]}),
                "shared is not",
            ),
            (json!({"store": 1}), "store is not"),
            (json!({"moved": [1]}), "moved is not"),
        ] {
            assert!(problem(record).contains(why), "{why}");
        }
        // Lists that hold nothing are as good as none.
        let dir = git_dir(r#"{"items": [], "shared": [], "moved": []}"#);
        assert!(Record::load(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn the_main_worktree_and_the_clone_share_one_record() {
        let common = git_dir(PYTHON);
        let linked = common.at("worktrees/one");
        fs::create_dir_all(&linked).unwrap();
        let main = format!("{}/.", common.path());
        let mut records = Records::load(common.path(), [main.as_str(), &linked]).unwrap();
        let put =
            |path: &'static str| move |record: &mut Record| record.put_item(path, Entry::new());
        records.change_worktree(&main, put("GEMINI.md")).unwrap();
        let settings = |record: &mut Record| record.put_shared("settings:x", Entry::new());
        records.change_common(settings).unwrap();
        let drop_codex = |record: &mut Record| record.drop_item(".codex");
        records.change_worktree(&main, drop_codex).unwrap();
        records.change_worktree(&linked, put("a")).unwrap();

        let again = Records::load(common.path(), [linked.as_str()]).unwrap();
        assert_eq!(again.common().store(), Some("/s/foo-local"));
        assert!(again.common().item("GEMINI.md").is_some());
        assert!(again.common().item(".codex").is_none());
        assert!(again.common().shared_entry("exclude").is_some());
        assert!(again.common().shared_entry("settings:x").is_some());
        assert_eq!(again.worktree(&linked).items().count(), 1);
        assert!(again.common().item("a").is_none());
    }

    #[test]
    fn a_record_under_a_symlinked_git_directory_is_found() {
        let common = TestDir::new();
        let elsewhere = TestDir::new();
        fs::create_dir_all(common.at("worktrees")).unwrap();
        fs::create_dir_all(elsewhere.at("oss-sidecar")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), common.at("worktrees/one")).unwrap();
        std::os::unix::fs::symlink("nowhere", common.at("worktrees/gone")).unwrap();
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
        let common = git_dir(PYTHON);
        let linked = common.at("worktrees/one");
        fs::create_dir_all(&linked).unwrap();
        let mut records = Records::load(common.path(), [linked.as_str()]).unwrap();
        records
            .change_common(|record| record.plan_store("/b"))
            .unwrap();
        records
            .change_worktree(&linked, |record| record.put_item("a", Entry::new()))
            .unwrap();
        // As after a first link cut off: no store, and nothing else but the
        // sidecar that the worktree's item may name.
        let empty = |record: &mut Record| {
            record.drop_item(".codex");
            record.drop_shared("exclude");
            record.0.shift_remove("store");
        };
        records.change_common(empty).unwrap();
        records.close().unwrap();
        let read = || Record::load(common.path()).unwrap();
        assert_eq!(read().list(EARLIER), ["/b"]);
        records
            .change_worktree(&linked, |record| record.drop_item("a"))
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
        let stat = |name: &str| {
            fs::create_dir(dir.at(name)).unwrap();
            fsx::fstat(&fsx::Dir::open(&dir.at(name)).unwrap()).unwrap()
        };
        let (one, other) = (stat("one"), stat("other"));
        let mut record = Record::empty();
        record.put_item(".codex", fingerprint(&one));
        record.save(dir.path()).unwrap();
        let record = Record::load(dir.path()).unwrap();
        let item = record.item(".codex").unwrap();
        assert!(fingerprint_matches(&one, item));
        assert!(!fingerprint_matches(&other, item));
        assert!(!fingerprint_matches(&one, &Entry::new()));
        // Elsewhere the file system may give the inode to the next one made.
        if cfg!(target_os = "macos") {
            let mut later = item.clone();
            later.insert("birth".into(), json!(1765432109.5));
            assert!(!fingerprint_matches(&one, &later));
        }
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

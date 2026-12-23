//! The tool's entries in a worktree's `.claude/settings.local.json`, which
//! Claude Code reads and writes too. Every other key and entry stays. See
//! "`settings.local.json`" in docs/design.md.
//!
//! The Python version reads and writes the same entries.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;

use crate::base::json::{self, Map, Value};
use crate::base::posix_path::{dirname, join};
use crate::fsx::{self, Component, Dir, Edit, FileType};
use crate::ownership::{Entry, Record, entry};

/// Where the file is, in the worktree.
pub const PATH: &str = ".claude/settings.local.json";
const NAME: Component = Component::of("settings.local.json");

const PERMISSIONS: &str = "permissions";
/// The lists under `permissions` that the tool has entries in.
pub const DIRECTORIES: &str = "additionalDirectories";
pub const DENY: &str = "deny";

/// The entry of [`DENY`] that keeps Claude Code from editing the `.codex/`
/// at the root of its working directory.
pub const CODEX_DENY: &str = "Edit(/.codex/**)";

/// Entries by the list they are in, as the ownership record keeps them.
pub type Entries = BTreeMap<String, Vec<String>>;

/// Whether Claude Code keeps the file with each worktree of the clone rather
/// than in the main one, whose root is `main`: where that is the home
/// directory `home`, or where its root, `.git` or `.claude` is not the
/// user's (docs; since 2.1.211).
pub fn per_worktree(main: &str, home: &str) -> io::Result<bool> {
    if fsx::same_path(main, home)? {
        return Ok(true);
    }
    let user = rustix::process::getuid().as_raw();
    for name in ["", ".git", ".claude"] {
        match fs::symlink_metadata(join(main, name)) {
            Ok(entry) if entry.uid() != user => return Ok(true),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            Ok(_) | Err(_) => {}
        }
    }
    Ok(false)
}

/// Why the settings were not read or not written.
#[derive(Debug)]
pub struct Error {
    pub kind: Kind,
    message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `.claude` is a symlink, which the tool does not go through.
    LinkedDirectory,
    /// `.claude` is something else than a directory.
    NotADirectory,
    /// The file is a symlink or no regular file.
    NotAFile,
    /// The file does not hold what Claude Code writes there.
    Invalid,
    /// Reading or writing failed, or the file kept changing.
    Failed,
}

impl Error {
    fn new(kind: Kind, path: &str, why: impl fmt::Display) -> Error {
        let message = format!("{path}: {why}");
        Error { kind, message }
    }

    fn failed(path: &str, e: io::Error) -> Error {
        Error::new(Kind::Failed, path, e)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// What to change in the file.
#[derive(Clone, Debug, Default)]
pub struct Change {
    pub add: Entries,
    pub remove: Entries,
    /// Delete the file when nothing is left in it, as one the tool made.
    pub delete_if_empty: bool,
}

impl Change {
    /// Adds the rule against editing the tool's `.codex/`.
    fn deny_codex(&mut self) {
        self.add
            .insert(DENY.to_owned(), vec![CODEX_DENY.to_owned()]);
    }

    fn adds(&self) -> bool {
        self.add.values().any(|entries| !entries.is_empty())
    }
}

/// What a change did: only what it really changed, since the entries that
/// were there already, or gone already, are not the tool's doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changed {
    /// Whether the file was there before.
    pub existed: bool,
    /// Whether `.claude` was made for it.
    pub made_directory: bool,
    pub added: Entries,
    pub removed: Entries,
    pub deleted: bool,
}

impl Changed {
    /// Whether no entry was added or removed.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

/// What the common record lists the settings of the worktree with this Git
/// directory as.
pub fn id(git_dir: &str) -> String {
    format!("settings:{git_dir}")
}

/// What the common ownership record says of the tool's entries in one
/// worktree's settings, and what it is to say once they are changed.
#[derive(Debug)]
pub struct Owned {
    entry: Entry,
    added: Entries,
}

impl Owned {
    /// What the common record `common` says of the settings of the worktree
    /// with the Git directory `git_dir`, or a new entry.
    pub fn new(common: &Record, git_dir: &str) -> Owned {
        common.shared_entry(&id(git_dir)).map_or_else(
            || Owned {
                entry: entry([
                    ("kind", "settings".into()),
                    ("git_dir", git_dir.into()),
                    ("rel", PATH.into()),
                ]),
                added: Entries::new(),
            },
            Owned::of,
        )
    }

    /// What the record `recorded` says.
    pub fn of(recorded: &Entry) -> Owned {
        let added = recorded.get("added").cloned().unwrap_or_default();
        Owned {
            entry: recorded.clone(),
            added: serde_json::from_value(added).unwrap_or_default(),
        }
    }

    /// The change that takes the tool's entries out of the file, but with
    /// `deny` the rule against editing `.codex/`.
    pub fn release(&self, deny: bool) -> Change {
        let mut remove = self.added.clone();
        if deny && let Some(denied) = remove.get_mut(DENY) {
            denied.retain(|rule| rule != CODEX_DENY);
        }
        Change {
            remove,
            delete_if_empty: self.made("created_file") && self.left(deny).is_empty(),
            ..Change::default()
        }
    }

    /// The record once the file was changed by [`Owned::release`] with
    /// `deny`, as `changed` says, or None when nothing of the tool's is left
    /// there.
    pub fn released(&self, deny: bool, changed: &Changed) -> Option<Entry> {
        let left = self.left(deny);
        if left.is_empty() || !changed.existed {
            return None;
        }
        let mut entry = self.entry.clone();
        let left = serde_json::to_value(left).expect("lists of strings");
        entry.insert("added".to_owned(), left);
        Some(entry)
    }

    /// Whether the tool made `.claude` for the file.
    pub fn made_directory(&self) -> bool {
        self.made("created_dir")
    }

    fn made(&self, key: &str) -> bool {
        self.entry.get(key).and_then(Value::as_bool) == Some(true)
    }

    /// The tool's entries that [`Owned::release`] with `deny` leaves.
    fn left(&self, deny: bool) -> Entries {
        let denied = self.added.get(DENY).into_iter().flatten();
        let owns = denied.into_iter().any(|rule| rule == CODEX_DENY);
        let mut left = Entries::new();
        if deny && owns {
            left.insert(DENY.to_owned(), vec![CODEX_DENY.to_owned()]);
        }
        left
    }

    /// The change that puts the sidecar at `store` into the settings, and
    /// with `deny` the rule against editing `.codex/`, and takes out a
    /// sidecar the tool put there before.
    pub fn change(&self, store: &str, deny: bool) -> Change {
        let mut stale = self.added.get(DIRECTORIES).cloned().unwrap_or_default();
        stale.retain(|directory| directory != store);
        let mut change = Change::default();
        change.remove.insert(DIRECTORIES.to_owned(), stale);
        change
            .add
            .insert(DIRECTORIES.to_owned(), vec![store.to_owned()]);
        if deny {
            change.deny_codex();
        }
        change
    }

    /// The record before the file at `path` is changed as `changed` says,
    /// with all the tool has added so far and is to add.
    pub fn planned(&self, path: &str, changed: &Changed) -> Entry {
        self.entry(path, changed, self.added_with(changed))
    }

    /// The record once the file at `path` was changed as `changed` says,
    /// for the sidecar at `store`, or None when nothing of the tool's is
    /// left there.
    pub fn done(&self, path: &str, changed: &Changed, store: &str) -> Option<Entry> {
        let mut added = self.added_with(changed);
        if let Some(directories) = added.get_mut(DIRECTORIES) {
            directories.retain(|directory| directory == store);
        }
        added.retain(|_, entries| !entries.is_empty());
        let keep = !added.is_empty();
        let entry = self.entry(path, changed, added);
        (keep || entry.contains_key("created_dir")).then_some(entry)
    }

    fn added_with(&self, changed: &Changed) -> Entries {
        let mut added = self.added.clone();
        for (list, entries) in &changed.added {
            let there = added.entry(list.clone()).or_default();
            there.extend(entries.iter().cloned());
            there.sort();
            there.dedup();
        }
        added
    }

    fn entry(&self, path: &str, changed: &Changed, added: Entries) -> Entry {
        let mut entry = self.entry.clone();
        entry.insert("file".to_owned(), path.into());
        if changed.made_directory {
            entry.insert("created_dir".to_owned(), true.into());
        }
        if !changed.existed && !changed.added.is_empty() {
            entry.insert("created_file".to_owned(), true.into());
        }
        let added = serde_json::to_value(added).expect("lists of strings");
        entry.insert("added".to_owned(), added);
        entry
    }
}

/// The settings file of one worktree. Each call opens the `.claude` that is
/// there then, without following a symlink, and reads and replaces the file
/// in the directory it opened: a `.claude` or a file swapped for a symlink
/// meanwhile is not followed to another file.
#[derive(Debug)]
pub struct Settings {
    path: String,
}

impl Settings {
    /// The settings of the worktree `root`, once nothing speaks against
    /// reading them. `.claude` and the file may be missing.
    pub fn open(root: &str) -> Result<Settings, Error> {
        let path = join(root, PATH);
        let settings = Settings { path };
        settings.directory()?;
        Ok(settings)
    }

    /// The path of the file.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Removes `.claude` where it is empty, as once the file that the tool
    /// made there is gone, and returns whether it did.
    pub fn remove_empty_directory(&self) -> io::Result<bool> {
        let path = dirname(&self.path);
        match fs::remove_dir(path) {
            Ok(()) => Ok(true),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::DirectoryNotEmpty
                        | io::ErrorKind::NotFound
                        | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(false)
            }
            Err(e) => Err(io::Error::new(e.kind(), format!("{path}: {e}"))),
        }
    }

    /// Whether the file holds the rule against editing the tool's
    /// `.codex/`.
    pub fn has_codex_deny(&self) -> Result<bool, Error> {
        let mut change = Change::default();
        change.deny_codex();
        Ok(self.preview(&change)?.added.is_empty())
    }

    /// What [`Settings::apply`] would do. The entries it would add are those
    /// that are missing.
    pub fn preview(&self, change: &Change) -> Result<Changed, Error> {
        let directory = self.directory()?;
        let made = directory.is_none() && change.adds();
        self.edit(directory.as_ref(), change, false, made)
    }

    /// Makes `change`, and `.claude` when there is something to add and no
    /// `.claude`.
    pub fn apply(&self, change: &Change) -> Result<Changed, Error> {
        let mut directory = self.directory()?;
        let mut made = false;
        if directory.is_none() && change.adds() {
            let path = dirname(&self.path);
            made = fsx::make_dir(path).map_err(|e| Error::failed(path, e))?;
            directory = self.directory()?;
            if directory.is_none() {
                let why = "gone as soon as it was made; nothing was written, so try again";
                return Err(Error::new(Kind::Failed, path, why));
            }
        }
        self.edit(directory.as_ref(), change, true, made)
    }

    /// Opens `.claude`, None when there is none, and checks that the file in
    /// it is one to read.
    fn directory(&self) -> Result<Option<Dir>, Error> {
        let Some(directory) = open_directory(dirname(&self.path))? else {
            return Ok(None);
        };
        match directory.stat_nofollow(NAME) {
            Ok(stat) if stat.kind() == FileType::RegularFile => Ok(Some(directory)),
            Ok(_) => {
                let why = "not a regular file; the tool does not go through it";
                Err(Error::new(Kind::NotAFile, &self.path, why))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Some(directory)),
            Err(e) => Err(Error::failed(&self.path, e)),
        }
    }

    fn edit(
        &self,
        directory: Option<&Dir>,
        change: &Change,
        write: bool,
        made_directory: bool,
    ) -> Result<Changed, Error> {
        let edit = |data: Option<&[u8]>| match merged(data, change) {
            Ok((edit, changed)) => (if write { edit } else { Edit::Keep }, Ok(changed)),
            Err(why) => (Edit::Keep, Err(why)),
        };
        let changed = match directory {
            Some(directory) => directory.edit(NAME, edit),
            None => Ok(edit(None).1),
        };
        match changed.map_err(|e| Error::failed(&self.path, e))? {
            Ok(changed) => Ok(Changed {
                made_directory,
                ..changed
            }),
            Err(why) => Err(Error::new(Kind::Invalid, &self.path, why)),
        }
    }
}

/// The directory at `path`, None when nothing is there.
fn open_directory(path: &str) -> Result<Option<Dir>, Error> {
    let e = match Dir::open(path) {
        Ok(directory) => return Ok(Some(directory)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => e,
    };
    Err(match fsx::path_kind(path) {
        Ok(Some(FileType::Symlink)) => {
            let why = "a symlink; Claude Code holds its rules until you trust the folder, and the tool does not go through it";
            Error::new(Kind::LinkedDirectory, path, why)
        }
        Ok(Some(FileType::Directory) | None) | Err(_) => Error::failed(path, e),
        Ok(Some(_)) => Error::new(Kind::NotADirectory, path, "not a directory; left alone"),
    })
}

/// What to do with the file holding `data`, and what that changes, or what
/// is wrong with the data.
fn merged(data: Option<&[u8]>, change: &Change) -> Result<(Edit, Changed), String> {
    let mut settings = match data {
        Some(data) if !data.trim_ascii().is_empty() => {
            let value = json::loads_bytes(data);
            match value.map_err(|e| format!("invalid JSON: {e}"))? {
                Value::Object(settings) => settings,
                _ => return Err("not a JSON object".to_owned()),
            }
        }
        _ => Map::new(),
    };
    let (added, removed) = merge(&mut settings, change)?;
    let changed = Changed {
        existed: data.is_some(),
        deleted: change.delete_if_empty && data.is_some() && settings.is_empty(),
        added,
        removed,
        ..Changed::default()
    };
    let edit = if changed.deleted {
        Edit::Delete
    } else if changed.is_empty() {
        Edit::Keep
    } else {
        Edit::Write(format!("{:#}\n", Value::Object(settings)).into_bytes())
    };
    Ok((edit, changed))
}

/// Changes the lists under `permissions`, and returns what was added and
/// removed. A list or a `permissions` goes only when the tool emptied it.
fn merge(settings: &mut Map<String, Value>, change: &Change) -> Result<(Entries, Entries), String> {
    let permissions = settings
        .entry(PERMISSIONS)
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(permissions) = permissions else {
        return Err("permissions is not an object".to_owned());
    };
    let mut added = Entries::new();
    let mut removed = Entries::new();
    // A set, so that of several broken lists the same one is always named.
    let names: BTreeSet<&String> = change.add.keys().chain(change.remove.keys()).collect();
    for name in names {
        let wanted = |entries: &Entries| entries.get(name).cloned().unwrap_or_default();
        let (mut add, mut remove) = (wanted(&change.add), wanted(&change.remove));
        let mut list = match permissions.get(name) {
            None => Vec::new(),
            Some(Value::Array(list)) => list.clone(),
            Some(_) => return Err(format!("permissions.{name} is not a list")),
        };
        remove.retain(|entry| list.iter().any(|value| value == entry));
        list.retain(|value| !remove.iter().any(|entry| value == entry));
        add.retain(|entry| !list.iter().any(|value| value == entry));
        list.extend(add.iter().cloned().map(Value::String));
        if add.is_empty() && remove.is_empty() {
            continue;
        }
        if list.is_empty() {
            // Not `remove`, which moves the last key here.
            permissions.shift_remove(name);
        } else {
            permissions.insert(name.clone(), Value::Array(list));
        }
        if !add.is_empty() {
            added.insert(name.clone(), add);
        }
        if !remove.is_empty() {
            removed.insert(name.clone(), remove);
        }
    }
    // When nothing was removed, the file is not written without it.
    if permissions.is_empty() {
        settings.shift_remove(PERMISSIONS);
    }
    Ok((added, removed))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::base::testdir::{TestDir, fifo, names};

    #[test]
    fn the_file_is_with_each_worktree_where_the_main_one_is_not_usable() {
        let (dir, home) = (TestDir::new(), TestDir::new());
        assert!(!per_worktree(dir.path(), home.path()).unwrap());
        assert!(per_worktree(home.path(), home.path()).unwrap());
        if !rustix::process::getuid().is_root() {
            assert!(per_worktree("/usr", home.path()).unwrap());
        }
    }

    fn worktree(settings: &str) -> TestDir {
        let dir = TestDir::new();
        fs::create_dir(dir.at(".claude")).unwrap();
        fs::write(dir.at(PATH), settings).unwrap();
        dir
    }

    fn content(dir: &TestDir) -> String {
        fs::read_to_string(dir.at(PATH)).unwrap()
    }

    fn entries(lists: &[(&str, &[&str])]) -> Entries {
        let owned = |list: &[&str]| list.iter().map(|entry| (*entry).to_owned()).collect();
        lists
            .iter()
            .map(|(name, list)| ((*name).to_owned(), owned(list)))
            .collect()
    }

    fn add(lists: &[(&str, &[&str])]) -> Change {
        Change {
            add: entries(lists),
            ..Change::default()
        }
    }

    fn remove(lists: &[(&str, &[&str])]) -> Change {
        Change {
            remove: entries(lists),
            ..Change::default()
        }
    }

    fn apply(dir: &TestDir, change: &Change) -> Result<Changed, Error> {
        Settings::open(dir.path())?.apply(change)
    }

    /// Settings as Claude Code has them, with keys in no order.
    const THEIRS: &str = r#"{
  "model": "x",
  "permissions": {
    "deny": [
      "Read(./é)"
    ],
    "allow": [
      "Bash(ls:*)"
    ],
    "ask": []
  },
  "env": {
    "B": "1",
    "A": "2"
  }
}
"#;

    #[test]
    fn only_the_entries_of_the_tool_come_and_go() {
        let dir = worktree(THEIRS);
        let ours: [(&str, &[&str]); 2] = [(DIRECTORIES, &["/s"]), (DENY, &["Edit(/.codex/**)"])];
        let done = apply(&dir, &add(&ours)).unwrap();
        assert_eq!((done.existed, &done.added), (true, &entries(&ours)));
        let text = content(&dir);
        let value = json::loads_bytes(text.as_bytes()).unwrap();
        assert_eq!(value["permissions"][DIRECTORIES][0], "/s");
        assert_eq!(value["permissions"][DENY][1], "Edit(/.codex/**)");
        // What is there already is not added, so not the tool's to remove.
        assert_eq!(apply(&dir, &add(&ours)).unwrap().added, entries(&[]));
        assert_eq!(content(&dir), text);

        let done = apply(&dir, &remove(&ours)).unwrap();
        assert_eq!(done.removed, entries(&ours));
        assert_eq!(content(&dir), THEIRS);
        assert_eq!(apply(&dir, &remove(&ours)).unwrap().removed, entries(&[]));
    }

    #[test]
    fn one_change_replaces_an_entry() {
        let dir = worktree(r#"{"permissions": {"additionalDirectories": ["/old", "/theirs"]}}"#);
        let change = Change {
            add: entries(&[(DIRECTORIES, &["/new", "/theirs"])]),
            remove: entries(&[(DIRECTORIES, &["/old", "/gone"])]),
            ..Change::default()
        };
        let done = apply(&dir, &change).unwrap();
        assert_eq!(done.added, entries(&[(DIRECTORIES, &["/new"])]));
        assert_eq!(done.removed, entries(&[(DIRECTORIES, &["/old"])]));
        let value = json::loads_bytes(content(&dir).as_bytes()).unwrap();
        let want = serde_json::json!({"permissions": {DIRECTORIES: ["/theirs", "/new"]}});
        assert_eq!(value, want);
    }

    #[test]
    fn what_the_tool_did_not_empty_stays() {
        let empty = r#"{"permissions": {}}"#;
        let dir = worktree(empty);
        apply(&dir, &remove(&[(DENY, &["x"])])).unwrap();
        assert_eq!(content(&dir), empty);

        // The keys after what goes keep their order.
        let text = r#"{"permissions": {"deny": ["x"]}, "c": 1, "b": {"deny": ["x"]}, "a": 2}"#;
        let compact = |dir: &TestDir| {
            let value = json::loads_bytes(content(dir).as_bytes()).unwrap();
            value.to_string()
        };
        let dir = worktree(text);
        apply(&dir, &remove(&[(DENY, &["x"])])).unwrap();
        assert_eq!(compact(&dir), r#"{"c":1,"b":{"deny":["x"]},"a":2}"#);
        let dir = worktree(r#"{"permissions": {"deny": ["x"], "c": [], "b": ["x"], "a": []}}"#);
        apply(&dir, &remove(&[(DENY, &["x"])])).unwrap();
        assert_eq!(
            compact(&dir),
            r#"{"permissions":{"c":[],"b":["x"],"a":[]}}"#
        );
    }

    #[test]
    fn a_file_the_tool_made_goes_once_it_is_empty() {
        let dir = TestDir::new();
        let ours: [(&str, &[&str]); 1] = [(DIRECTORIES, &["/s"])];
        let made = apply(&dir, &add(&ours)).unwrap();
        assert!(!made.existed && !made.deleted);
        let undo = Change {
            delete_if_empty: true,
            ..remove(&ours)
        };
        // With something of the user's in it, it stays.
        apply(&dir, &add(&[("allow", &["x"])])).unwrap();
        assert!(!apply(&dir, &undo).unwrap().deleted);
        let preview = Settings::open(dir.path()).unwrap().preview(&Change {
            delete_if_empty: true,
            ..remove(&[("allow", &["x"])])
        });
        assert!(preview.unwrap().deleted);
        assert!(fs::exists(dir.at(PATH)).unwrap());
        apply(&dir, &remove(&[("allow", &["x"])])).unwrap();
        assert_eq!(content(&dir), "{}\n");
        assert!(apply(&dir, &undo).unwrap().deleted);
        assert!(names(&dir.at(".claude")).is_empty());
        // Nor is a missing file one that was deleted.
        assert_eq!(apply(&dir, &undo).unwrap(), Changed::default());
        let settings = Settings::open(dir.path()).unwrap();
        fs::write(dir.at(".claude/other"), "").unwrap();
        assert!(!settings.remove_empty_directory().unwrap());
        fs::remove_file(dir.at(".claude/other")).unwrap();
        assert!(settings.remove_empty_directory().unwrap());
        assert!(!settings.remove_empty_directory().unwrap());
    }

    #[test]
    fn a_preview_says_what_would_change_and_writes_nothing() {
        let change = add(&[(DIRECTORIES, &["/s"])]);
        let dir = worktree("{}");
        let settings = Settings::open(dir.path()).unwrap();
        let preview = settings.preview(&change).unwrap();
        assert_eq!((preview.existed, preview.added), (true, change.add.clone()));
        assert_eq!(content(&dir), "{}");

        let dir = TestDir::new();
        let settings = Settings::open(dir.path()).unwrap();
        let preview = settings.preview(&change).unwrap();
        assert_eq!((preview.existed, &preview.added), (false, &change.add));
        assert!(preview.made_directory);
        let nothing = settings.apply(&remove(&[(DENY, &["x"])])).unwrap();
        assert_eq!(nothing, Changed::default());
        assert!(names(dir.path()).is_empty());
        assert_eq!(settings.apply(&change).unwrap(), preview);
        assert!(content(&dir).contains("/s"));
        assert!(!settings.preview(&change).unwrap().made_directory);
    }

    #[test]
    fn settings_of_another_shape_are_left_alone() {
        let change = add(&[(DENY, &["x"]), (DIRECTORIES, &["/s"])]);
        for (settings, why) in [
            ("{", "invalid JSON"),
            ("{} // a comment", "invalid JSON"),
            ("[]", "not a JSON object"),
            (r#"{"permissions": []}"#, "permissions is not an object"),
            (
                r#"{"permissions": {"deny": {}, "additionalDirectories": "/s"}}"#,
                "permissions.additionalDirectories is not a list",
            ),
        ] {
            let dir = worktree(settings);
            let error = apply(&dir, &change).unwrap_err();
            assert_eq!(error.kind, Kind::Invalid, "{error}");
            let want = format!("{}: {why}", dir.at(PATH));
            assert!(error.to_string().starts_with(&want), "{error}");
            assert_eq!(content(&dir), settings);
        }
        // A list the tool does not touch is not its concern, and an empty
        // file is as good as none.
        for settings in [r#"{"permissions": {"allow": "x"}}"#, "", " \n"] {
            assert_eq!(
                apply(&worktree(settings), &change).unwrap().added,
                change.add
            );
        }
    }

    #[test]
    fn what_is_no_plain_directory_or_file_is_not_opened() {
        let elsewhere = worktree("{}");
        let kind = |make: &dyn Fn(&TestDir)| {
            let dir = TestDir::new();
            make(&dir);
            let error = Settings::open(dir.path()).unwrap_err();
            assert!(error.to_string().starts_with(&dir.at(".claude")), "{error}");
            error.kind
        };
        let claude = |dir: &TestDir| dir.at(".claude");
        let made = |dir: &TestDir| {
            fs::create_dir(claude(dir)).unwrap();
            dir.at(PATH)
        };
        let target = elsewhere.at(".claude");
        let linked = |dir: &TestDir| symlink(&target, claude(dir)).unwrap();
        assert_eq!(kind(&linked), Kind::LinkedDirectory);
        let file = |dir: &TestDir| fs::write(claude(dir), "").unwrap();
        assert_eq!(kind(&file), Kind::NotADirectory);
        let target = elsewhere.at(PATH);
        let linked = |dir: &TestDir| symlink(&target, made(dir)).unwrap();
        assert_eq!(kind(&linked), Kind::NotAFile);
        assert_eq!(kind(&|dir| fifo(&made(dir))), Kind::NotAFile);
        assert_eq!(
            kind(&|dir| fs::create_dir(made(dir)).unwrap()),
            Kind::NotAFile
        );
    }

    /// Applies a change after `.claude`, if any, was moved away and `put`
    /// put another there. The one that was moved stays as it was.
    fn apply_after_swap(dir: &TestDir, put: impl Fn(&str)) -> Result<Changed, Error> {
        let settings = Settings::open(dir.path()).unwrap();
        let had = fs::rename(dir.at(".claude"), dir.at("moved")).is_ok();
        put(&dir.at(".claude"));
        let change = add(&[(DENY, &["x"])]);
        let preview = settings.preview(&change);
        let done = settings.apply(&change);
        assert_eq!(preview.ok().as_ref(), done.as_ref().ok());
        if had {
            let moved = fs::read_to_string(dir.at("moved/settings.local.json"));
            assert_eq!(moved.unwrap(), "{}");
        }
        done
    }

    #[test]
    fn a_claude_directory_swapped_after_it_was_opened_is_not_followed() {
        let elsewhere = worktree("{}");
        for dir in [worktree("{}"), TestDir::new()] {
            let link = |path: &str| symlink(elsewhere.at(".claude"), path).unwrap();
            let error = apply_after_swap(&dir, link).unwrap_err();
            assert_eq!(error.kind, Kind::LinkedDirectory);
            assert_eq!(content(&elsewhere), "{}");
        }
    }

    #[test]
    fn a_claude_directory_put_there_meanwhile_is_used_and_not_the_tools() {
        for dir in [worktree("{}"), TestDir::new()] {
            let done = apply_after_swap(&dir, |path| fs::create_dir(path).unwrap()).unwrap();
            assert!(!done.existed && !done.made_directory);
            assert!(content(&dir).contains("deny"));
        }
    }
}

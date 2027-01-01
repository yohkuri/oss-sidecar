//! The sets of translations in the sidecar and what their records say.

use std::collections::BTreeMap;
use std::fs;
use std::io;

use serde::{Deserialize, Serialize};

use super::translation_name;
use crate::base::digest::sha256;
use crate::base::json::{self, Value};
use crate::base::posix_path::join;
use crate::fsx::{self, Component, Dir, FileType, Found, Mode};
use crate::manifest::Translations;
use crate::modules::handoff;

/// The sidecar's directory of sets.
pub(super) const DIR: &str = "translations";
/// A set's record, at its root.
pub const RECORD: &str = ".record.json";
const VERSION: u64 = 1;

/// What a translation was recorded for, and what it then was. The fields are
/// written in this order, that of their names, as the Python version did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub lang: String,
    pub source_sha256: String,
    pub suffix: String,
    pub translation_sha256: String,
}

impl Entry {
    /// Whether it records a translation for the version of the source with
    /// the SHA-256 `digest`, in the manifest's current language and suffix.
    pub fn is_for(&self, digest: &str, settings: &Translations) -> bool {
        self.source_sha256 == digest && self.is_current(settings)
    }

    /// Whether it records a translation in the manifest's current language and
    /// suffix.
    pub(super) fn is_current(&self, settings: &Translations) -> bool {
        self.lang == settings.lang && self.suffix == settings.suffix
    }

    /// Whether the set `set` still has the translation of `source` as it was
    /// recorded. One that cannot be read does not count.
    pub(super) fn is_intact(&self, store: &str, set: &str, source: &str) -> bool {
        let there = digest(store, set, &translation_name(source, &self.suffix));
        there.is_ok_and(|there| there.as_ref() == Some(&self.translation_sha256))
    }
}

/// A set's record; the default, one that names no ref, is that of a set
/// without any.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Record {
    /// The full ref of the branch that writes the set.
    pub full_ref: Option<String>,
    /// By the path of the source, in byte order.
    pub entries: BTreeMap<String, Entry>,
}

impl Record {
    /// None when the value is not a record the tool wrote.
    fn read(value: &Value) -> Option<Record> {
        if *value.get("version")? != VERSION {
            return None;
        }
        let entries = value.get("translations")?.as_object()?.iter();
        // As an object: the derive would take a list of an entry's values, too.
        let entries = entries.map(|(source, entry)| {
            Some((source.clone(), Entry::deserialize(entry.as_object()?).ok()?))
        });
        Some(Record {
            full_ref: Some(value.get("ref")?.as_str()?.to_owned()),
            entries: entries.collect::<Option<_>>()?,
        })
    }

    /// Whether a translation with this digest was recorded at `path`, for
    /// whichever source.
    pub fn holds(&self, path: &str, digest: &str) -> bool {
        self.entries.iter().any(|(source, entry)| {
            entry.translation_sha256 == digest && translation_name(source, &entry.suffix) == path
        })
    }
}

/// Whether `path` is one of a Markdown file as Git lists it: plain names
/// between slashes, from the worktree's root.
pub fn is_source(path: &str) -> bool {
    path.ends_with(".md") && path.split('/').all(|name| Component::new(name).is_some())
}

/// The name of the set of the branch `full_ref`: that of its handoff note.
pub fn set_name(full_ref: &str) -> String {
    handoff::note_name(full_ref)
}

/// Where the set `set` is.
pub fn set_dir(store: &str, set: &str) -> String {
    format!("{store}/{DIR}/{set}")
}

/// Where the file at `path` in the set `set` is.
pub fn set_path(store: &str, set: &str, path: &str) -> String {
    format!("{}/{path}", set_dir(store, set))
}

/// The names of the sidecar's sets: first `own`, there or not, and then the
/// others in byte order.
pub fn sets(store: &str, own: Option<&str>) -> Result<Vec<String>, String> {
    let directory = join(store, DIR);
    let failed = |e: io::Error| format!("{directory}: {e}");
    let mut names: Vec<String> = Vec::new();
    match fsx::path_kind(&directory).map_err(failed)? {
        None => return Ok(own.map(str::to_owned).into_iter().collect()),
        Some(FileType::Directory) => {}
        Some(_) => return Err(format!("{directory} is not a directory")),
    }
    for entry in fs::read_dir(&directory).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            // Gone since it was listed.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(failed(e)),
        };
        if !meta.is_dir() || own.is_some_and(|own| entry.file_name() == own) {
            continue;
        }
        let name = entry.file_name().into_string().map_err(|name| {
            let name = name.to_string_lossy();
            format!("{directory}/{name}: the name is not UTF-8")
        })?;
        if !name.starts_with('.') {
            names.push(name);
        }
    }
    names.sort();
    names.splice(..0, own.map(str::to_owned));
    Ok(names)
}

/// The bytes of the file at `path` in the set, or None when nothing is
/// there. An error says what else is.
pub(super) fn read(store: &str, set: &str, path: &str) -> Result<Option<Vec<u8>>, String> {
    let shown = set_path(store, set, path);
    let failed = |e: io::Error| format!("{shown}: {e}");
    match fsx::read_regular(store, &format!("{DIR}/{set}/{path}")).map_err(failed)? {
        Found::File(data) => Ok(Some(data)),
        Found::Missing => Ok(None),
        Found::Other => Err(format!(
            "{shown} is no regular file, or a symlink or a file is on the way to it"
        )),
    }
}

/// The digest of the file at `path` in the set, or None when nothing is
/// there. An error says what else is.
pub fn digest(store: &str, set: &str, path: &str) -> Result<Option<String>, String> {
    Ok(read(store, set, path)?.map(|data| sha256(&data)))
}

/// The set's record, which is empty when the set has none. An error says
/// why it cannot be read or is not one the tool wrote.
pub fn load(store: &str, set: &str) -> Result<Record, String> {
    let Some(data) = read(store, set, RECORD)? else {
        return Ok(Record::default());
    };
    let shown = set_path(store, set, RECORD);
    let then = "remove it and record its translations again on its branch";
    let value = json::loads_bytes(&data).map_err(|e| format!("{shown}: not JSON: {e}; {then}"))?;
    Record::read(&value).ok_or_else(|| format!("{shown}: not a record this tool wrote; {then}"))
}

/// Writes the set's record in place of the one there, by one rename.
pub(super) fn save(store: &str, set: &str, record: &Record) -> Result<(), String> {
    let value = serde_json::json!({
        "ref": record.full_ref,
        "translations": record.entries,
        "version": VERSION,
    });
    let shown = set_path(store, set, RECORD);
    let content = format!("{value:#}\n");
    Component::new(set)
        .ok_or_else(|| io::ErrorKind::InvalidInput.into())
        .and_then(|set| Dir::open_under(store, &[Component::of(DIR), set], None))
        .and_then(|dir| dir.replace(Component::of(RECORD), content.as_bytes()))
        .map_err(|e| format!("{shown}: {e}"))
}

/// The directory of the file at `path` in the set, reached through no
/// symlink, with the file's name there. With `create`, the directories it
/// needs are made with that mode.
pub(super) fn parent<'a>(
    store: &str,
    set: &'a str,
    path: &'a str,
    create: Option<Mode>,
) -> io::Result<(Dir, Component<'a>)> {
    let parts = [DIR, set].into_iter().chain(path.split('/'));
    let parts: Option<Vec<_>> = parts.map(Component::new).collect();
    let mut parts = parts.ok_or(io::ErrorKind::InvalidFilename)?;
    let name = parts.pop().ok_or(io::ErrorKind::InvalidFilename)?;
    Ok((Dir::open_under(store, &parts, create)?, name))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_a_record_with_all_its_fields_is_read() {
        let entry = json!({"lang": "ja", "source_sha256": "a", "suffix": "-ja",
                           "translation_sha256": "b"});
        let good = json!({"ref": "refs/heads/main",
                          "translations": {"a.md": entry, "b.md": entry}, "version": VERSION});
        let read = Record::read(&good).unwrap();
        assert_eq!(read.full_ref.as_deref(), Some("refs/heads/main"));
        assert_eq!(read.entries["a.md"].translation_sha256, "b");
        let list = json!(["ja", "a", "-ja", "b"]);
        let entry = "/translations/a.md";
        // Where, the field, and what it holds instead, None once it is gone.
        for (at, field, value) in [
            ("", "version", Some(json!(2))),
            ("", "version", None),
            ("", "ref", Some(Value::Null)),
            ("", "ref", None),
            ("", "translations", Some(Value::Null)),
            ("", "translations", None),
            ("/translations", "a.md", Some(Value::Null)),
            ("/translations", "a.md", Some(list)),
            (entry, "lang", Some(json!(1))),
            (entry, "lang", None),
            (entry, "source_sha256", None),
            (entry, "suffix", None),
            (entry, "translation_sha256", None),
        ] {
            let mut broken = good.clone();
            let holder = broken.pointer_mut(at).unwrap().as_object_mut().unwrap();
            assert!(holder.remove(field).is_some());
            holder.extend(value.map(|value| (field.to_owned(), value)));
            assert_eq!(Record::read(&broken), None, "{broken}");
        }
    }
}

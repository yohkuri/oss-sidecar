//! The sets of translations in the sidecar and what their records say.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;

use super::translation_name;
use crate::base::digest::{is_sha256, sha256};
use crate::base::json::{self, Value};
use crate::base::posix_path::join;
use crate::fsx::{self, Component, FileType, Found};
use crate::manifest::valid_suffix;

/// The sidecar's directory of sets.
pub const DIR: &str = "translations";
/// A set's record, at its root.
pub const RECORD: &str = ".record.json";
const VERSION: u64 = 1;

/// What a translation was recorded for, and what it then was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub source_sha256: String,
    pub translation_sha256: String,
    pub lang: String,
    pub suffix: String,
}

impl Entry {
    /// None when the value is not one the tool wrote: it holds these four
    /// and nothing else.
    fn read(value: &Value) -> Option<Entry> {
        let fields = value.as_object().filter(|fields| fields.len() == 4)?;
        let text = |key: &str| Some(fields.get(key)?.as_str()?.to_owned());
        let entry = Entry {
            source_sha256: text("source_sha256")?,
            translation_sha256: text("translation_sha256")?,
            lang: text("lang")?,
            suffix: text("suffix")?,
        };
        (is_sha256(&entry.source_sha256)
            && is_sha256(&entry.translation_sha256)
            && valid_suffix(&entry.suffix))
        .then_some(entry)
    }
}

/// A set's record; the default, one that names no ref, is that of a set
/// without any.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Record {
    /// The full ref of the branch that writes the set.
    pub full_ref: Option<String>,
    /// By the path of the source.
    pub entries: HashMap<String, Entry>,
}

impl Record {
    /// None when the value is not a record the tool wrote.
    fn read(value: &Value) -> Option<Record> {
        if value.get("version")?.as_u64()? != VERSION {
            return None;
        }
        let full_ref = value.get("ref")?.as_str()?;
        if !full_ref.starts_with("refs/heads/") {
            return None;
        }
        let entries = value.get("translations")?.as_object()?.iter();
        let entries = entries.map(|(source, entry)| {
            let entry = Entry::read(entry)?;
            is_source(source).then(|| (source.clone(), entry))
        });
        Some(Record {
            full_ref: Some(full_ref.to_owned()),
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
fn is_source(path: &str) -> bool {
    path.ends_with(".md") && path.split('/').all(|name| Component::new(name).is_some())
}

/// Where the file at `path` in the set `set` is.
pub fn set_path(store: &str, set: &str, path: &str) -> String {
    format!("{store}/{DIR}/{set}/{path}")
}

/// The names of the sidecar's sets: first `own`, there or not, and then the
/// others in byte order. A name that leads to the own set under another
/// spelling is not another set.
pub fn sets(store: &str, own: Option<&str>) -> Result<Vec<String>, String> {
    let directory = join(store, DIR);
    let failed = |e: io::Error| format!("{directory}: {e}");
    let mut names: Vec<String> = Vec::new();
    match fsx::path_kind(&directory).map_err(failed)? {
        None => return Ok(own.map(str::to_owned).into_iter().collect()),
        Some(FileType::Directory) => {}
        Some(_) => return Err(format!("{directory} is not a directory")),
    }
    let place = |meta: &fs::Metadata| (meta.dev(), meta.ino());
    let own_place = own
        .and_then(|own| fs::symlink_metadata(join(&directory, own)).ok())
        .map(|meta| place(&meta));
    for entry in fs::read_dir(&directory).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            // Gone since it was listed.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(failed(e)),
        };
        // By name too: the own one may be new since it was looked for.
        if !meta.is_dir()
            || Some(place(&meta)) == own_place
            || own.is_some_and(|own| entry.file_name() == own)
        {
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
fn read(store: &str, set: &str, path: &str) -> Result<Option<Vec<u8>>, String> {
    let shown = set_path(store, set, path);
    let failed = |e: io::Error| format!("{shown}: {e}");
    match fsx::open_regular(store, &format!("{DIR}/{set}/{path}")).map_err(failed)? {
        Found::File(mut file) => {
            let mut data = Vec::new();
            file.read_to_end(&mut data).map_err(failed)?;
            Ok(Some(data))
        }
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
    let value = json::loads_bytes(&data).map_err(|e| format!("{shown}: not JSON: {e}"))?;
    Record::read(&value).ok_or_else(|| format!("{shown}: not a record this tool wrote"))
}

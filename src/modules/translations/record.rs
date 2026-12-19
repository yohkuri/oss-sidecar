//! The sets of translations in the sidecar and what their records say.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;

use super::translation_name;
use crate::base::digest::{is_sha256, sha256};
use crate::base::json::{self, Value};
use crate::base::posix_path::join;
use crate::fsx::{self, Component, Dir, FileType, Found, Mode};
use crate::manifest::valid_suffix;

/// The sidecar's directory of sets.
pub(super) const DIR: &str = "translations";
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
    /// By the path of the source, in byte order.
    pub entries: BTreeMap<String, Entry>,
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
pub fn is_source(path: &str) -> bool {
    path.ends_with(".md") && path.split('/').all(|name| Component::new(name).is_some())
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

/// The sets of `names` that no name of `live` derives. A set that a live name
/// opens under another spelling, as on a file system that ignores case, is
/// live.
pub fn unmatched_sets<'n>(
    store: &str,
    names: &'n [String],
    live: &HashSet<String>,
) -> Vec<&'n str> {
    let place = |name: &str| {
        let meta = fs::symlink_metadata(set_dir(store, name)).ok()?;
        meta.is_dir().then(|| (meta.dev(), meta.ino()))
    };
    let mut candidates = names.iter().filter(|name| !live.contains(*name)).peekable();
    if candidates.peek().is_none() {
        return Vec::new();
    }
    let live: Vec<_> = live.iter().filter_map(|name| place(name)).collect();
    candidates
        .filter(|name| place(name).is_none_or(|found| !live.contains(&found)))
        .map(String::as_str)
        .collect()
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
    let value = json::loads_bytes(&data).map_err(|e| format!("{shown}: not JSON: {e}"))?;
    Record::read(&value).ok_or_else(|| format!("{shown}: not a record this tool wrote"))
}

/// Writes the set's record in place of the one there, by one rename. The
/// entries go in the order of their sources, each with its fields in the
/// order of their names, as the Python version writes them.
pub(super) fn save(store: &str, set: &str, record: &Record) -> Result<(), String> {
    let mut translations = json::Map::new();
    for (source, entry) in &record.entries {
        let fields = serde_json::json!({
            "lang": entry.lang,
            "source_sha256": entry.source_sha256,
            "suffix": entry.suffix,
            "translation_sha256": entry.translation_sha256,
        });
        translations.insert(source.clone(), fields);
    }
    let value = serde_json::json!({
        "ref": record.full_ref,
        "translations": translations,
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

/// What is at `path` in the set, reached through no symlink; None when
/// nothing is, or it cannot be looked at.
pub(super) fn stat(store: &str, set: &str, path: &str) -> Option<fsx::Stat> {
    parent(store, set, path, None)
        .and_then(|(dir, name)| dir.stat_nofollow(name))
        .ok()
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
    let mut parts = parts(set, path).ok_or(io::ErrorKind::InvalidFilename)?;
    parts.insert(0, Component::of(DIR));
    let name = parts.pop().ok_or(io::ErrorKind::InvalidFilename)?;
    Ok((Dir::open_under(store, &parts, create)?, name))
}

/// The names from `translations/` down to `path` in the set `set`; None
/// when one is not a plain name.
fn parts<'a>(set: &'a str, path: &'a str) -> Option<Vec<Component<'a>>> {
    [set]
        .into_iter()
        .chain(path.split('/'))
        .map(Component::new)
        .collect()
}

/// What is in the way of the file at `path` in the set `set`: a file where
/// a directory goes, something other than a regular file at `path`, or what
/// cannot be looked at. None while nothing is there yet, which whoever
/// writes the translation makes.
pub fn in_the_way(store: &str, set: &str, path: &str) -> Option<String> {
    let mut shown = join(store, DIR);
    match look(store, set, path, &mut shown) {
        Ok(found) => found,
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => Some(format!("{shown} could not be inspected: {e}")),
    }
}

/// [`in_the_way`], with `shown` following the path looked at.
fn look(store: &str, set: &str, path: &str, shown: &mut String) -> io::Result<Option<String>> {
    let parts = parts(set, path);
    let Some((name, parents)) = parts.as_deref().and_then(<[_]>::split_last) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let mut dir = Dir::open_under(store, &[Component::of(DIR)], None)?;
    for part in parents {
        *shown = join(shown, part.as_str());
        if dir.stat_nofollow(*part)?.kind() != FileType::Directory {
            return Ok(Some(format!("{shown} is no directory")));
        }
        dir = dir.child(*part, None)?;
    }
    *shown = join(shown, name.as_str());
    if dir.stat_nofollow(*name)?.kind() != FileType::RegularFile {
        return Ok(Some(format!("{shown} is no regular file")));
    }
    Ok(None)
}

/// Why the branch `full_ref` may not add to the set's record: it names
/// another branch.
pub fn foreign(store: &str, set: &str, record: &Record, full_ref: &str) -> Option<String> {
    let named = record
        .full_ref
        .as_deref()
        .filter(|named| *named != full_ref)?;
    let path = set_path(store, set, RECORD);
    Some(format!("{path} names {named}, not {full_ref}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(source: &str, suffix: &str, source_sha: &str, sha: &str) -> String {
        format!(
            r#""{source}":{{"source_sha256":"{source_sha}","translation_sha256":"{sha}","lang":"ja","suffix":"{suffix}"}}"#
        )
    }

    fn record(version: &str, full_ref: &str, entries: &str) -> String {
        format!(r#"{{"version":{version},"ref":"{full_ref}","translations":{{{entries}}},"x":1}}"#)
    }

    #[test]
    fn only_records_the_tool_wrote_are_read() {
        let sha = "0".repeat(64);
        let good = entry("a.md", "-ja", &sha, &sha);
        let main = "refs/heads/main";
        let read = |text: &str| Record::read(&json::loads_bytes(text.as_bytes()).unwrap());
        assert!(read(&record("1", main, &good)).is_some());
        let mut bad = vec![
            "[]".to_owned(),
            record("2", main, &good),
            record("true", main, &good),
            record("1.0", main, &good),
            record("1", "refs/tags/v1", &good),
            record("1", main, &good.replace("\"lang\":\"ja\",", "")),
            record("1", main, &good.replace("\"lang\"", "\"x\":1,\"lang\"")),
            record("1", main, &good.replace("\"ja\"", "1")),
            record("1", main, &entry("a.md", "-ja", &sha[1..], &sha)),
            record("1", main, &entry("a.md", "-ja", &sha, &"A".repeat(64))),
        ];
        for source in ["../x.md", "/abs.md", "a//b.md", "./a.md", "a.txt", "a/", ""] {
            bad.push(record("1", main, &entry(source, "-ja", &sha, &sha)));
        }
        for suffix in ["/../x", ""] {
            bad.push(record("1", main, &entry("a.md", suffix, &sha, &sha)));
        }
        for text in bad {
            assert_eq!(read(&text), None, "{text}");
        }
    }
}

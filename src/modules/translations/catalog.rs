//! The state of each public document's translation, against every set.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read};

use super::record::{self, RECORD, Record, set_path};
use super::{UNTRANSLATED, translation_name};
use crate::base::digest::sha256;
use crate::base::posix_path::{join, normpath};
use crate::base::text::{folded_name, nfc};
use crate::fsx::{self, Found};
use crate::git::{self, Git};
use crate::manifest::Translations;
use crate::modules::handoff;

/// Why the states cannot be told.
#[derive(Debug)]
pub enum Error {
    Git(git::Error),
    /// What cannot be read, and why.
    Unreadable(String),
}

impl From<git::Error> for Error {
    fn from(e: git::Error) -> Error {
        Error::Git(e)
    }
}

/// A public document and how its translation stands.
#[derive(Debug, PartialEq, Eq)]
pub struct Doc {
    /// Its path from the worktree's root.
    pub source: String,
    pub state: State,
    /// The translation in the own set, when it changed after its record,
    /// whichever version of the source it is of.
    pub edited: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum State {
    /// The document cannot be read, for this reason.
    Unreadable(String),
    /// It was read, with this SHA-256.
    Read { digest: String, status: Status },
}

/// Which translation applies to a document, or what it lacks.
#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    /// The one in `set`. `unplaceable` is why none can be written to the own
    /// set even so.
    Matching {
        set: String,
        unplaceable: Option<String>,
    },
    /// Only the one in `set`, which changed after its record.
    Modified {
        set: String,
    },
    /// Only ones of another version, language or suffix, as at `other`.
    Stale {
        other: String,
    },
    Missing,
    /// None can be written to a set, for this reason.
    Unplaceable(String),
    /// `.untranslated` lists the document.
    Excluded,
}

/// Every public document of a worktree, against every set.
#[derive(Debug)]
pub struct Catalog {
    /// The set of the worktree's branch, or None when HEAD is detached,
    /// where no set takes a translation.
    pub own: Option<String>,
    pub docs: Vec<Doc>,
    /// Each set with its record, or why that cannot be used: the own one
    /// first, there or not, and then the others in byte order.
    pub sets: Vec<(String, Result<Record, String>)>,
    /// The translations that cannot be read.
    pub unreadable: Vec<String>,
}

impl Catalog {
    /// The own set's name and record, unless there is none to write to: HEAD
    /// is detached, or the record cannot be used.
    pub fn own_record(&self) -> Option<(&str, &Record)> {
        let own = self.own.as_deref()?;
        Some((own, self.record(own)?))
    }

    /// The set's record, when it can be used.
    pub fn record(&self, set: &str) -> Option<&Record> {
        let (_, record) = self.sets.iter().find(|(name, _)| name == set)?;
        record.as_ref().ok()
    }

    /// Whether all was read, so that it is known which translation applies.
    pub fn complete(&self) -> bool {
        self.unreadable.is_empty() && self.sets.iter().all(|(_, record)| record.is_ok())
    }
}

/// The catalog of the worktree at `top`, with the sidecar `store`: of every
/// document, or only of `wanted`, when there are any. The others still count
/// for where a translation can be placed.
pub fn catalog(
    git: &Git,
    top: &str,
    store: &str,
    settings: &Translations,
    wanted: &[String],
) -> Result<Catalog, Error> {
    let full_ref = handoff::current_branch(git, top)?;
    let own = full_ref.as_deref().map(handoff::note_name);
    let documents = documents(git, top)?;
    let excluded = untranslated(store)?;
    let placed: Vec<&str> = documents
        .iter()
        .map(|(source, _)| source.as_str())
        .filter(|source| !excluded.contains(*source))
        .collect();
    let mut unplaceable = placement_problems(
        &placed,
        &settings.suffix,
        git.ignore_case(store)?,
        fsx::name_max(store),
    );
    let names = record::sets(store, own.as_deref()).map_err(Error::Unreadable)?;
    let sets: Vec<_> = names
        .into_iter()
        .map(|name| {
            let mut record = record::load(store, &name);
            // A record of another branch's is not for this one to add to.
            if own.as_ref() == Some(&name)
                && let (
                    Ok(Record {
                        full_ref: Some(named),
                        ..
                    }),
                    Some(own),
                ) = (&record, &full_ref)
                && named != own
            {
                let path = set_path(store, &name, RECORD);
                record = Err(format!("{path} names {named}, not {own}"));
            }
            (name, record)
        })
        .collect();
    let mut catalog = Catalog {
        own,
        docs: Vec::new(),
        sets,
        unreadable: Vec::new(),
    };
    for (source, digest) in documents {
        if !wanted.is_empty() && !wanted.contains(&source) {
            continue;
        }
        let mut edited = None;
        let state = match digest {
            Err(why) => State::Unreadable(why),
            Ok(digest) => {
                let status = if excluded.contains(&source) {
                    Status::Excluded
                } else {
                    let why = unplaceable.remove(&source);
                    let status;
                    (status, edited) = catalog.status(store, settings, &source, &digest, why);
                    status
                };
                State::Read { digest, status }
            }
        };
        catalog.docs.push(Doc {
            source,
            state,
            edited,
        });
    }
    Ok(catalog)
}

impl Catalog {
    /// How the translation of a document that can have one stands, and the
    /// own set's one when it changed after its record. Every set is looked
    /// at, also once one matches: what cannot be read is told.
    fn status(
        &mut self,
        store: &str,
        settings: &Translations,
        source: &str,
        digest: &str,
        unplaceable: Option<String>,
    ) -> (Status, Option<String>) {
        let own = self.own.as_deref();
        let (mut matching, mut modified, mut stale, mut edited) = (None, None, None, None);
        for (set, record) in &self.sets {
            let Some(entry) = record.as_ref().ok().and_then(|r| r.entries.get(source)) else {
                continue;
            };
            let path = translation_name(source, &entry.suffix);
            let there = match record::digest(store, set, &path) {
                Ok(Some(there)) => there,
                // An entry whose translation is gone counts for nothing.
                Ok(None) => continue,
                Err(why) => {
                    self.unreadable.push(why);
                    continue;
                }
            };
            let path = set_path(store, set, &path);
            let changed = there != entry.translation_sha256;
            if changed && own == Some(set.as_str()) {
                edited = Some(path.clone());
            }
            if entry.source_sha256 != digest
                || entry.lang != settings.lang
                || entry.suffix != settings.suffix
            {
                stale.get_or_insert(path);
            } else if changed {
                modified.get_or_insert_with(|| set.clone());
            } else {
                matching.get_or_insert_with(|| set.clone());
            }
        }
        let status = match (matching, unplaceable, modified, stale) {
            (Some(set), unplaceable, _, _) => Status::Matching { set, unplaceable },
            (_, Some(why), _, _) => Status::Unplaceable(why),
            (_, _, Some(set), _) => Status::Modified { set },
            (_, _, _, Some(other)) => Status::Stale { other },
            _ => Status::Missing,
        };
        (status, edited)
    }
}

/// The SHA-256 of a document, or why it cannot be read.
type Digest = Result<String, String>;

/// The public Markdown documents of the worktree at `top`, tracked or not
/// yet added, in the order Git lists them, each with its SHA-256 or why it
/// cannot be read. One that is gone, or reached through a symlink, is none,
/// and neither is another repository's directory.
fn documents(git: &Git, top: &str) -> Result<Vec<(String, Digest)>, Error> {
    let files = git.files(top)?;
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for name in files.split(|b| *b == 0) {
        // A path with conflicts is listed for each stage.
        if !name.ends_with(b".md") || !seen.insert(name) {
            continue;
        }
        let Ok(name) = str::from_utf8(name) else {
            let name = String::from_utf8_lossy(name);
            let why = format!("{top}/{name}: the name is not UTF-8");
            return Err(Error::Unreadable(why));
        };
        if let Some(digest) = digest(top, name) {
            found.push((name.to_owned(), digest));
        }
    }
    Ok(found)
}

/// The SHA-256 of the document, or why it cannot be read; None when it is
/// none.
fn digest(top: &str, name: &str) -> Option<Digest> {
    let read = || {
        let Found::File(mut file) = fsx::open_regular(top, name)? else {
            return Ok(None);
        };
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        Ok(Some(sha256(&data)))
    };
    read()
        .map_err(|e: io::Error| format!("{top}/{name}: {e}"))
        .transpose()
}

/// The paths `.untranslated` lists, from the checkout's root.
fn untranslated(store: &str) -> Result<HashSet<String>, Error> {
    let path = join(store, UNTRANSLATED);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(e) => return Err(Error::Unreadable(format!("{path}: {e}"))),
    };
    Ok(text
        .split('\n')
        .map(|line| line.trim_matches([' ', '\t', '\r']))
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(normpath)
        .collect())
}

/// Why a document's translation cannot be placed in a set: it would meet
/// another translation as the sidecar's file system compares names, it needs
/// a directory where one or the record is, or its name is longer than
/// `name_max` bytes.
pub fn placement_problems(
    docs: &[&str],
    suffix: &str,
    ignore_case: bool,
    name_max: usize,
) -> HashMap<String, String> {
    let key = |path: &str| {
        if ignore_case {
            folded_name(path)
        } else if cfg!(target_os = "macos") {
            nfc(path)
        } else {
            path.to_owned()
        }
    };
    let targets: Vec<(&str, String)> = docs
        .iter()
        .map(|doc| (*doc, translation_name(doc, suffix)))
        .collect();
    let mut problems = HashMap::new();
    // The document whose translation each file is.
    let mut files: HashMap<String, &str> = HashMap::new();
    for (doc, target) in &targets {
        let other = *files.entry(key(target)).or_insert(doc);
        if other != *doc {
            problems.insert(
                (*doc).to_owned(),
                format!("its translation {target} would meet that of {other}"),
            );
            problems
                .entry(other.to_owned())
                .or_insert_with(|| format!("its translation would meet that of {doc}"));
        }
    }
    let record = key(RECORD);
    for (doc, target) in &targets {
        let mut add = |why: String| {
            problems.entry((*doc).to_owned()).or_insert(why);
        };
        for (end, _) in target.match_indices('/') {
            let directory = &target[..end];
            let name = key(directory);
            let held = if name == record {
                "the record".to_owned()
            } else if let Some(other) = files.get(&name) {
                format!("the translation of {other}")
            } else {
                continue;
            };
            add(format!(
                "its translation needs a directory {directory}/ where {held} is"
            ));
        }
        let name = target.rsplit('/').next().unwrap_or_default();
        if name.len() > name_max {
            add(format!(
                "its translation's name, {name}, is longer than {name_max} bytes"
            ));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_takes_two_normalizations_for_one_name() {
        let docs = ["caf\u{e9}.md", "cafe\u{301}.md"];
        let met = if cfg!(target_os = "macos") { 2 } else { 0 };
        assert_eq!(placement_problems(&docs, "-ja", false, 255).len(), met);
    }
}

//! The state of each public document's translation, against every set.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;

use super::record::{self, RECORD, Record, set_path};
use super::{UNTRANSLATED, translation_name};
use crate::base::digest::sha256;
use crate::base::posix_path::{basename, join, normpath};
use crate::base::text::{casefold, nfc};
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
}

#[derive(Debug, PartialEq, Eq)]
pub enum State {
    /// The document cannot be read, for this reason.
    Unreadable(String),
    /// It was read, with this SHA-256.
    Read {
        digest: String,
        status: Status,
        /// The translation in the own set, when it changed after its record
        /// and `status` does not say so.
        edited: Option<String>,
    },
}

/// Which translation applies to a document, or what it lacks.
#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    /// The one in `set`, with this SHA-256. Unless `placeable`, none can be
    /// written to the own set even so.
    Matching {
        set: String,
        sha256: String,
        placeable: bool,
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
        let (_, record) = self.sets.first()?;
        Some((own, record.as_ref().ok()?))
    }

    /// Whether every record and translation looked at was read, so that it is
    /// known which translation applies.
    pub fn sets_read(&self) -> bool {
        self.unreadable.is_empty() && self.sets.iter().all(|(_, record)| record.is_ok())
    }
}

/// The Markdown files of the worktree at `top`, tracked or not yet added,
/// in the order Git lists them, as paths from there. Some may be gone, or
/// be no regular file reached through no symlink, and so no document.
pub fn listed(git: &Git, top: &str) -> Result<Vec<String>, Error> {
    let files = git.files(top)?;
    let mut listed = Vec::new();
    for name in files.split(|b| *b == 0) {
        if !name.ends_with(b".md") {
            continue;
        }
        let Ok(name) = str::from_utf8(name) else {
            let name = String::from_utf8_lossy(name);
            let why = format!("{top}/{name}: the name is not UTF-8");
            return Err(Error::Unreadable(why));
        };
        listed.push(name.to_owned());
    }
    Ok(listed)
}

/// Each of `paths`, from the root of the worktree at `top`, as the name
/// [`listed`] gives the same file, where only case or Unicode normalization
/// tell them apart and no other name there is that file; else as given.
pub fn as_listed(top: &str, paths: &[&str], listed: &[String]) -> Vec<String> {
    let exact: HashSet<&str> = listed.iter().map(String::as_str).collect();
    let fold = |name: &str| casefold(&nfc(name));
    let mut folded: Option<HashMap<String, Vec<&str>>> = None;
    let file = |name: &str| {
        let found = fs::metadata(join(top, name)).ok()?;
        Some((found.dev(), found.ino()))
    };
    paths
        .iter()
        .map(|&path| {
            if exact.contains(path) {
                return path.to_owned();
            }
            let folded = folded.get_or_insert_with(|| {
                let mut folded: HashMap<String, Vec<&str>> = HashMap::new();
                for name in listed {
                    folded.entry(fold(name)).or_default().push(name);
                }
                folded
            });
            let names = folded.get(&fold(path)).map_or(&[][..], Vec::as_slice);
            let same: Vec<&str> = match file(path) {
                Some(id) => names
                    .iter()
                    .copied()
                    .filter(|name| file(name) == Some(id))
                    .collect(),
                None => Vec::new(),
            };
            match same[..] {
                [name] => name.to_owned(),
                _ => path.to_owned(),
            }
        })
        .collect()
}

/// The catalog of the worktree at `top`, with the sidecar `store`, from the
/// files Git lists there: of every document, or only of those `wanted`
/// names. Only theirs are read; the others still count for where a
/// translation can be placed.
pub fn catalog(
    git: &Git,
    top: &str,
    store: &str,
    settings: &Translations,
    listed: &[String],
    wanted: Option<&[String]>,
) -> Result<Catalog, Error> {
    let full_ref = handoff::current_branch(git, top)?;
    let own = full_ref.as_deref().map(handoff::note_name);
    let wanted: Option<HashSet<&str>> = wanted.map(|w| w.iter().map(String::as_str).collect());
    let mut documents = Vec::new();
    let mut found = Vec::new();
    for name in listed {
        if wanted.as_ref().is_none_or(|w| w.contains(name.as_str())) {
            if let Some(digest) = digest(top, name) {
                documents.push((name.clone(), digest));
                found.push(name.as_str());
            }
        } else if !matches!(fsx::is_regular(top, name), Ok(false)) {
            // One that cannot be looked at counts, as one that cannot be read.
            found.push(name.as_str());
        }
    }
    let excluded = untranslated(store)?;
    let placed: Vec<&str> = found
        .into_iter()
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
            let record = match &full_ref {
                Some(full_ref) if own.as_ref() == Some(&name) => {
                    record::load_own(store, &name, full_ref)
                }
                _ => record::load(store, &name),
            };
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
        let state = match digest {
            Err(why) => State::Unreadable(why),
            Ok(digest) => {
                let (status, edited) = if excluded.contains(&source) {
                    (Status::Excluded, None)
                } else {
                    let why = unplaceable.remove(&source);
                    catalog.status(store, settings, &source, &digest, why)
                };
                State::Read {
                    digest,
                    status,
                    edited,
                }
            }
        };
        catalog.docs.push(Doc { source, state });
    }
    Ok(catalog)
}

impl Catalog {
    /// How the translation of a document that can have one stands, and the
    /// own set's one when it changed after its record and the status does not
    /// say so. Every set is looked at, also once one matches: what cannot be
    /// read is told.
    fn status(
        &mut self,
        store: &str,
        settings: &Translations,
        source: &str,
        digest: &str,
        mut unplaceable: Option<String>,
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
                    if own == Some(set.as_str()) {
                        let path = set_path(store, set, &path);
                        unplaceable.get_or_insert_with(|| {
                            format!("{path} cannot be read; look at it before writing there")
                        });
                    }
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
                matching.get_or_insert_with(|| (set.clone(), there));
            }
        }
        let status = match (matching, unplaceable, modified, stale) {
            (Some((set, sha256)), why, _, _) => Status::Matching {
                set,
                sha256,
                placeable: why.is_none(),
            },
            (_, Some(why), _, _) => Status::Unplaceable(why),
            (_, _, Some(set), _) => Status::Modified { set },
            (_, _, _, Some(other)) => Status::Stale { other },
            _ => Status::Missing,
        };
        if matches!(&status, Status::Modified { set } if own == Some(set)) {
            edited = None;
        }
        (status, edited)
    }
}

/// The SHA-256 of a document, or why it cannot be read.
type Digest = Result<String, String>;

/// The SHA-256 of the document, or why it cannot be read; None when it is
/// none: gone, reached through a symlink, or another repository's
/// directory.
fn digest(top: &str, name: &str) -> Option<Digest> {
    match fsx::read_regular(top, name) {
        Ok(Found::File(data)) => Some(Ok(sha256(&data))),
        Ok(Found::Missing | Found::Other) => None,
        Err(e) => Some(Err(format!("{top}/{name}: {e}"))),
    }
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
            casefold(&nfc(path))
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
        let name = basename(target);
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
    use crate::base::testdir::TestDir;

    #[test]
    fn a_path_is_spelled_as_listed_only_when_that_name_alone_is_its_file() {
        let dir = TestDir::new();
        fs::create_dir(dir.at("docs")).unwrap();
        fs::write(dir.at("docs/Guide.md"), "x").unwrap();
        fs::write(dir.at("Other.md"), "y").unwrap();
        // Whether this file system takes a name in another case for the file.
        let folds = fs::metadata(dir.at("docs/guide.md")).is_ok();
        let listed = ["docs/Guide.md", "Other.md", "missing.md"].map(str::to_owned);
        let paths = ["docs/Guide.md", "docs/guide.md", "other.md", "gone.md"];
        let spelled = as_listed(dir.path(), &paths, &listed);
        let folded = |listed: &str, given: &str| if folds { listed } else { given }.to_owned();
        let expected = [
            "docs/Guide.md".to_owned(),
            folded("docs/Guide.md", "docs/guide.md"),
            folded("Other.md", "other.md"),
            "gone.md".to_owned(),
        ];
        assert_eq!(spelled, expected);
        if !folds {
            // Two listed names for one file: neither is taken.
            fs::hard_link(dir.at("Other.md"), dir.at("OTHER.md")).unwrap();
            fs::hard_link(dir.at("Other.md"), dir.at("other.md")).unwrap();
            let listed = ["Other.md", "OTHER.md"].map(str::to_owned);
            assert_eq!(as_listed(dir.path(), &["other.md"], &listed), ["other.md"]);
        }
    }

    #[test]
    fn macos_takes_two_normalizations_for_one_name() {
        let docs = ["caf\u{e9}.md", "cafe\u{301}.md"];
        let met = if cfg!(target_os = "macos") { 2 } else { 0 };
        assert_eq!(placement_problems(&docs, "-ja", false, 255).len(), met);
    }
}

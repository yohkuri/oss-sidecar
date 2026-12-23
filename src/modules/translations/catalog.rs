//! The state of each public document's translation, against every set.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;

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
    /// The one in `set`. None can be written to the own set even so for the
    /// reason `unplaceable` gives, if any.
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

impl Status {
    /// The state `tr status` shows.
    pub fn name(&self) -> &'static str {
        match self {
            Status::Matching { .. } => "matching",
            Status::Modified { .. } => "modified",
            Status::Stale { .. } => "stale",
            Status::Missing => "missing",
            Status::Unplaceable(_) => "unplaceable",
            Status::Excluded => "excluded",
        }
    }

    /// Whether the document needs no translation made or recorded.
    pub fn is_settled(&self) -> bool {
        matches!(self, Status::Matching { .. } | Status::Excluded)
    }
}

/// Every public document of a worktree, against every set.
#[derive(Debug)]
pub struct Catalog {
    /// The worktree's branch, by its full ref, and its set: None when HEAD
    /// is detached, where no set takes a translation.
    pub full_ref: Option<String>,
    pub own: Option<String>,
    pub docs: Vec<Doc>,
    /// Each set with its record, or why that cannot be used: the own one
    /// first, there or not, and then the others in byte order.
    pub sets: Vec<(String, Result<Record, String>)>,
    /// The translations that cannot be read.
    pub unreadable: Vec<String>,
    /// The own set's record names another branch, which is why it cannot be
    /// used.
    pub foreign: bool,
}

impl Catalog {
    /// The own set's name and record, or why there is none to write to: the
    /// reason the record cannot be used, or None when HEAD is detached.
    pub fn own_record(&self) -> Result<(&str, &Record), Option<&str>> {
        match (self.own.as_deref(), self.sets.first()) {
            (Some(own), Some((_, Ok(record)))) => Ok((own, record)),
            (Some(_), Some((_, Err(why)))) => Err(Some(why)),
            _ => Err(None),
        }
    }

    /// Whether every record and translation looked at was read, so that it is
    /// known which translation applies.
    pub fn sets_read(&self) -> bool {
        self.unread().is_none() && !self.foreign
    }

    /// Why a record or a translation looked at could not be read, the first
    /// one; an own record that names another branch was read.
    pub fn unread(&self) -> Option<&str> {
        let skip = usize::from(self.foreign);
        let records = self
            .sets
            .iter()
            .skip(skip)
            .filter_map(|(_, r)| r.as_ref().err());
        records.chain(&self.unreadable).map(String::as_str).next()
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
    let mut folded: Option<HashMap<String, Vec<&str>>> = None;
    let file = |name: &str| fsx::stat(&join(top, name));
    paths
        .iter()
        .map(|&path| {
            if exact.contains(path) {
                return path.to_owned();
            }
            let folded = folded.get_or_insert_with(|| {
                let mut folded: HashMap<String, Vec<&str>> = HashMap::new();
                for name in listed {
                    folded.entry(folded_name(name)).or_default().push(name);
                }
                folded
            });
            let Some(names) = folded.get(&folded_name(path)) else {
                return path.to_owned();
            };
            let Some(given) = file(path) else {
                return path.to_owned();
            };
            let mut same = names
                .iter()
                .filter(|name| file(name).is_some_and(|found| found.same_file(&given)));
            match (same.next(), same.next()) {
                (Some(name), None) => (*name).to_owned(),
                _ => path.to_owned(),
            }
        })
        .collect()
}

/// The catalog of the worktree at `top`, with the sidecar `store`, from the
/// files Git lists there: of every document, or only of those `wanted`
/// names. Only theirs are read; of the others, those whose translation can
/// take the place of one of theirs, or of a directory above it, still count
/// for where a translation can be placed.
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
    let suffix = &settings.suffix;
    let excluded = untranslated(store)?;
    let ignore_case = git.ignore_case(store)?;
    let key = |path: &str| name_key(path, ignore_case);
    let wanted: Option<HashSet<&str>> = wanted.map(|w| w.iter().map(String::as_str).collect());
    // Where the translations of the wanted documents go, and the directories
    // above them.
    let places: Option<HashSet<String>> = wanted.as_ref().map(|wanted| {
        let mut places = HashSet::new();
        for source in wanted.iter().filter(|source| !excluded.contains(**source)) {
            let target = translation_name(source, suffix);
            places.extend(
                target
                    .match_indices('/')
                    .map(|(end, _)| key(&target[..end])),
            );
            places.insert(key(&target));
        }
        places
    });
    let mut documents = Vec::new();
    let mut found = Vec::new();
    for name in listed {
        if wanted.as_ref().is_none_or(|w| w.contains(name.as_str())) {
            let Some(digest) = digest(top, name) else {
                continue;
            };
            documents.push((name.clone(), digest));
            if excluded.contains(name) {
                continue;
            }
        } else if excluded.contains(name)
            || places
                .as_ref()
                .is_some_and(|places| !places.contains(&key(&translation_name(name, suffix))))
            || !document(top, name)
        {
            continue;
        }
        found.push(name.as_str());
    }
    let mut unplaceable = placement_problems(&found, suffix, ignore_case, fsx::name_max(store));
    let names = record::sets(store, own.as_deref()).map_err(Error::Unreadable)?;
    let mut foreign = false;
    let sets: Vec<_> = names
        .into_iter()
        .map(|name| {
            let mut record = record::load(store, &name);
            if let (Some(full_ref), Ok(found)) = (&full_ref, &record)
                && own.as_ref() == Some(&name)
                && let Some(why) = record::foreign(store, &name, found, full_ref)
            {
                // Not for this branch to add to.
                foreign = true;
                record = Err(why);
            }
            (name, record)
        })
        .collect();
    let mut catalog = Catalog {
        full_ref,
        own,
        docs: Vec::new(),
        sets,
        unreadable: Vec::new(),
        foreign,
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
        if matches!(&status, Status::Modified { set } if own == Some(set)) {
            edited = None;
        }
        (status, edited)
    }
}

/// The SHA-256 of a document, or why it cannot be read.
pub type Digest = Result<String, String>;

/// The SHA-256 of the document, or why it cannot be read; None when it is
/// none: gone, reached through a symlink, or another repository's
/// directory.
pub fn digest(top: &str, name: &str) -> Option<Digest> {
    match fsx::read_regular(top, name) {
        Ok(Found::File(data)) => Some(Ok(sha256(&data))),
        Ok(Found::Missing | Found::Other) => None,
        Err(e) => Some(Err(format!("{top}/{name}: {e}"))),
    }
}

/// Whether the file Git lists at `name` in the worktree at `top` may be a
/// document: one that cannot be looked at counts, as one that cannot be
/// read does.
pub(super) fn document(top: &str, name: &str) -> bool {
    !matches!(fsx::is_regular(top, name), Ok(false))
}

/// The paths `.untranslated` lists, from the checkout's root.
pub(super) fn untranslated(store: &str) -> Result<HashSet<String>, Error> {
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

/// A name as one that ignores case and Unicode normalization compares it.
fn folded_name(name: &str) -> String {
    casefold(&nfc(name))
}

/// A path as the sidecar's file system compares names: folding case where
/// Git found it ignores case, and Unicode normalization on macOS too.
pub fn name_key(path: &str, ignore_case: bool) -> String {
    if ignore_case {
        folded_name(path)
    } else if cfg!(target_os = "macos") {
        nfc(path)
    } else {
        path.to_owned()
    }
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
    let key = |path: &str| name_key(path, ignore_case);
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

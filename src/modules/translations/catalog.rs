//! The state of each public document's translation, against every set.

use std::collections::HashSet;
use std::fs;
use std::io;

use super::record::{self, Record, set_path};
use super::{UNTRANSLATED, translation_name};
use crate::base::digest::sha256;
use crate::base::posix_path::{join, normpath};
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
    /// The one in `set`.
    Matching {
        set: String,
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

    /// Why a record or a translation looked at could not be read, the first
    /// one: which translation applies is then not known.
    pub fn unread(&self) -> Option<&str> {
        let records = self.sets.iter().filter_map(|(_, r)| r.as_ref().err());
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

/// The catalog of the worktree at `top`, with the sidecar `store`, from the
/// files Git lists there: of every document, or only of those `wanted`
/// names.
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
    let excluded = untranslated(store)?;
    let wanted: Option<HashSet<&str>> = wanted.map(|w| w.iter().map(String::as_str).collect());
    let mut documents = Vec::new();
    for name in listed {
        if wanted.as_ref().is_none_or(|w| w.contains(name.as_str()))
            && let Some(digest) = digest(top, name)
        {
            documents.push((name.clone(), digest));
        }
    }
    let names = record::sets(store, own.as_deref()).map_err(Error::Unreadable)?;
    let sets = names
        .into_iter()
        .map(|name| {
            let record = record::load(store, &name);
            (name, record)
        })
        .collect();
    let mut catalog = Catalog {
        full_ref,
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
                    catalog.status(store, settings, &source, &digest)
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
    /// How the translation of a document that is not excluded stands, and the
    /// own set's one when it changed after its record and the status does not
    /// say so. Every set is looked at, also once one matches: what cannot be
    /// read is told.
    fn status(
        &mut self,
        store: &str,
        settings: &Translations,
        source: &str,
        digest: &str,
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
        let status = match (matching, modified, stale) {
            (Some(set), _, _) => Status::Matching { set },
            (_, Some(set), _) => Status::Modified { set },
            (_, _, Some(other)) => Status::Stale { other },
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

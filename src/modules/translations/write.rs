//! What writes the sets: the lock the commands hold while they do, and
//! `tr record`.

use std::fmt;
use std::fs::File;

use super::catalog::{as_listed, document, name_key, placement_problems, untranslated};
use super::record::{self, Entry, Record, set_path};
use super::{translation_name, unusable};
use crate::base::digest::{is_sha256, sha256};
use crate::fsx::{self, Component, Dir, Found, Mode, lock_exclusive};
use crate::git::{self, Git};
use crate::manifest::Translations;
use crate::markdown::structure_mismatch;
use crate::modules::handoff;

/// The lock in the sidecar's `.state/`, which the Python version takes too.
const LOCK: &str = "translations.lock";

/// Why a command wrote nothing.
#[derive(Debug)]
pub enum Error {
    Git(git::Error),
    Refused(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Git(e) => e.fmt(f),
            Error::Refused(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Error {}

impl From<git::Error> for Error {
    fn from(e: git::Error) -> Error {
        Error::Git(e)
    }
}

impl From<String> for Error {
    fn from(why: String) -> Error {
        Error::Refused(why)
    }
}

impl From<super::Error> for Error {
    fn from(e: super::Error) -> Error {
        match e {
            super::Error::Git(e) => Error::Git(e),
            super::Error::Unreadable(why) => Error::Refused(why),
        }
    }
}

/// The lock that a command holds while it writes translations or records,
/// so that two of them, also of the two versions, lose no entry.
#[must_use]
pub struct Writing {
    _file: File,
}

/// Takes the lock of the sidecar `store`, waiting for as long as another
/// command holds it. Its `translations/` and `.state/` must be ignored,
/// untracked directories there, which is checked again once it is taken.
pub fn writing(git: &Git, store: &str) -> Result<Writing, Error> {
    refuse_unusable(git, store)?;
    let path = format!("{store}/.state/{LOCK}");
    let file = Dir::open_under(store, &[Component::of(".state")], Some(PRIVATE))
        .and_then(|state| state.open_lockable(Component::of(LOCK), Mode::from_raw_mode(0o600)))
        .and_then(|file| lock_exclusive(&file).map(|()| file))
        .map_err(|e| format!("{path}: {e}"))?;
    refuse_unusable(git, store)?;
    Ok(Writing { _file: file })
}

const PRIVATE: Mode = Mode::from_raw_mode(0o700);

/// Refuses when the sidecar `store` takes no translation ([`unusable`]).
pub(super) fn refuse_unusable(git: &Git, store: &str) -> Result<(), Error> {
    match unusable(git, store)? {
        Some(why) => Err(Error::Refused(why)),
        None => Ok(()),
    }
}

/// `tr record`: records the translation of `source`, a path from the root
/// of the worktree at `top`, in the worktree's own set, as one made for the
/// version of it with the SHA-256 `source_sha`. Returns the line that says
/// so.
///
/// It refuses when the source is no longer that version, when the
/// translation's headings and fenced blocks differ from the source's, or
/// when the translation is another document's on disk. What it checked is
/// checked again just before the record is written.
pub fn record(
    git: &Git,
    top: &str,
    store: &str,
    settings: &Translations,
    source: &str,
    source_sha: &str,
) -> Result<String, Error> {
    if !is_sha256(source_sha) {
        let why = format!("--source-sha {source_sha}: not a SHA-256 in lowercase hex");
        return Err(Error::Refused(why));
    }
    let _lock = writing(git, store)?;
    let Some(full_ref) = handoff::current_branch(git, top)? else {
        let why =
            "HEAD is detached; translations are recorded per branch, so none is recorded here";
        return Err(Error::Refused(why.to_owned()));
    };
    let own = handoff::note_name(&full_ref);
    let suffix = &settings.suffix;
    let listed = super::listed(git, top)?;
    // As Git spells it, where the file system takes another spelling for it.
    let names = as_listed(top, &[source], &listed);
    let source = names[0].as_str();
    if !listed.iter().any(|name| name == source) || !document(top, source) {
        let why = "not a public document; git ls-files lists no such Markdown file";
        return Err(Error::Refused(format!("{source}: {why}")));
    }
    // Where the documents that take a translation would place theirs. The
    // source does, also when it is excluded: it is named.
    let excluded = untranslated(store)?;
    let placed: Vec<&str> = listed
        .iter()
        .map(String::as_str)
        .filter(|name| *name == source || (!excluded.contains(*name) && document(top, name)))
        .collect();
    let ignore_case = git.ignore_case(store)?;
    let name_max = fsx::name_max(store);
    if let Some(why) = placement_problems(&placed, suffix, ignore_case, name_max).remove(source) {
        return Err(Error::Refused(format!("{source}: {why}")));
    }
    let source_now = || -> Result<Vec<u8>, Error> {
        let read = fsx::read_regular(top, source).map_err(|e| format!("{top}/{source}: {e}"))?;
        let Found::File(data) = read else {
            let why = "the source changed since; gone. Update the translation to it first";
            return Err(Error::Refused(format!("{source}: {why}")));
        };
        let now = sha256(&data);
        if now != source_sha {
            let why = format!(
                "the source changed since; its SHA-256 is now {now}. Update the translation to it first"
            );
            return Err(Error::Refused(format!("{source}: {why}")));
        }
        Ok(data)
    };
    let original = source_now()?;
    let target = translation_name(source, suffix);
    let shown = set_path(store, &own, &target);
    let Some(translated) = record::read(store, &own, &target)? else {
        return Err(Error::Refused(format!("{shown}: no translation there")));
    };
    if let Some(mismatch) = structure_mismatch(&original, &translated) {
        let why = format!("the headings and fenced blocks differ from {source}: {mismatch}");
        return Err(Error::Refused(format!("{shown}: {why}")));
    }
    // A hard link, or a name the file system takes for another.
    if let Some(found) = record::stat(store, &own, &target) {
        for other in placed.iter().filter(|other| **other != source) {
            let path = translation_name(other, suffix);
            if record::stat(store, &own, &path).is_some_and(|there| there.same_file(&found)) {
                let other = set_path(store, &own, &path);
                return Err(Error::Refused(format!(
                    "{shown} is the same file as {other} on disk"
                )));
            }
        }
    }
    let mut saved = record::load(store, &own)?;
    if let Some(why) = record::foreign(store, &own, &saved, &full_ref) {
        return Err(Error::Refused(why));
    }
    saved.full_ref = Some(full_ref);
    let entry = Entry {
        source_sha256: source_sha.to_owned(),
        translation_sha256: sha256(&translated),
        lang: settings.lang.clone(),
        suffix: suffix.clone(),
    };
    enter(&mut saved, source, entry, ignore_case);
    // What was checked is still so just before the record says it: the
    // branch first, as asking Git takes the longest.
    refuse_another_branch(git, top, saved.full_ref.as_deref())?;
    source_now()?;
    if record::read(store, &own, &target)?.as_deref() != Some(&translated[..]) {
        return Err(Error::Refused(format!(
            "{shown} changed meanwhile; run the command again"
        )));
    }
    record::save(store, &own, &saved)?;
    Ok(format!("{shown} for {source} at {source_sha}"))
}

/// Refuses when the worktree at `top` is no longer on the branch `full_ref`
/// that a command started on.
pub(super) fn refuse_another_branch(
    git: &Git,
    top: &str,
    full_ref: Option<&str>,
) -> Result<(), Error> {
    if handoff::current_branch(git, top)?.as_deref() != full_ref {
        let why = "the branch changed meanwhile; run the command again";
        return Err(Error::Refused(why.to_owned()));
    }
    Ok(())
}

/// Puts `entry` in `record` for `source`, in place of the entries of other
/// sources whose translation is the same file, as the sidecar's file system
/// compares names.
pub(super) fn enter(record: &mut Record, source: &str, entry: Entry, ignore_case: bool) {
    let key = name_key(&translation_name(source, &entry.suffix), ignore_case);
    record.entries.retain(|other, there| {
        other == source || name_key(&translation_name(other, &there.suffix), ignore_case) != key
    });
    record.entries.insert(source.to_owned(), entry);
}

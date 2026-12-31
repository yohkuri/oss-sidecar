//! What writes the sets: the lock the commands hold while they do, and
//! `tr record`.

use std::fmt;
use std::fs::File;

use super::record::{self, Entry, set_name, set_path};
use super::{translation_name, unusable};
use crate::base::digest::{is_sha256, sha256};
use crate::fsx::{self, Component, Dir, Found, Mode, lock_exclusive};
use crate::git::{self, Git};
use crate::manifest::Translations;
use crate::markdown::structure_mismatch;
use crate::modules::handoff;

/// The lock in the sidecar's `.state/`.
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
/// so that two of them lose no entry.
#[must_use]
pub struct Writing {
    _file: File,
}

/// Takes the lock of the sidecar `store`, waiting for as long as another
/// command holds it. Its `translations/` and `.state/` must be ignored,
/// untracked directories there.
pub fn writing(git: &Git, store: &str) -> Result<Writing, Error> {
    refuse_unusable(git, store)?;
    let path = format!("{store}/.state/{LOCK}");
    let file = Dir::open_under(store, &[Component::of(".state")], Some(PRIVATE))
        .and_then(|state| state.open_lockable(Component::of(LOCK), Mode::from_raw_mode(0o600)))
        .and_then(|file| lock_exclusive(&file).map(|()| file))
        .map_err(|e| format!("{path}: {e}"))?;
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
/// It refuses when the source is no longer that version, when the translation
/// is blank and the source is not, or when its headings and fenced blocks
/// differ from the source's. What changes meanwhile differs from the digests in
/// the record.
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
    let own = set_name(&full_ref);
    let suffix = &settings.suffix;
    let listed = super::listed(git, top)?;
    let read = fsx::read_regular(top, source).map_err(|e| format!("{top}/{source}: {e}"))?;
    let (true, Found::File(original)) = (listed.iter().any(|name| name == source), read) else {
        let why = "not a public document; git ls-files lists no such Markdown file";
        return Err(Error::Refused(format!("{source}: {why}")));
    };
    let now = sha256(&original);
    if now != source_sha {
        let why = format!(
            "the source changed since; its SHA-256 is now {now}. Update the translation to it first"
        );
        return Err(Error::Refused(format!("{source}: {why}")));
    }
    let target = translation_name(source, suffix);
    let shown = set_path(store, &own, &target);
    let Some(translated) = record::read(store, &own, &target)? else {
        return Err(Error::Refused(format!("{shown}: no translation there")));
    };
    // As a write that failed leaves it. Without headings and fenced blocks in
    // the source, the check below would take it.
    let blank = |text: &[u8]| str::from_utf8(text).is_ok_and(|text| text.trim().is_empty());
    if blank(&translated) && !blank(&original) {
        return Err(Error::Refused(format!("{shown}: the translation is empty")));
    }
    if let Some(mismatch) = structure_mismatch(&original, &translated) {
        let why = format!("the headings and fenced blocks differ from {source}: {mismatch}");
        return Err(Error::Refused(format!("{shown}: {why}")));
    }
    let mut saved = record::load(store, &own)?;
    saved.full_ref = Some(full_ref);
    let entry = Entry {
        source_sha256: source_sha.to_owned(),
        translation_sha256: sha256(&translated),
        lang: settings.lang.clone(),
        suffix: suffix.clone(),
    };
    let mut line = format!("{shown} for {source} at {source_sha}");
    // Which a change of the source may leave right, so it is only told.
    if saved.entries.get(source).is_some_and(|former| {
        !former.is_for(source_sha, settings)
            && former.translation_sha256 == entry.translation_sha256
    }) {
        line += "; the translation is unchanged since it was recorded for another version, \
                 language or suffix";
    }
    saved.entries.insert(source.to_owned(), entry);
    record::save(store, &own, &saved)?;
    Ok(line)
}

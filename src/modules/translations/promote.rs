//! `tr promote`: copies the translations that match in other sets into the
//! worktree's own one, as a branch that was merged leaves them in its set.
//!
//! A file the own set has at that place is replaced only when it matches
//! an entry of the own record.

use super::catalog::{self, Catalog, Doc, State, Status};
use super::record::{self, Entry, set_path};
use super::write::{Error, refuse_unusable, writing};
use super::{UNTRANSLATED, record_command, report_unknown, translation_name};
use crate::base::posix_path::join;
use crate::fsx::Mode;
use crate::git::Git;
use crate::manifest::Translations;
use crate::report::{Action, Report};

/// The directories a translation needs, before the umask.
const MAKE: Mode = Mode::from_raw_mode(0o777);

/// What `tr promote` does with a document's translation.
pub enum Promotion<'c> {
    /// Nothing: no other set's translation applies, or the own set takes
    /// none.
    None,
    /// The own set's, at this path, stays: it differs from its record or has
    /// none.
    Kept(String),
    /// The translation in the set `from`, recorded as `entry`, goes to
    /// `target` in the own set `own`, in place of the one there, if any.
    Copy {
        from: &'c str,
        own: &'c str,
        entry: &'c Entry,
        target: String,
    },
}

/// What `tr promote` would do with the translation of `doc`, as the own
/// set's translation of it is now. An error says why that cannot be read.
pub fn promotion<'c>(
    catalog: &'c Catalog,
    store: &str,
    suffix: &str,
    doc: &'c Doc,
) -> Result<Promotion<'c>, String> {
    let State::Read {
        status: Status::Matching { set },
        ..
    } = &doc.state
    else {
        return Ok(Promotion::None);
    };
    let Some((own, record)) = catalog.own_record().ok().filter(|(own, _)| own != set) else {
        return Ok(Promotion::None);
    };
    let source = &doc.source;
    let entry = catalog
        .sets
        .iter()
        .find(|(name, _)| name == set)
        .and_then(|(_, record)| record.as_ref().ok()?.entries.get(source));
    let Some(entry) = entry else {
        return Ok(Promotion::None);
    };
    let target = translation_name(source, suffix);
    let there = record::digest(store, own, &target)?;
    // Only what a record vouches for may go.
    if let Some(there) = &there
        && *there != entry.translation_sha256
        && !record.holds(&target, there)
    {
        return Ok(Promotion::Kept(set_path(store, own, &target)));
    }
    Ok(Promotion::Copy {
        from: set,
        own,
        entry,
        target,
    })
}

/// Why `tr promote` copies nothing for the document `source` of `top`, now
/// with the SHA-256 `digest`, whose translation stands as `status`. Another
/// set's translation of the same version beside a matching own one, as after a
/// branch improved it, is named: which is better is not for the tool to say.
fn skipped(
    catalog: &Catalog,
    top: &str,
    store: &str,
    settings: &Translations,
    source: &str,
    digest: &str,
    status: &Status,
) -> String {
    if *status == Status::Excluded {
        return format!("listed in {UNTRANSLATED}");
    }
    let state = status.name();
    // Beside an own one that does not match, it would have been copied.
    let another = catalog.own_record().ok().and_then(|(own, record)| {
        let mine = record.entries.get(source)?;
        let (set, _) = catalog.sets.iter().find(|(set, record)| {
            let entry = record.as_ref().ok().and_then(|r| r.entries.get(source));
            entry.is_some_and(|entry| {
                entry.is_for(digest, settings)
                    && entry.translation_sha256 != mine.translation_sha256
                    && entry.is_intact(store, set, source)
            })
        })?;
        Some((own, set))
    });
    let Some((own, set)) = another else {
        return format!("{state}, with no translation in another set to promote");
    };
    let path = translation_name(source, &settings.suffix);
    format!(
        "{state}, but {} is another translation of this version; to use it, copy it to {}, then \
         run {}",
        set_path(store, set, &path),
        set_path(store, own, &path),
        record_command(digest, &join(top, source))
    )
}

/// `tr promote` in the worktree at `top`: copies the translations of the
/// documents `wanted` names, or of all, from the sets where they match
/// into the own one, and records them there. A dry run takes no lock and
/// changes nothing. A former translation, for another version of its source,
/// goes; run again, it copies what an earlier run did not record.
pub fn promote(
    git: &Git,
    top: &str,
    store: &str,
    settings: &Translations,
    wanted: &[String],
    report: &mut Report,
) -> Result<(), Error> {
    let _lock = if report.dry_run {
        refuse_unusable(git, store)?;
        None
    } else {
        Some(writing(git, store)?)
    };
    let listed = super::listed(git, top)?;
    let named = (!wanted.is_empty()).then_some(wanted);
    let catalog = catalog::catalog(git, top, store, settings, &listed, named)?;
    let (own, record) = catalog.own_record().map_err(|why| {
        let detached =
            "HEAD is detached; translations are recorded per branch, so nothing is promoted here";
        Error::Refused(why.unwrap_or(detached).to_owned())
    })?;
    report_unknown(&catalog, wanted, report);
    if let Some(why) = catalog.unread() {
        // Which translation applies is not known.
        let why = format!("{why}; nothing is promoted until it can be read");
        return Err(Error::Refused(why));
    }
    let mut saved = record.clone();
    for doc in &catalog.docs {
        let source = &doc.source;
        let (from, entry, target) = match promotion(&catalog, store, &settings.suffix, doc) {
            Ok(Promotion::Copy {
                from,
                entry,
                target,
                ..
            }) => (from, entry, target),
            Ok(Promotion::None) => {
                match &doc.state {
                    State::Unreadable(why) => {
                        report.unchecked("unreadable", format!("{source}: {why}"));
                    }
                    State::Read { digest, status, .. } if named.is_some() => {
                        let why = skipped(&catalog, top, store, settings, source, digest, status);
                        report.add("skipped", format!("{source}: {why}"));
                    }
                    State::Read { .. } => {}
                }
                continue;
            }
            Ok(Promotion::Kept(shown)) => {
                let why = "differs from its record or has none; move it aside to promote";
                report.problem("kept", format!("{shown} {why}"));
                continue;
            }
            Err(why) => {
                report.problem("kept", why);
                continue;
            }
        };
        let shown = set_path(store, own, &target);
        if !report.dry_run {
            let Some(data) = record::read(store, from, &target)? else {
                continue; // Gone since the catalog was made.
            };
            record::parent(store, own, &target, Some(MAKE))
                .and_then(|(dir, name)| dir.replace(name, &data))
                .map_err(|e| format!("{shown}: {e}"))?;
            saved.entries.insert(source.clone(), entry.clone());
        }
        let copied = set_path(store, from, &target);
        report.did(Action::Copied, format!("{copied} to {shown}"));
    }
    if saved != *record {
        saved.full_ref.clone_from(&catalog.full_ref);
        record::save(store, own, &saved)?;
    }
    Ok(())
}

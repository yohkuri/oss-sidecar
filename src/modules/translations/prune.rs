//! `tr prune`: deletes the translations of the sets that no branch of the
//! clone derives, where another set keeps an identical copy, or, for one of
//! another version of its source, the translation of the worktree's version.
//! It lists the rest.
//!
//! What it checked is not checked again just before it deletes, so an edit
//! made meanwhile may be lost: a translation can be made again from its
//! source.

use std::collections::HashSet;
use std::io;

use super::record::{self, DIR, Entry, RECORD, Record, set_dir, set_path};
use super::write::{Error, refuse_unusable, writing};
use super::{catalog, translation_name};
use crate::fsx::{Component, Dir, FileType};
use crate::git::Git;
use crate::manifest::Translations;
use crate::modules::handoff;
use crate::report::{Action, Report};

/// `tr prune` in the clone of the worktree at `top`. A dry run takes no lock
/// and changes nothing.
pub fn prune(
    git: &Git,
    top: &str,
    store: &str,
    settings: &Translations,
    report: &mut Report,
) -> Result<(), Error> {
    let _lock = if report.dry_run {
        refuse_unusable(git, store)?;
        None
    } else {
        Some(writing(git, store)?)
    };
    let live = handoff::branch_note_names(git, top)?;
    let names = record::sets(store, None)?;
    if names.iter().all(|name| live.contains(name)) {
        let why = "every set belongs to a branch of this clone";
        report.add("ok", format!("{store}/{DIR}/: {why}"));
        return Ok(());
    }
    // Where a copy may be kept: the live sets first, then the pruned ones,
    // each in byte order of the names.
    let mut records = Vec::new();
    let mut to_prune = Vec::new();
    for name in &names {
        let is_pruned = !live.contains(name);
        match record::load(store, name) {
            Ok(record) if is_pruned => to_prune.push((name.as_str(), record)),
            Ok(record) => records.push((name.as_str(), record)),
            Err(why) if is_pruned => {
                report.unchecked("unreadable", format!("{why}; the set is kept"))
            }
            Err(why) => report.unchecked(
                "unreadable",
                format!("{why}; its translations do not count as kept copies"),
            ),
        }
    }
    let first = records.len();
    records.extend(to_prune);
    for (i, (name, record)) in records.iter().enumerate().skip(first) {
        let pruning = Pruning {
            top,
            store,
            settings,
            kept: &records[..i],
        };
        pruning.set(name, record, report)?;
    }
    Ok(())
}

/// What `tr prune` knows while it prunes a set.
struct Pruning<'r> {
    /// The worktree whose documents tell which version is the current one.
    top: &'r str,
    store: &'r str,
    settings: &'r Translations,
    /// The sets whose copies count, with their records: the live ones,
    /// then those pruned before.
    kept: &'r [(&'r str, Record)],
}

impl Pruning<'_> {
    /// Prunes the set `name`, whose record is `record`.
    fn set(&self, name: &str, record: &Record, report: &mut Report) -> Result<(), Error> {
        let store = self.store;
        let target = |(source, entry): (&String, &Entry)| translation_name(source, &entry.suffix);
        let keep = |path: &str, why: &str, report: &mut Report| {
            let shown = set_path(store, name, path);
            let then = "remove it by hand if you do not need it";
            report.problem("kept", format!("{shown}: {why}; {then}"));
        };
        // The sources whose translation goes, also in a dry run.
        let mut removed = HashSet::new();
        for (source, entry) in &record.entries {
            let target = target((source, entry));
            let shown = set_path(store, name, &target);
            let there = match record::digest(store, name, &target) {
                Ok(there) => there,
                Err(why) => {
                    report.unchecked("unreadable", format!("{why}; it is kept"));
                    continue;
                }
            };
            let Some(there) = there else {
                let why = "gone; its entry in the set's record is dropped";
                report.did(Action::Dropped, format!("{shown}: {why}"));
                removed.insert(source);
                continue;
            };
            if there != entry.translation_sha256 {
                keep(&target, "changed after its record", report);
                continue;
            }
            let Some(why) = self.redundant(source, entry) else {
                // What `tr promote` does not copy, a later prune may delete.
                let out = format!("copy it out of {DIR}/");
                let then = match entry.is_current(self.settings) {
                    true => format!(
                        "try {} tr promote with its document named, on a branch whose source it \
                         matches, or {out} if there is none",
                        crate::NAME
                    ),
                    false => {
                        format!("{out}, since it has another language or suffix than the manifest")
                    }
                };
                let why = format!("no other set keeps this translation; to keep it, {then}");
                keep(&target, &why, report);
                continue;
            };
            if !report.dry_run
                && let Err(e) = record::parent(store, name, &target, None)
                    .and_then(|(dir, file)| dir.unlink(file))
            {
                report.problem("kept", format!("{shown}: {e}"));
                continue;
            }
            report.did(Action::Removed, format!("{shown}, {why}"));
            removed.insert(source);
        }
        let shown = set_dir(store, name);
        // A dry run keeps the entries it would remove, as their files.
        let recorded: HashSet<String> = record
            .entries
            .iter()
            .filter(|(source, _)| report.dry_run || !removed.contains(source))
            .map(target)
            .collect();
        let mut found = Found::default();
        let part = set_part(name)?;
        let walked = Dir::open_under(store, &[Component::of(DIR), part], None)
            .and_then(|dir| walk(&dir, "", !report.dry_run, &mut found));
        let mut left = record.entries.len() > removed.len();
        if let Err(e) = walked {
            report.unchecked("unreadable", format!("{shown}/: {e}; it is kept"));
            left = true;
        }
        for path in found.files.iter().filter(|path| *path != RECORD) {
            if !recorded.contains(path) {
                keep(path, "not in the set's record", report);
                left = true;
            }
        }
        for path in &found.odd {
            let why = "not a regular file or directory, or could not be read";
            keep(path, why, report);
            left = true;
        }
        if !left {
            if !report.dry_run
                && let Err(e) = remove_set(store, part)
            {
                report.problem("kept", format!("{shown}/: {e}"));
            } else {
                report.did(Action::Removed, format!("{shown}/"));
                return Ok(());
            }
        }
        if report.dry_run || removed.is_empty() {
            return Ok(());
        }
        let mut saved = record.clone();
        saved.entries.retain(|source, _| !removed.contains(source));
        record::save(store, name, &saved).map_err(Error::Refused)
    }

    /// Why the translation of `source` that `entry` records may go: a set
    /// whose copies count has one that matches in the worktree, where `entry`
    /// is for another version, language or suffix, or it keeps the same one.
    /// The first is asked first, since a dry run still finds the copies that
    /// it removes from other pruned sets.
    fn redundant(&self, source: &str, entry: &Entry) -> Option<String> {
        if let Some(Ok(now)) = catalog::digest(self.top, source)
            && !entry.is_for(&now, self.settings)
            && let Some(set) = self.keeper(source, |other| other.is_for(&now, self.settings))
        {
            return Some(format!("since {set} has the current version's"));
        }
        let set = self.keeper(source, |other| other == entry)?;
        Some(format!("which {set} keeps"))
    }

    /// The first set of those whose copies count whose record has an entry for
    /// `source` that is `wanted`, and whose translation is still what that
    /// entry says.
    fn keeper(&self, source: &str, wanted: impl Fn(&Entry) -> bool) -> Option<&str> {
        let mut kept = self.kept.iter();
        let found = kept.find(|(set, record)| {
            let entry = record.entries.get(source).filter(|entry| wanted(entry));
            entry.is_some_and(|entry| entry.is_intact(self.store, set, source))
        });
        found.map(|(set, _)| *set)
    }
}

/// The set's name as one plain name.
fn set_part(name: &str) -> Result<Component<'_>, Error> {
    Component::new(name).ok_or_else(|| Error::Refused(format!("{name}: not a plain name")))
}

/// What is in a set, as paths from its root.
#[derive(Default)]
struct Found {
    files: Vec<String>,
    /// What is neither a regular file nor a directory, or could not be read.
    odd: Vec<String>,
}

/// Adds what is below `dir` to `found`, its paths after `prefix`, and with
/// `remove`, removes the empty directories there. Returns whether `dir` is
/// empty then.
fn walk(dir: &Dir, prefix: &str, remove: bool, found: &mut Found) -> io::Result<bool> {
    let mut empty = true;
    for name in dir.names()? {
        let path = format!("{prefix}{name}");
        let part = Component::of(&name);
        match dir.stat_nofollow(part).map(|stat| stat.kind()) {
            Ok(FileType::Directory) => {
                let below = format!("{path}/");
                match dir
                    .child(part, None)
                    .and_then(|child| walk(&child, &below, remove, found))
                {
                    Ok(true) if remove && dir.remove_dir(part).is_ok() => continue,
                    Ok(_) => {}
                    Err(_) => found.odd.push(path),
                }
            }
            Ok(FileType::RegularFile) => found.files.push(path),
            _ => found.odd.push(path),
        }
        empty = false;
    }
    Ok(empty)
}

/// Removes the set `part`, with its record, once nothing else is in it.
fn remove_set(store: &str, part: Component) -> io::Result<()> {
    let sets = Dir::open_under(store, &[Component::of(DIR)], None)?;
    match sets.child(part, None)?.unlink(Component::of(RECORD)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    sets.remove_dir(part)
}

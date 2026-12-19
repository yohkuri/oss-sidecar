//! `tr prune`: deletes the translations of the sets that no branch of the
//! clone derives, where another set keeps an identical copy, and lists the
//! rest.
//!
//! What it checked is not checked again just before it deletes, so an edit
//! made meanwhile may be lost: a translation can be made again from its
//! source.

use std::collections::{HashMap, HashSet};
use std::io;

use super::catalog::name_key;
use super::record::{self, DIR, Entry, RECORD, Record, set_dir, set_path, unmatched_sets};
use super::translation_name;
use super::write::{Error, refuse_unusable, writing};
use crate::base::digest::sha256;
use crate::fsx::{self, Component, Dir, FileType};
use crate::git::Git;
use crate::modules::handoff;
use crate::report::{Action, Report};

/// `tr prune` in the clone of the worktree at `top`. A dry run takes no lock
/// and changes nothing.
pub fn prune(git: &Git, top: &str, store: &str, report: &mut Report) -> Result<(), Error> {
    let _lock = if report.dry_run {
        refuse_unusable(git, store)?;
        None
    } else {
        Some(writing(git, store)?)
    };
    let live = handoff::branch_note_names(git, top)?;
    let names = record::sets(store, None)?;
    let pruned = unmatched_sets(store, &names, &live);
    if pruned.is_empty() {
        let why = "every set belongs to a branch of this clone";
        report.add("ok", format!("{store}/{DIR}/: {why}"));
        return Ok(());
    }
    let mut records = Vec::new();
    for name in &names {
        let is_pruned = pruned.contains(&name.as_str());
        match record::load(store, name) {
            Ok(record) => records.push((name.as_str(), record, is_pruned)),
            Err(why) if is_pruned => {
                report.unchecked("unreadable", format!("{why}; the set is kept"))
            }
            Err(why) => report.unchecked(
                "unreadable",
                format!("{why}; its translations do not count as kept copies"),
            ),
        }
    }
    // Where a copy may be kept: the live sets first, then the pruned ones.
    records.sort_by_key(|(_, _, is_pruned)| *is_pruned);
    let pruning = Pruning {
        store,
        ignore_case: git.ignore_case(store)?,
        records: &records,
    };
    for (name, record, is_pruned) in &records {
        if *is_pruned {
            pruning.set(name, record, report)?;
        }
    }
    Ok(())
}

/// What `tr prune` knows of the sets.
struct Pruning<'r> {
    store: &'r str,
    ignore_case: bool,
    /// Each set whose record was read, with it and whether it is pruned:
    /// the live ones first, each part in byte order of the names.
    records: &'r [(&'r str, Record, bool)],
}

impl Pruning<'_> {
    /// Prunes the set `name`, whose record is `record`.
    fn set(&self, name: &str, record: &Record, report: &mut Report) -> Result<(), Error> {
        let store = self.store;
        let key = |path: &str| name_key(path, self.ignore_case);
        let target = |(source, entry): (&String, &Entry)| translation_name(source, &entry.suffix);
        let mut named: HashMap<String, usize> = HashMap::new();
        for target in record.entries.iter().map(target) {
            *named.entry(key(&target)).or_default() += 1;
        }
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
                report.problem("kept", format!("{shown}: changed after its record"));
                continue;
            }
            if named[&key(&target)] > 1 {
                let why = "another entry of the set's record names the same file";
                report.problem("kept", format!("{shown}: {why}"));
                continue;
            }
            let Some(keeper) = self.keeper(name, source, entry, &target) else {
                let why = "no other set keeps this translation";
                report.problem("kept", format!("{shown}: {why}"));
                continue;
            };
            if !report.dry_run
                && let Err(e) = record::parent(store, name, &target, None)
                    .and_then(|(dir, file)| dir.unlink(file))
            {
                report.problem("kept", format!("{shown}: {e}"));
                continue;
            }
            report.did(Action::Removed, format!("{shown}, which {keeper} keeps"));
            removed.insert(source);
        }
        let shown = set_dir(store, name);
        // A dry run keeps the entries it would remove, as their files.
        let recorded: HashSet<String> = record
            .entries
            .iter()
            .filter(|(source, _)| report.dry_run || !removed.contains(source))
            .map(|entry| key(&target(entry)))
            .collect();
        let mut found = Found::default();
        let walked = Dir::open_under(store, &[Component::of(DIR), set_part(name)?], None)
            .and_then(|dir| walk(&dir, "", !report.dry_run, &mut found));
        let mut left = record.entries.len() > removed.len();
        if let Err(e) = walked {
            report.unchecked("unreadable", format!("{shown}/: {e}; it is kept"));
            left = true;
        }
        for path in found.files.iter().filter(|path| *path != RECORD) {
            if !recorded.contains(&key(path)) {
                let why = "not in the set's record";
                report.problem("kept", format!("{}: {why}", set_path(store, name, path)));
                left = true;
            }
        }
        for path in &found.odd {
            let why = "not a regular file or directory, or could not be read";
            report.problem("kept", format!("{}: {why}", set_path(store, name, path)));
            left = true;
        }
        if !left {
            match if report.dry_run {
                Ok(())
            } else {
                remove_set(store, name)
            } {
                Ok(()) => {
                    report.did(Action::Removed, format!("{shown}/"));
                    return Ok(());
                }
                Err(e) => report.problem("kept", format!("{shown}/: {e}")),
            }
        }
        if report.dry_run || removed.is_empty() {
            return Ok(());
        }
        let mut saved = record.clone();
        saved.entries.retain(|source, _| !removed.contains(source));
        record::save(store, name, &saved).map_err(Error::Refused)
    }

    /// The first set after the live ones and those pruned before `name`
    /// whose record holds `entry` for `source`, and whose translation at
    /// `target` is still what the entry says.
    fn keeper(&self, name: &str, source: &str, entry: &Entry, target: &str) -> Option<&str> {
        let candidates = self.records.iter().filter(|(other, record, is_pruned)| {
            (!is_pruned || *other < name) && record.entries.get(source) == Some(entry)
        });
        candidates.map(|(other, ..)| *other).find(|other| {
            let path = format!("{DIR}/{other}/{target}");
            fsx::read_settled(self.store, &path)
                .is_some_and(|data| sha256(&data) == entry.translation_sha256)
        })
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

/// Removes the set `name`, with its record, once nothing else is in it.
fn remove_set(store: &str, name: &str) -> io::Result<()> {
    let part = Component::new(name).ok_or(io::ErrorKind::InvalidFilename)?;
    let sets = Dir::open_under(store, &[Component::of(DIR)], None)?;
    match sets.child(part, None)?.unlink(Component::of(RECORD)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    sets.remove_dir(part)
}

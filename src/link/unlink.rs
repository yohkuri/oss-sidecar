//! `unlink`: takes the link away, and with it what the tool made in every
//! worktree of the clone, from the ownership records alone, so that it also
//! works after the sidecar moved or was deleted, and again after it was cut
//! off. See "Unlinking" in docs/design.md.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;

use super::Checkout;
use super::connect::settings_failed;
use crate::base::posix_path::{basename, dirname, join};
use crate::connection::settings::{self, CODEX_DENY, Change, DENY, Entries, Settings};
use crate::connection::standing::{self, Paths, Standing, standing};
use crate::connection::{codex, exclude, gemini};
use crate::fsx::{path_kind, same_path};
use crate::git::{Git, NoWorktree};
use crate::ownership::{self, Entry, Records, text};
use crate::report::Report;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The tool's keys in the clone's Git config: the link, and what goes with
/// it.
const KEYS: &str = r"^oss-sidecar\.";

/// The path of each item in a worktree, as Git is asked about it and as the
/// clone's exclude file has it after a slash.
const PATHS: [&str; 3] = [gemini::PATH, codex::PATH, settings::PATH];

/// A worktree whose directory is there and is that worktree.
struct Tree {
    top: String,
    /// As the records are loaded by.
    git_dir: String,
}

/// Unlinks the clone of the worktree at `top`, or with `report.dry_run`
/// tells what it would do and changes nothing. `home` is the user's home
/// directory.
///
/// What was done goes to `report`, also before an error stops it. Running
/// it again goes on from there.
pub fn unlink(git: &Git, home: &str, top: &str, report: &mut Report) -> Result<()> {
    let common_dir = git.common_dir(top)?;
    {
        // A dry run does not even make the lock's file.
        let _lock = (!report.dry_run)
            .then(|| ownership::lock(&common_dir))
            .transpose()?;
        let checkout = Checkout::with(git, top, common_dir)?;
        // All of them before anything is changed, so that one that cannot
        // be read stops the command first.
        let git_dirs = recorded(&checkout.common_dir)?;
        let records = Records::load(&checkout.common_dir, git_dirs.iter().map(String::as_str))?;
        // First, so that the hooks stop injecting and repairing.
        for key in git.config_names(top, KEYS)? {
            if !report.dry_run {
                git.config_unset(top, &key)?;
            }
            report.add("unset", key);
        }
        let per_worktree = match &checkout.main {
            Some(main) => settings::per_worktree(main, home)?,
            None => true,
        };
        let trees = reachable(git, &checkout, &records, report)?;
        let mut unlinking = Unlinking {
            git,
            common_dir: &checkout.common_dir,
            trees,
            records,
            report,
            kept: BTreeMap::new(),
            gone: BTreeSet::new(),
            main_known: checkout.main.is_some(),
        };
        unlinking.items()?;
        unlinking.settings(per_worktree)?;
        unlinking.exclude()?;
        let moved: Vec<String> = unlinking
            .records
            .common()
            .moved()
            .map(str::to_owned)
            .collect();
        if !unlinking.report.dry_run {
            unlinking.records.close()?;
        }
        for path in moved {
            let note = format!("moved aside earlier, still in the sidecar: {path}");
            unlinking.report.add("note", note);
        }
    }
    stashed(git, top, report);
    let note = "Codex sessions resumed later keep the sidecar grant they started with";
    report.add("note", note);
    Ok(())
}

/// The Git directories of the clone that may hold a record: the common one
/// and that of each linked worktree, also one whose worktree is gone.
fn recorded(common_dir: &str) -> io::Result<Vec<String>> {
    let mut git_dirs = vec![common_dir.to_owned()];
    let base = join(common_dir, "worktrees");
    let entries = match fs::read_dir(&base) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(git_dirs),
        entries => entries.map_err(|e| io::Error::new(e.kind(), format!("{base}: {e}")))?,
    };
    let mut linked = Vec::new();
    for entry in entries {
        let entry = entry?;
        // Not one beside them, such as a .DS_Store.
        if entry.file_type()?.is_dir()
            && let Some(name) = entry.file_name().to_str()
        {
            linked.push(join(&base, name));
        }
    }
    linked.sort();
    git_dirs.extend(linked);
    Ok(git_dirs)
}

/// The worktrees whose directory is there and is that worktree, each with
/// the Git directory of its record.
fn reachable(
    git: &Git,
    checkout: &Checkout,
    records: &Records,
    report: &mut Report,
) -> Result<Vec<Tree>> {
    let mut found = Vec::new();
    for (index, listed) in checkout.worktrees.iter().enumerate() {
        let main = index == 0;
        let path = if main {
            checkout.main.as_deref()
        } else {
            Some(listed.path.as_str())
        };
        // One whose root is not known from here keeps its record.
        let Some(path) = path else { continue };
        let common = &checkout.common_dir;
        let git_dir = match git.worktree_at(path, common, main.then_some(common))? {
            Ok(git_dir) => git_dir,
            // Its record says what it keeps.
            Err(NoWorktree::Missing) => continue,
            Err(why) => {
                report.problem("skipped", format!("{path}: {why}"));
                continue;
            }
        };
        let same = |recorded: &&str| same_path(recorded, &git_dir).unwrap_or(false);
        if let Some(recorded) = records.git_dirs().find(same) {
            found.push(Tree {
                top: path.to_owned(),
                git_dir: recorded.to_owned(),
            });
        }
    }
    Ok(found)
}

/// Where a settings entry of the record is.
enum Place {
    /// In the worktree `trees[index]`.
    In(usize),
    /// Its worktree was removed, and the file with it.
    Removed,
    Unknown,
}

/// What `unlink` takes away, once everything has been read.
struct Unlinking<'a> {
    git: &'a Git<'a>,
    common_dir: &'a str,
    trees: Vec<Tree>,
    records: Records,
    report: &'a mut Report,
    /// The items left, and the settings that keep entries of the tool's,
    /// as [`PATHS`] has them, by the Git directory of their worktree.
    kept: BTreeMap<String, BTreeSet<&'static str>>,
    /// What is gone, or would be.
    gone: BTreeSet<String>,
    /// Whether the main worktree's root is known from here.
    main_known: bool,
}

impl Unlinking<'_> {
    /// Removes the items that are still the tool's, in each worktree that
    /// can be reached.
    fn items(&mut self) -> Result<()> {
        // Only what the record says decides whose an item is. Without a
        // sidecar named there, a .codex/ left pending is the tool's only
        // when it is empty.
        let store = self.records.common().store().unwrap_or_default().to_owned();
        let git_dirs: Vec<String> = self.records.git_dirs().map(str::to_owned).collect();
        for git_dir in git_dirs {
            let items: Vec<Entry> = self.records.worktree(&git_dir).items().cloned().collect();
            if items.is_empty() {
                continue;
            }
            let Some(index) = self.trees.iter().position(|tree| tree.git_dir == git_dir) else {
                self.unreachable(&git_dir, &items);
                continue;
            };
            for item in items {
                let top = self.trees[index].top.clone();
                let (path, gone) = match text(&item, "path") {
                    Some(gemini::PATH) => (gemini::PATH, self.gemini(&top, &item, &store)?),
                    Some(codex::NAME) => (codex::PATH, self.codex(&top, &item, &store)?),
                    other => {
                        let other = other.unwrap_or_default();
                        let why = "an item this version does not know; its record keeps it";
                        self.report
                            .problem("kept", format!("{top}: {other}: {why}"));
                        for path in PATHS {
                            self.keep(&git_dir, path);
                        }
                        continue;
                    }
                };
                if gone {
                    if !self.report.dry_run {
                        let item = text(&item, "path").unwrap_or_default();
                        self.records
                            .change_worktree(&git_dir, |record| record.drop_item(item))?;
                    }
                } else {
                    self.keep(&git_dir, path);
                }
            }
        }
        Ok(())
    }

    /// Keeps what the record of a worktree that cannot be reached lists,
    /// with all that may hide it.
    fn unreachable(&mut self, git_dir: &str, items: &[Entry]) {
        let count = items.len();
        let why = match (git_dir == self.common_dir, self.main_known) {
            (true, false) => {
                "the main worktree is not known from here, as with a separate Git directory, \
                 so run unlink there"
            }
            (true, true) => "the main worktree cannot be reached; run unlink again once it is back",
            (false, _) => {
                "no worktree that can be reached has this Git directory; if its worktree is \
                 gone for good, run git worktree prune, and unlink again"
            }
        };
        let what = format!("its record keeps {count} item(s)");
        self.report
            .problem("kept", format!("{git_dir}: {why}; {what}"));
        for path in PATHS {
            self.keep(git_dir, path);
        }
    }

    fn keep(&mut self, git_dir: &str, path: &'static str) {
        self.kept
            .entry(git_dir.to_owned())
            .or_default()
            .insert(path);
    }

    /// Whether the tool may remove its item at `path`, still ignored and
    /// untracked as Git says right now; otherwise it says why not.
    fn may_remove(&mut self, path: &str, top: &str, paths: Paths) -> bool {
        let why = match standing(self.git, top, paths) {
            Ok(Standing::Ignored) => return true,
            Ok(Standing::Tracked) => "the project tracks it now",
            Ok(Standing::Shown) => "a .gitignore rule keeps Git from ignoring it now",
            Ok(Standing::Blocked) => "something else is in the way now",
            Err(e) => {
                self.report.unchecked("error", format!("{path}: {e}"));
                return false;
            }
        };
        self.report
            .problem("kept", format!("{path}: {why}; left alone"));
        false
    }

    /// Reports an item that could not be removed.
    fn failed(&mut self, path: &str, e: &io::Error) -> bool {
        self.report.unchecked("error", format!("{path}: {e}"));
        false
    }

    /// Removes the tool's `GEMINI.md` in the worktree at `top`, and returns
    /// whether it is gone.
    fn gemini(&mut self, top: &str, item: &Entry, store: &str) -> Result<bool> {
        let path = join(top, gemini::PATH);
        let current = match gemini::inspect(top, Some(item), store) {
            Err(e) => return Ok(self.failed(&path, &e)),
            Ok(gemini::State::Absent) => return Ok(true),
            Ok(gemini::State::Ours) => gemini::target(store),
            Ok(gemini::State::Stale { current }) => current,
            Ok(gemini::State::Used | gemini::State::Foreign) => {
                let why = "no longer the tool's; left alone";
                self.report.problem("changed", format!("{path}: {why}"));
                return Ok(false);
            }
        };
        if !self.may_remove(&path, top, standing::GEMINI) {
            return Ok(false);
        }
        // What is there after Git was asked may be another's.
        if !self.report.dry_run
            && let Err(e) = gemini::remove(&path, &current)
        {
            return Ok(self.failed(&path, &e));
        }
        self.report.add("removed", path.as_str());
        self.gone.insert(path);
        Ok(true)
    }

    /// Removes the tool's `.codex/` in the worktree at `top`, or its
    /// `config.toml` where others put files beside it, and returns whether
    /// the directory is gone.
    fn codex(&mut self, top: &str, item: &Entry, store: &str) -> Result<bool> {
        let path = join(top, codex::PATH);
        let ours = match codex::inspect(top, Some(item), store, None) {
            Err(e) => return Ok(self.failed(&path, &e)),
            Ok(codex::State::Absent) => return Ok(true),
            Ok(codex::State::Ours(ours)) => ours,
            Ok(codex::State::NotADirectory | codex::State::Used | codex::State::Foreign) => {
                let why = "replaced since the tool made it; left alone";
                self.report.problem("changed", format!("{path}: {why}"));
                return Ok(false);
            }
        };
        if !self.may_remove(&path, top, standing::CODEX) {
            return Ok(false);
        }
        match self.remove_codex(top, &ours) {
            Err(e) => Ok(self.failed(&path, &e)),
            Ok(gone) => Ok(gone),
        }
    }

    fn remove_codex(&mut self, top: &str, ours: &codex::Ours) -> io::Result<bool> {
        let config = join(top, codex::CONFIG_PATH);
        match ours.config()? {
            codex::Config::Missing => {}
            codex::Config::Current | codex::Config::Stale => {
                if !self.report.dry_run {
                    ours.remove_config()?;
                }
                self.report.add("removed", config);
            }
            codex::Config::Changed => {
                let why = "changed since the tool wrote it; left alone";
                self.report.problem("changed", format!("{config}: {why}"));
                return Ok(false);
            }
        }
        let path = join(top, codex::PATH);
        let extra = ours.extra()?;
        if !extra.is_empty() {
            let why = format!("holds files the tool did not write ({})", extra.join(", "));
            self.report.problem("kept", format!("{path}: {why}"));
            return Ok(false);
        }
        if !self.report.dry_run {
            fs::remove_dir(join(top, codex::NAME))?;
        }
        self.report.add("removed", path.as_str());
        self.gone.insert(path);
        Ok(true)
    }

    /// Takes the tool's entries out of each settings file it edited. The
    /// deny for `.codex/` stays while a `.codex/` of the tool's that Claude
    /// Code may edit by that file stays.
    fn settings(&mut self, per_worktree: bool) -> Result<()> {
        let entries = self.records.common().shared();
        let entries = entries.filter(|entry| text(entry, "kind") == Some("settings"));
        let entries: Vec<Entry> = entries.cloned().collect();
        for entry in entries {
            let id = text(&entry, "id").unwrap_or_default().to_owned();
            let file = text(&entry, "file").unwrap_or(settings::PATH).to_owned();
            let recorded = text(&entry, "git_dir").unwrap_or_default().to_owned();
            let (left, git_dir) = match self.place(&entry) {
                Place::Removed => (None, recorded),
                Place::Unknown => {
                    let why = "its worktree cannot be reached; the record keeps the entries";
                    self.report.problem("kept", format!("{file}: {why}"));
                    (Some(entry), recorded)
                }
                Place::In(index) => {
                    let Tree { top, git_dir } = &self.trees[index];
                    let (top, git_dir) = (top.clone(), git_dir.clone());
                    let codex_kept = |kept: &BTreeSet<&str>| kept.contains(codex::PATH);
                    let deny = if per_worktree {
                        self.kept.get(&git_dir).is_some_and(codex_kept)
                    } else {
                        self.kept.values().any(codex_kept)
                    };
                    (self.clean_settings(&top, entry, deny)?, git_dir)
                }
            };
            if left.is_some() {
                self.keep(&git_dir, settings::PATH);
            }
            if !self.report.dry_run {
                self.records.change_common(|record| match left {
                    Some(left) => record.put_shared(&id, left),
                    None => record.drop_shared(&id),
                })?;
            }
        }
        Ok(())
    }

    /// The worktree whose settings the entry is of. One whose Git directory
    /// and file are both gone was removed, or with the main one, moved.
    fn place(&self, entry: &Entry) -> Place {
        let Some(git_dir) = text(entry, "git_dir") else {
            return Place::Unknown;
        };
        let same = |tree: &Tree| same_path(&tree.git_dir, git_dir).unwrap_or(false);
        if let Some(index) = self.trees.iter().position(same) {
            return Place::In(index);
        }
        let gone = |path: Option<&str>| {
            path.is_some_and(|path| path_kind(path).is_ok_and(|kind| kind.is_none()))
        };
        if !gone(Some(git_dir)) || !gone(text(entry, "file")) {
            return Place::Unknown;
        }
        if basename(dirname(git_dir)) == "worktrees" {
            return Place::Removed;
        }
        let main = self
            .trees
            .iter()
            .position(|tree| tree.git_dir == self.common_dir);
        main.map_or(Place::Unknown, Place::In)
    }

    /// Takes the tool's entries out of the settings of the worktree at
    /// `top`, but with `deny` the rule against editing `.codex/`, and
    /// returns what the record is to keep of `entry`.
    fn clean_settings(&mut self, top: &str, entry: Entry, deny: bool) -> Result<Option<Entry>> {
        let added = entry.get("added").cloned().unwrap_or_default();
        let mut remove: Entries = serde_json::from_value(added).unwrap_or_default();
        let mut left = Entries::new();
        if let Some(denied) = remove.get_mut(DENY).filter(|_| deny)
            && denied.iter().any(|rule| rule == CODEX_DENY)
        {
            denied.retain(|rule| rule != CODEX_DENY);
            left.insert(DENY.to_owned(), vec![CODEX_DENY.to_owned()]);
        }
        let made = |key: &str| entry.get(key).and_then(|made| made.as_bool()) == Some(true);
        let change = Change {
            remove,
            delete_if_empty: made("created_file") && left.is_empty(),
            ..Change::default()
        };
        let settings = match Settings::open(top) {
            Err(e) => {
                settings_failed(self.report, &e);
                return Ok(Some(entry));
            }
            Ok(settings) => settings,
        };
        let path = settings.path().to_owned();
        let mut changed = match settings.preview(&change) {
            Err(e) => {
                settings_failed(self.report, &e);
                return Ok(Some(entry));
            }
            Ok(changed) => changed,
        };
        if !changed.is_empty() || changed.deleted {
            if !self.may_remove(&path, top, standing::SETTINGS) {
                return Ok(Some(entry));
            }
            if !self.report.dry_run {
                changed = match settings.apply(&change) {
                    Err(e) => {
                        settings_failed(self.report, &e);
                        return Ok(Some(entry));
                    }
                    Ok(changed) => changed,
                };
            }
        }
        for (list, entries) in &changed.removed {
            for removed in entries {
                self.report
                    .add("dropped", format!("{list} {removed} from {path}"));
            }
        }
        if changed.deleted {
            self.report.add("removed", path.as_str());
            self.gone.insert(path.clone());
        }
        let file_gone = changed.deleted || !changed.existed;
        if file_gone && left.is_empty() && made("created_dir") && !self.report.dry_run {
            match settings.remove_empty_directory() {
                Err(e) => self.report.unchecked("error", e.to_string()),
                Ok(true) => self.report.add("removed", format!("{}/", dirname(&path))),
                Ok(false) => {}
            }
        }
        if left.is_empty() || !changed.existed {
            return Ok(None);
        }
        let mut entry = entry;
        let left = serde_json::to_value(left).expect("lists of strings");
        entry.insert("added".to_owned(), left);
        Ok(Some(entry))
    }

    /// Takes the tool's patterns out of the clone's exclude file, but those
    /// that still hide something left behind, the tool's or not. When
    /// nothing of the tool's is left, the block's marks go, and the lines
    /// left in it are the user's.
    fn exclude(&mut self) -> Result<()> {
        let mut still: BTreeSet<&str> = self.kept.values().flatten().copied().collect();
        for index in 0..self.trees.len() {
            self.left_behind(index, &mut still);
        }
        let Some(entry) = self.records.common().shared_entry("exclude") else {
            return Ok(());
        };
        let recorded = entry
            .get("patterns")
            .and_then(|patterns| patterns.as_array());
        let recorded = recorded
            .into_iter()
            .flatten()
            .filter_map(|pattern| pattern.as_str());
        let (remaining, ours): (Vec<&str>, Vec<&str>) = recorded.partition(|pattern| {
            still
                .iter()
                .any(|path| pattern.strip_prefix('/') == Some(path))
        });
        let remaining: Vec<String> = remaining.into_iter().map(str::to_owned).collect();
        let ours: Vec<String> = ours.into_iter().map(str::to_owned).collect();
        let file = exclude::path(self.common_dir);
        let block = match exclude::read(self.common_dir) {
            Err(e) => {
                self.report.unchecked("error", e.to_string());
                return Ok(());
            }
            Ok(block) => block,
        };
        let open = !self.kept.is_empty();
        let ours: Vec<&str> = ours.iter().map(String::as_str).collect();
        let dropped = if self.report.dry_run {
            let mut dropped = ours.clone();
            dropped.retain(|pattern| block.iter().any(|line| line == pattern));
            dropped
        } else {
            let marks = if open {
                exclude::Marks::Keep
            } else {
                exclude::Marks::Drop
            };
            match exclude::remove(self.common_dir, &ours, marks) {
                Err(e) => {
                    self.report.unchecked("error", e.to_string());
                    return Ok(());
                }
                Ok(dropped) => dropped,
            }
        };
        for pattern in dropped {
            self.report.add("dropped", format!("{pattern} from {file}"));
        }
        if !open {
            for pattern in remaining.iter().filter(|pattern| block.contains(pattern)) {
                let why = "outside the tool's block, since it hides a file left behind";
                self.report
                    .add("note", format!("{pattern} stays in {file}, {why}"));
            }
        }
        if self.report.dry_run {
            return Ok(());
        }
        // While the marks stay, so does the entry, by which a later unlink
        // takes them off.
        let marked = open && block.iter().any(|line| !ours.contains(&line.as_str()));
        let mut entry = entry.clone();
        entry.insert("file".to_owned(), file.into());
        entry.insert("patterns".to_owned(), remaining.into());
        self.records.change_common(|record| {
            if marked {
                record.put_shared("exclude", entry);
            } else {
                record.drop_shared("exclude");
            }
        })?;
        Ok(())
    }

    /// Adds to `still` the paths in the worktree `self.trees[index]` that
    /// are there after all, untracked, and reports those that are not the
    /// tool's.
    fn left_behind(&mut self, index: usize, still: &mut BTreeSet<&'static str>) {
        let tree = &self.trees[index];
        let mut present: Vec<&'static str> = Vec::new();
        for path in PATHS {
            let at = join(&tree.top, path);
            match path_kind(&at) {
                Ok(None) => {}
                Ok(Some(_)) if self.gone.contains(&at) => {}
                Ok(Some(_)) => present.push(path),
                Err(e) => {
                    // What cannot be looked at may still need hiding.
                    self.report.unchecked("error", format!("{at}: {e}"));
                    still.insert(path);
                }
            }
        }
        let tracked = match self.git.tracked_among(&tree.top, &present) {
            Ok(tracked) => tracked,
            Err(e) => {
                // What may hide them stays.
                let why = format!("{}: {e}", tree.top);
                self.report.unchecked("error", why);
                still.extend(present);
                return;
            }
        };
        let kept = self.kept.get(&tree.git_dir);
        for path in present.into_iter().filter(|path| !tracked.contains(path)) {
            still.insert(path);
            let owned = kept.is_some_and(|kept| kept.contains(path));
            if !owned && path != settings::PATH {
                let at = join(&tree.top, path);
                self.report
                    .add("left", format!("{at}: not the tool's; unlink leaves it"));
            }
        }
    }
}

/// Reports the stash entries that hold a connection file, which would bring
/// it back.
fn stashed(git: &Git, top: &str, report: &mut Report) {
    let connection = |path: &String| {
        path == gemini::PATH || path == settings::PATH || path.starts_with(codex::PATH)
    };
    let found = git.stash_refs(top).and_then(|refs| {
        let mut found = Vec::new();
        for stash in refs {
            let mut held = git.stash_paths(top, &stash)?;
            held.retain(connection);
            if !held.is_empty() {
                found.push((stash, held));
            }
        }
        Ok(found)
    });
    match found {
        Err(e) => report.unchecked("error", format!("the stash: {e}")),
        Ok(found) => {
            for (stash, held) in found {
                let held = held.join(", ");
                let why = "popping it brings them back";
                report.problem("stash", format!("{stash} holds {held}; {why}"));
            }
        }
    }
}

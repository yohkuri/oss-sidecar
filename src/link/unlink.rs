//! `unlink`: takes the link away, and with it what the tool made in every
//! worktree of the clone, from the ownership records alone, so that it also
//! works after the sidecar moved or was deleted, and again after it was cut
//! off. See "Unlinking" in docs/design.md.

use std::collections::{BTreeMap, BTreeSet};
use std::io;

use super::connect::{
    AmongTheirs, Gone, IN_PLACE, LEADS, among_theirs, gives_away, left_config, names_sidecar,
    remove_codex, remove_config, report_settings, settings_failed, settings_gone,
};
use super::{Checkout, Reach, astray, away};
use crate::base::posix_path::join;
use crate::connection::settings::{self, Changed, Owned, Settings};
use crate::connection::standing::{self, Paths, Standing, standing};
use crate::connection::{codex, exclude, gemini};
use crate::fsx::{path_kind, same_path};
use crate::git::{self, Git, NoWorktree};
use crate::ownership::{self, Entry, Records, text};
use crate::report::{Action, Report};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The tool's keys in the clone's Git config: the link, and what goes with
/// it.
const KEYS: &str = r"^oss-sidecar\.";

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
    // Before the lock, whose file would be the first thing of the tool's there.
    if git.config_names(top, KEYS)?.is_empty() && all_records(&common_dir)?.is_empty() {
        if !unrecorded(&common_dir, report)? {
            let why = "not linked, so there is nothing to take away";
            report.add("note", format!("{top}: {why}"));
        }
        return Ok(());
    }
    {
        // A dry run does not even make the lock's file.
        let _lock = (!report.dry_run)
            .then(|| ownership::lock(&common_dir))
            .transpose()?;
        let checkout = Checkout::with(git, top, common_dir)?;
        // All of them before anything is changed, so that one that cannot
        // be read stops the command first.
        let records = all_records(&checkout.common_dir)?;
        let trees = reachable(git, &checkout, &records, report)?;
        if let Some(why) = astray(top, trees.iter().map(|tree| tree.top.as_str())) {
            return Err(why.into());
        }
        if unrecorded_leak(git, &trees, &records, report) {
            let why = "nothing was changed, so the guard still checks the clone; settle that, \
                       then unlink again";
            report.problem("kept", format!("{top}: {why}"));
            return Ok(());
        }
        // First of the changes, so that the hooks stop injecting and repairing.
        for key in git.config_names(top, KEYS)? {
            if !report.dry_run {
                git.config_unset(top, &key)?;
            }
            report.did(Action::Unset, key);
        }
        let per_worktree = match &checkout.main {
            Some(main) => settings::per_worktree(main, home)?,
            None => true,
        };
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
            if path_kind(&path)?.is_none() {
                continue;
            }
            let note = format!("moved aside earlier, still in the sidecar: {path}");
            unlinking.report.add("note", note);
        }
    }
    stashed(git, top, report);
    let note = "Codex sessions resumed later keep the sidecar grant they started with";
    report.add("note", note);
    Ok(())
}

/// Tells of the tool's block in the clone's exclude file where no record
/// lists it, as after a record was moved away, and returns whether it did.
fn unrecorded(common_dir: &str, report: &mut Report) -> io::Result<bool> {
    let left = !exclude::read(common_dir)?.is_empty();
    if left {
        let file = exclude::path(common_dir);
        let why = "no record lists the tool's block there, so it is for you to remove, as are \
                   GEMINI.md, .codex/ and the tool's entries in .claude/settings.local.json, if \
                   they are there";
        report.add("left", format!("{file}: {why}"));
    }
    Ok(left)
}

/// The records of the clone and of each of its worktrees.
fn all_records(common_dir: &str) -> Result<Records> {
    let git_dirs = ownership::git_dirs(common_dir)?;
    let git_dirs = git_dirs.iter().map(String::as_str);
    Ok(Records::load(common_dir, git_dirs)?)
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
    for (_, reach) in checkout.reach(git)? {
        match reach {
            // Its record says what it keeps.
            Reach::Unknown
            | Reach::Away {
                why: NoWorktree::Missing,
                ..
            } => {}
            Reach::Away { path, why } => report.problem("skipped", away(&path, why)),
            Reach::Here { path, git_dir } => {
                let same = |recorded: &&str| same_path(recorded, &git_dir).unwrap_or(false);
                if let Some(recorded) = records.git_dirs().find(same) {
                    found.push(Tree {
                        top: path,
                        git_dir: recorded.to_owned(),
                    });
                }
            }
        }
    }
    Ok(found)
}

/// Whether Git holds the sidecar's path where the tool writes in one of
/// `trees`, though its record lists nothing there: it let go of the item on
/// another branch, or for a file of the project's. The record would not keep
/// the guard on.
fn unrecorded_leak(git: &Git, trees: &[Tree], records: &Records, report: &mut Report) -> bool {
    let stores: Vec<&str> = records.common().stores().collect();
    let mut leaked = false;
    for tree in trees {
        let record = records.worktree(&tree.git_dir);
        let settings = records.common().shared().any(|entry| {
            let of = text(entry, "git_dir").unwrap_or_default();
            text(entry, "kind") == Some("settings") && same_path(of, &tree.git_dir).unwrap_or(false)
        });
        for (listed, path) in [
            (record.item(gemini::PATH).is_some(), gemini::PATH),
            (record.item(codex::NAME).is_some(), codex::PATH),
            (settings, settings::PATH),
        ] {
            if !listed {
                leaked |= gives_away(git, &tree.top, path, &stores, report);
            }
        }
    }
    leaked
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
    /// each by its own path, by the Git directory of their worktree.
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
        // Only what the record says decides whose an item is.
        let store = self.records.common().store().unwrap_or_default().to_owned();
        let git_dirs: Vec<String> = self.records.git_dirs().map(str::to_owned).collect();
        for git_dir in git_dirs {
            let items: Vec<Entry> = self.records.worktree(&git_dir).items().cloned().collect();
            if items.is_empty() {
                continue;
            }
            let Some(tree) = self.trees.iter().find(|tree| tree.git_dir == git_dir) else {
                self.unreachable(&git_dir, items.len());
                continue;
            };
            let top = tree.top.clone();
            for item in &items {
                let name = text(item, "path").unwrap_or_default();
                let (path, gone) = match name {
                    gemini::PATH => {
                        let kept = self.leaked(&top, gemini::PATH);
                        (gemini::PATH, !kept && self.gemini(&top, item, &store))
                    }
                    codex::NAME => {
                        let kept = self.leaked(&top, codex::PATH);
                        (codex::PATH, !kept && self.codex(&top, item, &store))
                    }
                    _ => {
                        let why = "an item this version does not know; its record keeps it";
                        self.report.problem("kept", format!("{top}: {name}: {why}"));
                        self.keep_all(&git_dir);
                        continue;
                    }
                };
                if !gone {
                    self.keep(&git_dir, path);
                } else if !self.report.dry_run {
                    self.records
                        .change_worktree(&git_dir, |record| record.drop_item(name))?;
                }
            }
        }
        Ok(())
    }

    /// Keeps what the record of a worktree that cannot be reached lists,
    /// `count` items, with all that may hide them.
    fn unreachable(&mut self, git_dir: &str, count: usize) {
        let why = match (git_dir == self.common_dir, self.main_known) {
            (true, false) => {
                "the main worktree is not known from here, as with a separate Git directory, \
                 so run unlink there"
            }
            (true, true) => "the main worktree cannot be reached; run unlink again once it is back",
            (false, _) => {
                "no worktree that can be reached has this Git directory; if its worktree moved, \
                 run git worktree repair where it is now, or if it is gone for good, git worktree \
                 prune, and then unlink again"
            }
        };
        let what = format!("its record keeps {count} item(s)");
        self.report
            .problem("kept", format!("{git_dir}: {why}; {what}"));
        self.keep_all(git_dir);
    }

    fn keep(&mut self, git_dir: &str, path: &'static str) {
        self.kept
            .entry(git_dir.to_owned())
            .or_default()
            .insert(path);
    }

    fn keep_all(&mut self, git_dir: &str) {
        self.kept
            .entry(git_dir.to_owned())
            .or_default()
            .extend(standing::ITEMS.map(|paths| paths.item));
    }

    /// Whether Git holds what the tool made at `path` in the worktree at
    /// `top`, as [`gives_away`] has it: the record stays while it does,
    /// whatever is in the worktree, and with it the guard.
    fn leaked(&mut self, top: &str, path: &str) -> bool {
        let stores: Vec<&str> = self.records.common().stores().collect();
        let leaked = gives_away(self.git, top, path, &stores, self.report);
        if leaked {
            let path = join(top, path);
            let why = "left alone until that is settled; then unlink again";
            self.report.problem("kept", format!("{path}: {why}"));
        }
        leaked
    }

    /// Whether the tool may remove its item at `path`, untracked as Git says
    /// right now; otherwise it says why not. One that Git no longer ignores
    /// goes too: it is the likeliest to be committed.
    fn may_remove(&mut self, path: &str, top: &str, paths: Paths) -> bool {
        let found = standing(self.git, top, paths);
        self.may_remove_as(path, found)
    }

    /// [`Unlinking::may_remove`], where Git was just asked how the item
    /// stands.
    fn may_remove_as(
        &mut self,
        path: &str,
        found: std::result::Result<Standing, git::Error>,
    ) -> bool {
        let why = match found {
            Ok(Standing::Ignored | Standing::Shown) => return true,
            Ok(Standing::Tracked) => IN_PLACE,
            Ok(Standing::Blocked) => "something else is in the way now",
            Err(e) => {
                self.report.unchecked("error", format!("{path}: {e}"));
                return false;
            }
        };
        self.report
            .problem("kept", format!("{path}: {why}; then unlink again"));
        false
    }

    /// Reports an item that could not be removed.
    fn failed(&mut self, path: &str, e: &io::Error) -> bool {
        self.report.unchecked("error", format!("{path}: {e}"));
        false
    }

    /// Removes the tool's `GEMINI.md` in the worktree at `top`, and returns
    /// whether it is gone. Something else in its place is not the tool's, so
    /// [`Unlinking::left_behind`] tells of it.
    fn gemini(&mut self, top: &str, item: &Entry, store: &str) -> bool {
        let path = join(top, gemini::PATH);
        let found = match gemini::inspect(top, Some(item), store) {
            Err(e) => return self.failed(&path, &e),
            Ok(found) => found,
        };
        let Some(current) = found.ours(store) else {
            return true;
        };
        if !self.may_remove(&path, top, standing::GEMINI) {
            return false;
        }
        // What is there after Git was asked may be another's.
        if !self.report.dry_run
            && let Err(e) = gemini::remove(&path, &current)
        {
            return self.failed(&path, &e);
        }
        self.report.did(Action::Removed, path.as_str());
        self.gone.insert(path);
        true
    }

    /// Removes the tool's `.codex/` in the worktree at `top`, or its
    /// `config.toml` where others put files beside it, and returns whether
    /// the directory is gone, or no longer the tool's, as
    /// [`Unlinking::gemini`] does.
    fn codex(&mut self, top: &str, item: &Entry, store: &str) -> bool {
        let path = join(top, codex::PATH);
        let found = match codex::inspect(top, Some(item), store) {
            Err(e) => return self.failed(&path, &e),
            Ok(found) => found,
        };
        let codex::State::Ours(ours) = &found else {
            return true;
        };
        let gone = match standing(self.git, top, standing::CODEX) {
            Ok(Standing::Tracked) => {
                let stores: Vec<&str> = self.records.common().stores().collect();
                match among_theirs(self.git, top, &found, &stores) {
                    Err(e) => {
                        self.report.unchecked("error", format!("{path}: {e}"));
                        return false;
                    }
                    Ok(AmongTheirs::Nothing) => return true,
                    Ok(AmongTheirs::Left(why)) => {
                        let why = left_config(top, why);
                        self.report
                            .problem("kept", format!("{why}; then unlink again"));
                        return false;
                    }
                    Ok(AmongTheirs::Config(ours)) => {
                        remove_config(ours, top, self.report).map(|()| {
                            self.gone.insert(join(top, codex::CONFIG_PATH));
                            true
                        })
                    }
                }
            }
            found => {
                if !self.may_remove_as(&path, found) {
                    return false;
                }
                remove_codex(ours, top, self.report).inspect(|gone| {
                    if *gone {
                        self.gone.insert(path.clone());
                    }
                })
            }
        };
        gone.unwrap_or_else(|e| self.failed(&path, &e))
    }

    /// Takes the tool's entries out of each settings file it edited. The
    /// deny for `.codex/` stays while a `.codex/` of the tool's that Claude
    /// Code may edit by that file stays.
    fn settings(&mut self, per_worktree: bool) -> Result<()> {
        let entries = self.records.common().shared();
        let entries = entries.filter(|entry| text(entry, "kind") == Some("settings"));
        let entries: Vec<Entry> = entries.cloned().collect();
        for entry in entries {
            let id = text(&entry, "id").unwrap_or_default();
            let index = match self.place(&entry) {
                Place::In(index) => index,
                Place::Removed => {
                    if !self.report.dry_run {
                        self.records
                            .change_common(|record| record.drop_shared(id))?;
                    }
                    continue;
                }
                Place::Unknown => {
                    let file = text(&entry, "file").unwrap_or(settings::PATH);
                    let why = "its worktree cannot be reached; the record keeps the entries";
                    self.report.problem("kept", format!("{file}: {why}"));
                    self.keep(text(&entry, "git_dir").unwrap_or_default(), settings::PATH);
                    continue;
                }
            };
            let Tree { top, git_dir } = &self.trees[index];
            let (top, git_dir) = (top.clone(), git_dir.clone());
            let codex_kept = |kept: &BTreeSet<&str>| kept.contains(codex::PATH);
            let deny = if per_worktree {
                self.kept.get(&git_dir).is_some_and(codex_kept)
            } else {
                self.kept.values().any(codex_kept)
            };
            let left = self.clean_settings(&top, &entry, deny);
            if left.is_some() {
                self.keep(&git_dir, settings::PATH);
            }
            if !self.report.dry_run {
                self.records.change_common(|record| match left {
                    Some(left) => record.put_shared(id, left),
                    None => record.drop_shared(id),
                })?;
            }
        }
        Ok(())
    }

    /// The worktree whose settings the entry is of, as [`settings_gone`] has
    /// it where none has that Git directory.
    fn place(&self, entry: &Entry) -> Place {
        let Some(git_dir) = text(entry, "git_dir") else {
            return Place::Unknown;
        };
        let same = |tree: &Tree| same_path(&tree.git_dir, git_dir).unwrap_or(false);
        if let Some(index) = self.trees.iter().position(same) {
            return Place::In(index);
        }
        match settings_gone(entry, self.common_dir) {
            None => Place::Unknown,
            Some(Gone::Removed) => Place::Removed,
            Some(Gone::Moved) => {
                let main = self
                    .trees
                    .iter()
                    .position(|tree| tree.git_dir == self.common_dir);
                main.map_or(Place::Unknown, Place::In)
            }
        }
    }

    /// Takes the tool's entries out of the settings of the worktree at
    /// `top`, but with `deny` the rule against editing `.codex/`, and
    /// returns what the record is to keep of `entry`.
    fn clean_settings(&mut self, top: &str, entry: &Entry, deny: bool) -> Option<Entry> {
        let owned = Owned::of(entry);
        let (settings, changed) = match self.release(top, &owned, deny) {
            Err(e) => {
                settings_failed(self.report, &e);
                return Some(entry.clone());
            }
            Ok(None) => return Some(entry.clone()),
            Ok(Some(released)) => released,
        };
        let path = settings.path();
        report_settings(self.report, &changed, path);
        if changed.deleted {
            self.report.did(Action::Removed, path);
            self.gone.insert(path.to_owned());
        }
        owned.released(deny, &changed)
    }

    /// Makes the change that [`Owned::release`] gives, unless Git says that
    /// the file is no longer the tool's to change, with None. Returns the
    /// settings and what was changed, or would be.
    fn release(
        &mut self,
        top: &str,
        owned: &Owned,
        deny: bool,
    ) -> std::result::Result<Option<(Settings, Changed)>, settings::Error> {
        if self.leaked(top, settings::PATH) {
            return Ok(None);
        }
        let settings = Settings::open(top)?;
        let change = owned.release(deny);
        let changed = settings.preview(&change)?;
        let found = standing(self.git, top, standing::SETTINGS);
        if matches!(found, Ok(Standing::Tracked)) {
            // The project's own, a rule against editing `.codex/` included,
            // but for the sidecar's path. The user's entries may be in it too.
            let stores: Vec<&str> = self.records.common().stores().collect();
            if names_sidecar(top, settings::PATH, &stores) {
                let path = settings.path();
                let why = "the project tracks it, and it holds the sidecar's path in the worktree, \
                           though not in Git; take that out of it, and leave your own entries \
                           there, then unlink again";
                self.report.problem("kept", format!("{path}: {why}"));
                return Ok(None);
            }
            return Ok(Some((settings, Changed::default())));
        }
        if changed.is_empty() && !changed.deleted {
            return Ok(Some((settings, changed)));
        }
        if !self.may_remove_as(settings.path(), found) {
            return Ok(None);
        }
        let changed = if self.report.dry_run {
            changed
        } else {
            settings.apply(&change)?
        };
        Ok(Some((settings, changed)))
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
        let Some(mut entry) = self.records.common().shared_entry("exclude").cloned() else {
            unrecorded(self.common_dir, self.report)?;
            return Ok(());
        };
        let (remaining, ours): (Vec<&str>, Vec<&str>) =
            exclude::recorded(&entry).partition(|pattern| {
                let mut items = standing::ITEMS.iter();
                items.any(|paths| paths.hidden_by(pattern) && still.contains(paths.item))
            });
        let open = !self.kept.is_empty();
        let marks = if open {
            exclude::Marks::Keep
        } else {
            exclude::Marks::Drop
        };
        let removed = if self.report.dry_run {
            exclude::preview_remove(self.common_dir, &ours, marks)
        } else {
            exclude::remove(self.common_dir, &ours, marks)
        };
        let removed = match removed {
            Err(e) => {
                self.report.unchecked("error", e.to_string());
                return Ok(());
            }
            Ok(removed) => removed,
        };
        let file = exclude::path(self.common_dir);
        for pattern in &removed.patterns {
            self.report
                .did(Action::Dropped, format!("{pattern} from {file}"));
        }
        if !open {
            let left = |pattern: &&&str| removed.left.iter().any(|line| line == **pattern);
            for pattern in remaining.iter().filter(left) {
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
        if !removed.marked {
            self.records
                .change_common(|record| record.drop_shared("exclude"))?;
            return Ok(());
        }
        let remaining: Vec<String> = remaining.into_iter().map(str::to_owned).collect();
        entry.insert("file".to_owned(), file.into());
        entry.insert("patterns".to_owned(), remaining.into());
        self.records
            .change_common(|record| record.put_shared("exclude", entry))?;
        Ok(())
    }

    /// Adds to `still` the paths in the worktree `self.trees[index]` that
    /// are there after all, untracked, and reports those that are not the
    /// tool's.
    fn left_behind(&mut self, index: usize, still: &mut BTreeSet<&'static str>) {
        let tree = &self.trees[index];
        let mut present: Vec<&'static str> = Vec::new();
        for path in standing::ITEMS.map(|paths| paths.item) {
            let at = join(&tree.top, path);
            match path_kind(&at) {
                Ok(None) => {}
                // Nothing can be below what is no directory.
                Err(e) if e.kind() == io::ErrorKind::NotADirectory => {}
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
        let stores: Vec<&str> = self.records.common().stores().collect();
        // Beside files of the project's, where only the file may be the user's.
        let config = join(&tree.top, codex::CONFIG_PATH);
        if tracked.contains(&codex::PATH)
            && !self.gone.contains(&config)
            && !kept.is_some_and(|kept| kept.contains(codex::PATH))
            && names_sidecar(&tree.top, codex::PATH, &stores)
        {
            let found = standing(self.git, &tree.top, standing::CODEX_CONFIG);
            let why = if matches!(found, Ok(Standing::Tracked)) {
                "Git tracks it, and it holds the sidecar's path, so take that out of it before you \
                 commit it"
                    .to_owned()
            } else {
                still.insert(codex::PATH);
                format!("not the tool's; unlink leaves it{LEADS}")
            };
            self.report.add("left", format!("{config}: {why}"));
        }
        for path in present.into_iter().filter(|path| !tracked.contains(path)) {
            if path != codex::PATH || codex::has_config(&tree.top) {
                still.insert(path);
            }
            let owned = kept.is_some_and(|kept| kept.contains(path));
            if !owned && path != settings::PATH {
                let at = join(&tree.top, path);
                // The guard no longer looks for it.
                let leads = names_sidecar(&tree.top, path, &stores);
                let leads = if leads { LEADS } else { "" };
                let why = format!("{at}: not the tool's; unlink leaves it{leads}");
                self.report.add("left", why);
            }
        }
    }
}

/// Reports the stash entries that would bring a connection file back, but
/// not those that change one of the project's own.
fn stashed(git: &Git, top: &str, report: &mut Report) {
    let connection = |path: &String| {
        path == gemini::PATH || path == settings::PATH || path.starts_with(codex::PATH)
    };
    let found = git.stash_refs(top).and_then(|refs| {
        let mut found = Vec::new();
        for stash in refs {
            let mut held = git.stash_adds(top, &stash)?;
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

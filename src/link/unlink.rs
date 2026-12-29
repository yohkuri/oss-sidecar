//! `unlink`: takes the link away, and with it what the tool made in every
//! worktree of the clone. The clone alone says what that is, so that it also
//! works after the sidecar moved or was deleted, and again after it was cut
//! off. See "Unlinking" in docs/design.md.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, ErrorKind};

use super::connect::{
    AmongTheirs, IN_PLACE, LEADS, UNKNOWN, among_theirs, gives_away, hidden, leads_to_sidecar,
    remove_codex, remove_config, report_settings, settings_failed,
};
use super::{Checkout, Reach, astray, away};
use crate::approval::{self, OWN, SCRIPTS};
use crate::base::posix_path::{basename, below, join};
use crate::connection::settings::{self, Owned, Settings};
use crate::connection::standing::{self, Paths, Standing, standing};
use crate::connection::{aside, codex, exclude, gemini};
use crate::fsx::{Component, Dir, path_kind, same_path};
use crate::git::{self, Git, NoWorktree};
use crate::ownership::{self, CHECK_PATH, Codex, Gemini, Record, Records};
use crate::prelude::STORE_KEY;
use crate::report::{Action, Report};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The tool's keys in the clone's Git config: the link, and what goes with
/// it.
const KEYS: &str = r"^oss-sidecar\.";

/// What to do about a file that the project tracks, once it leads to the
/// sidecar in the worktree.
const TRACKED_LEAD: &str = "Git tracks it, and it holds the sidecar's path or a copy of its \
                            config.md, so take that out of it, or restore the project's own, \
                            before you commit it";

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
        let mut records = all_records(&checkout.common_dir)?;
        let linked = git.config_get(top, STORE_KEY)?;
        let trees = reachable(git, &checkout, &records, report)?;
        if let Some(why) = astray(top, trees.iter().map(|tree| tree.top.as_str())) {
            return Err(why.into());
        }
        let mut known = records.common().clone();
        if let Some(linked) = &linked {
            known.plan_store(linked);
        }
        let stores: Vec<&str> = known.stores().collect();
        if leaked(git, &trees, &stores, report) {
            let why = "nothing was changed, so the guard still checks the clone; settle that, \
                       then unlink again";
            report.problem("kept", format!("{top}: {why}"));
            return Ok(());
        }
        // Before the config no longer names it, in case the record of it is
        // gone: what stays may lead there.
        if let Some(linked) = linked.filter(|_| !report.dry_run) {
            records.change_common(|record| record.plan_store(&linked))?;
        }
        // Before anything is taken away, so that the hooks stop injecting and
        // repairing.
        for key in git.config_names(top, KEYS)? {
            if !report.dry_run {
                git.config_unset(top, &key)?;
            }
            report.did(Action::Unset, key);
        }
        let common_dir = &checkout.common_dir;
        let approved = match report.dry_run {
            true => approval::copies(common_dir, &SCRIPTS)?,
            false => approval::withdraw(common_dir, &SCRIPTS)?,
        };
        for name in approved {
            report.did(Action::Removed, approval::approved_path(common_dir, name));
        }
        for git_dir in records.git_dirs() {
            // Through a symlink it would not be the tool's, which follows none,
            // nor does Git have a worktree there.
            let parts = below(git_dir, common_dir).unwrap_or_default().split('/');
            let parts = parts.filter_map(Component::new).chain([OWN]);
            let own = match Dir::open_under(common_dir, &parts.collect::<Vec<_>>(), None) {
                Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                    continue;
                }
                own => own?,
            };
            let name = Component::of(basename(CHECK_PATH));
            if !own.has(name)? {
                continue;
            }
            if !report.dry_run {
                own.unlink(name)?;
            }
            report.did(Action::Removed, join(git_dir, CHECK_PATH));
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
            stores: &stores,
            report,
            kept: BTreeMap::new(),
            gone: BTreeSet::new(),
            main_known: checkout.main.is_some(),
        };
        unlinking.items()?;
        unlinking.settings(per_worktree)?;
        let hidden = unlinking.exclude();
        match hidden {
            // The record stays, so that a later unlink goes on with it.
            Err(e) => unlinking.report.unchecked("error", e.to_string()),
            // Nor is anything over while a pattern is kept.
            Ok(()) if unlinking.report.dry_run || !unlinking.kept.is_empty() => {}
            Ok(()) => unlinking.close()?,
        }
        for store in &stores {
            for path in aside::moved(store)? {
                let note = format!("moved aside earlier, still in the sidecar: {path}");
                unlinking.report.add("note", note);
            }
        }
    }
    stashed(git, top, report);
    let note = "Codex sessions resumed later keep the sidecar grant they started with";
    report.add("note", note);
    Ok(())
}

/// Tells of the tool's block in the clone's exclude file where it is not of
/// the record, as after that was moved away, and returns whether it did.
fn unrecorded(common_dir: &str, report: &mut Report) -> io::Result<bool> {
    let left = !exclude::read(common_dir)?.is_empty();
    if left {
        let file = exclude::path(common_dir);
        let why = "no record says all that the tool's block there hides, so it is for you to \
                   remove, as are GEMINI.md and .codex/, where they lead to the sidecar, and the \
                   tool's entries in .claude/settings.local.json";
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
/// `trees`, as [`gives_away`] has it: also where no record lists the item,
/// which let go of it on another branch, or for a file of the project's.
fn leaked(git: &Git, trees: &[Tree], stores: &[&str], report: &mut Report) -> bool {
    let mut leaked = false;
    for tree in trees {
        for path in standing::ITEMS.map(|paths| paths.item) {
            leaked |= gives_away(git, &tree.top, path, stores, report);
        }
    }
    leaked
}

/// What `unlink` takes away, once everything has been read.
struct Unlinking<'a> {
    git: &'a Git<'a>,
    common_dir: &'a str,
    trees: Vec<Tree>,
    records: Records,
    /// The sidecars that what the tool made may lead to.
    stores: &'a [&'a str],
    report: &'a mut Report,
    /// The items left, and the settings that keep entries of the tool's,
    /// each by its own path, by the Git directory of their worktree.
    kept: BTreeMap<String, BTreeSet<&'static str>>,
    /// What would be gone, in a dry run.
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
            let record = self.records.worktree(&git_dir).clone();
            if !record.has_items() {
                continue;
            }
            let Some(tree) = self.trees.iter().find(|tree| tree.git_dir == git_dir) else {
                self.unreachable(&git_dir, &record);
                continue;
            };
            let top = tree.top.clone();
            if !self.report.dry_run {
                // Until it is known what is there once the items are let go of.
                self.records
                    .change_worktree(&git_dir, |record| record.unsettled = true)?;
            }
            if let Some(item) = &record.gemini {
                if !self.gemini(&top, item, &store) {
                    self.keep(&git_dir, gemini::PATH);
                } else if !self.report.dry_run {
                    self.records
                        .change_worktree(&git_dir, |record| record.gemini = None)?;
                }
            }
            if let Some(item) = &record.codex {
                if !self.codex(&top, item, &store) {
                    self.keep(&git_dir, codex::PATH);
                } else if !self.report.dry_run {
                    self.records
                        .change_worktree(&git_dir, |record| record.codex = None)?;
                }
            }
        }
        Ok(())
    }

    /// Keeps what `record`, that of a worktree that cannot be reached, lists.
    fn unreachable(&mut self, git_dir: &str, record: &Record) {
        let why = match (git_dir == self.common_dir, self.main_known) {
            (true, false) => {
                "the main worktree is not known from here, as with a separate Git directory, \
                 so run unlink there"
            }
            (true, true) => "the main worktree cannot be reached; run unlink again once it is back",
            (false, _) => {
                "no worktree that can be reached has this Git directory; if its worktree moved, \
                 run git worktree repair in it; if it is gone for good, git worktree prune; if \
                 another repository has its place, as in a copy of the checkout, delete this Git \
                 directory; and then unlink again"
            }
        };
        self.report.problem(
            "kept",
            format!("{git_dir}: {why}; its record keeps what the tool made there"),
        );
        // With an item of the tool's there, any may hold the sidecar's path,
        // also one that the user made. With the settings alone, the others are
        // most likely the project's, and their patterns could hide a draft in
        // another worktree.
        let items = record.gemini.is_some() || record.codex.is_some() || record.unsettled;
        for paths in standing::ITEMS {
            if items || paths.item == settings::PATH {
                self.keep(git_dir, paths.item);
            }
        }
    }

    /// Takes `path` for gone in a dry run. Otherwise what is there tells, also
    /// what someone put there again.
    fn would_go(&mut self, path: String) {
        if self.report.dry_run {
            self.gone.insert(path);
        }
    }

    fn keep(&mut self, git_dir: &str, path: &'static str) {
        self.kept
            .entry(git_dir.to_owned())
            .or_default()
            .insert(path);
    }

    /// Whether the tool may remove its item at `path`, which stands as `found`,
    /// as Git was asked just now; otherwise it says why not. One that Git no
    /// longer ignores goes too: it is the likeliest to be committed. So does
    /// what the tool wrote before in what is a repository of its own by now.
    fn may_remove(&mut self, path: &str, found: std::result::Result<Standing, git::Error>) -> bool {
        let why = match found {
            Ok(Standing::Ignored | Standing::Shown | Standing::Apart) => return true,
            Ok(Standing::Tracked) => IN_PLACE,
            Ok(Standing::Blocked) => "something else is in the way now",
            Err(e) => return self.failed(path, e),
        };
        self.report
            .problem("kept", format!("{path}: {why}; then unlink again"));
        false
    }

    /// Reports an item that was not removed, since `e` came up.
    fn failed(&mut self, path: &str, e: impl fmt::Display) -> bool {
        self.report.unchecked("error", format!("{path}: {e}"));
        false
    }

    /// Removes the tool's `GEMINI.md` in the worktree at `top`, and returns
    /// whether it is gone. Something else in its place is not the tool's, so
    /// [`Unlinking::left_behind`] tells of it.
    fn gemini(&mut self, top: &str, item: &Gemini, store: &str) -> bool {
        let path = join(top, gemini::PATH);
        let found = match gemini::inspect(top, Some(item), store) {
            Err(e) => return self.failed(&path, e),
            Ok(found) => found,
        };
        let Some(current) = found.ours(store) else {
            return true;
        };
        if !self.may_remove(&path, standing(self.git, top, standing::GEMINI)) {
            return false;
        }
        // What is there after Git was asked may be another's.
        if !self.report.dry_run
            && let Err(e) = gemini::remove(&path, &current)
        {
            return self.failed(&path, e);
        }
        self.report.did(Action::Removed, path.as_str());
        self.would_go(path);
        true
    }

    /// Removes the tool's `.codex/` in the worktree at `top`, or its
    /// `config.toml` where others put files beside it, and returns whether
    /// the directory is gone, or no longer the tool's, as
    /// [`Unlinking::gemini`] does.
    fn codex(&mut self, top: &str, item: &Codex, store: &str) -> bool {
        let path = join(top, codex::PATH);
        let found = match codex::inspect(top, Some(item), store) {
            Err(e) => return self.failed(&path, e),
            Ok(found) => found,
        };
        let codex::State::Ours(ours) = &found else {
            return true;
        };
        let gone = match standing(self.git, top, standing::CODEX) {
            Ok(Standing::Tracked) => match among_theirs(self.git, top, &found, self.stores) {
                Err(e) => return self.failed(&path, e),
                Ok(AmongTheirs::Nothing) => return true,
                Ok(AmongTheirs::Left(why)) => {
                    self.report
                        .problem("kept", format!("{why}; then unlink again"));
                    return false;
                }
                Ok(AmongTheirs::Config(ours)) => remove_config(ours, top, self.report).map(|()| {
                    self.would_go(join(top, codex::CONFIG_PATH));
                    true
                }),
            },
            found => {
                if !self.may_remove(&path, found) {
                    return false;
                }
                remove_codex(ours, top, self.report).inspect(|gone| {
                    if *gone {
                        self.would_go(path.clone());
                    }
                })
            }
        };
        gone.unwrap_or_else(|e| self.failed(&path, e))
    }

    /// Takes the tool's entries out of each settings file it edited in a
    /// worktree that can be reached. The deny for `.codex/` stays while a
    /// `.codex/` of the tool's that Claude Code may edit by that file stays.
    fn settings(&mut self, per_worktree: bool) -> Result<()> {
        for index in 0..self.trees.len() {
            let Tree { top, git_dir } = &self.trees[index];
            let (top, git_dir) = (top.clone(), git_dir.clone());
            let Some(owned) = self.records.worktree(&git_dir).settings.clone() else {
                continue;
            };
            let codex_kept = |kept: &BTreeSet<&str>| kept.contains(codex::PATH);
            let deny = if per_worktree {
                self.kept.get(&git_dir).is_some_and(codex_kept)
            } else {
                self.kept.values().any(codex_kept)
            };
            let left = self.clean_settings(&top, &owned, deny);
            if left.is_some() {
                self.keep(&git_dir, settings::PATH);
            }
            if !self.report.dry_run {
                self.records
                    .change_worktree(&git_dir, |record| record.settings = left)?;
            }
        }
        Ok(())
    }

    /// Takes the tool's entries out of the settings of the worktree at
    /// `top`, but with `deny` the rule against editing `.codex/`, and
    /// returns what the record is to keep of `owned`.
    fn clean_settings(&mut self, top: &str, owned: &Owned, deny: bool) -> Option<Owned> {
        self.release(top, owned, deny).unwrap_or_else(|e| {
            settings_failed(self.report, &e);
            Some(owned.clone())
        })
    }

    /// [`Unlinking::clean_settings`], by the change that [`Owned::release`]
    /// gives, unless Git says that the file is no longer the tool's to change.
    fn release(
        &mut self,
        top: &str,
        owned: &Owned,
        deny: bool,
    ) -> std::result::Result<Option<Owned>, settings::Error> {
        let path = join(top, settings::PATH);
        let found = standing(self.git, top, standing::SETTINGS);
        // First, since the project's own need not be what the tool reads.
        if matches!(found, Ok(Standing::Tracked)) {
            // The project's own, a rule against editing `.codex/` included,
            // but for the sidecar's path. The user's entries may be in it too.
            match leads_to_sidecar(top, settings::PATH, self.stores) {
                // Nothing of the tool's is in it, so the record lets go of it.
                Ok(false) => return Ok(None),
                Ok(true) => {
                    let why = "the project tracks it, and it holds the sidecar's path in the \
                               worktree, though not in Git; take that out of it, and leave your \
                               own entries there, then unlink again";
                    self.report.problem("kept", format!("{path}: {why}"));
                }
                Err(e) => _ = self.failed(&path, e),
            }
            return Ok(Some(owned.clone()));
        }
        let settings = Settings::open(top)?;
        let change = owned.release(deny);
        let changed = settings.preview(&change)?;
        if changed.is_empty() && !changed.deleted {
            return Ok(owned.released(deny, &changed));
        }
        if !self.may_remove(&path, found) {
            return Ok(Some(owned.clone()));
        }
        let changed = if self.report.dry_run {
            changed
        } else {
            settings.apply(&change, self.common_dir)?
        };
        report_settings(self.report, &changed, &path);
        if changed.deleted {
            self.report.did(Action::Removed, path.as_str());
            self.would_go(path);
        }
        Ok(owned.released(deny, &changed))
    }

    /// Takes the tool's patterns out of the clone's exclude file, but those
    /// that still hide something of the tool's, what leads to the sidecar or
    /// the settings. When nothing of the tool's is left, the block's marks go,
    /// and the lines left in it are the user's. Where the record has no list of
    /// patterns, as after the one that had it was lost, nothing is written.
    fn exclude(&mut self) -> Result<()> {
        let mut still = BTreeSet::new();
        for index in 0..self.trees.len() {
            let (mut leads, mut unread) = self.left_behind(index, &mut still);
            let Tree { top, git_dir } = &self.trees[index];
            let (top, git_dir) = (top.clone(), git_dir.clone());
            let now = git::git_dir_from_marker(&top);
            if !now.is_some_and(|now| same_path(&now, &git_dir).unwrap_or(false)) {
                // Then what was not found may be where it is now.
                self.failed(&top, "moved away meanwhile");
                unread = standing::ITEMS.map(|paths| paths.item).to_vec();
            }
            leads |= !unread.is_empty();
            if !self.report.dry_run {
                self.records
                    .change_worktree(&git_dir, |record| record.unsettled = leads)?;
            }
            for path in unread {
                self.keep(&git_dir, path);
            }
        }
        still.extend(self.kept.values().flatten());
        let Some(listed) = self.records.common().exclude.clone() else {
            unrecorded(self.common_dir, self.report)?;
            return Ok(());
        };
        let block = exclude::read(self.common_dir)?;
        let needed = standing::ITEMS
            .into_iter()
            .filter(|paths| still.contains(paths.item));
        let needed: BTreeSet<String> = needed.map(Paths::pattern).collect();
        let ours: Vec<&str> = listed.difference(&needed).map(String::as_str).collect();
        let open = !self.kept.is_empty();
        let marks = if open {
            exclude::Marks::Keep
        } else {
            exclude::Marks::Drop
        };
        let removed = if self.report.dry_run {
            exclude::preview_remove(self.common_dir, &ours, marks)?
        } else {
            exclude::remove(self.common_dir, &ours, marks)?
        };
        let file = exclude::path(self.common_dir);
        for pattern in removed {
            self.report
                .did(Action::Dropped, format!("{pattern} from {file}"));
        }
        if !open {
            let left = standing::ITEMS
                .into_iter()
                .filter(|paths| hidden(&block, *paths))
                .map(Paths::pattern)
                .filter(|pattern| !ours.contains(&pattern.as_str()));
            for pattern in left {
                let why = "outside the tool's block, since it may hide a file left behind";
                self.report
                    .add("note", format!("{pattern} stays in {file}, {why}"));
            }
        }
        if !self.report.dry_run {
            // What comes to be there again is not the tool's: neither a line nor,
            // once its marks are gone, a whole block.
            let marked = open && !exclude::read(self.common_dir)?.is_empty();
            let remaining = marked.then(|| listed.intersection(&needed).cloned().collect());
            self.records
                .change_common(|record| record.exclude = remaining)?;
        }
        Ok(())
    }

    /// Closes the records once nothing is kept. The pattern of what leads to the
    /// sidecar is the user's from then on.
    fn close(&mut self) -> Result<()> {
        for Tree { git_dir, .. } in &self.trees {
            self.records
                .change_worktree(git_dir, |record| record.unsettled = false)?;
        }
        Ok(self.records.close()?)
    }

    /// Adds to `still` the paths in the worktree `self.trees[index]` that
    /// are there after all, untracked, and need hiding, and reports those that
    /// are not the tool's. Returns whether any of them leads to the sidecar, and
    /// those that it could not read, which may need hiding until a later unlink
    /// can.
    fn left_behind(
        &mut self,
        index: usize,
        still: &mut BTreeSet<&'static str>,
    ) -> (bool, Vec<&'static str>) {
        let Tree { top, git_dir } = &self.trees[index];
        let (top, git_dir) = (top.clone(), git_dir.clone());
        let mut present: Vec<&'static str> = Vec::new();
        let mut unread = Vec::new();
        for path in standing::ITEMS.map(|paths| paths.item) {
            let at = join(&top, path);
            match path_kind(&at) {
                _ if self.gone.contains(&at) => {}
                // Also one of a directory's name that leads to none.
                _ if std::path::Path::new(at.trim_end_matches('/')).is_symlink() => {
                    present.push(path)
                }
                Ok(None) => {}
                // Nothing can be below what is no directory.
                Err(e) if e.kind() == io::ErrorKind::NotADirectory => {}
                Ok(Some(_)) => present.push(path),
                Err(e) => {
                    self.failed(&at, e);
                    unread.push(path);
                }
            }
        }
        let tracked = match self.git.tracked_among(&top, &present) {
            Ok(tracked) => tracked,
            Err(e) => {
                self.failed(&top, e);
                unread.extend(present);
                return (false, unread);
            }
        };
        if let Some(kept) = self.kept.get(&git_dir) {
            present.retain(|path| !kept.contains(path)); // told already
        }
        let mut leading = BTreeSet::new();
        for path in present.iter().copied() {
            match leads_to_sidecar(&top, path, self.stores) {
                Ok(true) => _ = leading.insert(path),
                Ok(false) => {}
                Err(e) => {
                    self.failed(&join(&top, path), e);
                    unread.push(path);
                }
            }
        }
        // Put there in place of the project's own, and no record's to tell of.
        for path in [gemini::PATH, settings::PATH] {
            if tracked.contains(&path) && leading.contains(path) {
                let at = join(&top, path);
                self.report.add("left", format!("{at}: {TRACKED_LEAD}"));
            }
        }
        // Beside files of the project's, where only the file may be the user's,
        // unless the project tracks a symlink there.
        let path = codex::place(&top);
        let at = join(&top, path);
        let mut hidden = false;
        if tracked.contains(&codex::PATH)
            && leading.contains(codex::PATH)
            && !self.gone.contains(&at)
        {
            match self.git.tracked_among(&top, &[path]) {
                Ok(tracked) if !tracked.is_empty() => {
                    self.report.add("left", format!("{at}: {TRACKED_LEAD}"));
                }
                Ok(_) => {
                    still.insert(codex::PATH);
                    hidden = true;
                    let why = format!("not the tool's; unlink leaves it{LEADS}");
                    self.report.add("left", format!("{at}: {why}"));
                }
                Err(e) => {
                    self.failed(&at, e);
                    unread.push(codex::PATH);
                }
            }
        }
        present.retain(|path| !tracked.contains(path) && !unread.contains(path));
        for path in present {
            let leads = leading.contains(path);
            // The tool's pattern is for what is in the directory.
            let shown = path == codex::PATH && codex::place(&top) == codex::NAME;
            let hides = leads && !shown;
            hidden |= hides;
            // Git overwrites a file that it ignores without asking.
            if hides || path == settings::PATH {
                still.insert(path);
            }
            // A dry run finds the tool's own entries still in the settings.
            if path == settings::PATH && (!leads || self.report.dry_run) {
                continue;
            }
            let at = join(&top, path);
            // The guard no longer looks for it.
            let more = match leads {
                true if shown => format!("{LEADS}, which does not ignore it"),
                true => LEADS.to_owned(),
                // It may be a copy from a sidecar that is gone.
                false if path == gemini::PATH && !self.comparable() => format!("; {UNKNOWN}"),
                false => String::new(),
            };
            let why = format!("{at}: not the tool's; unlink leaves it{more}");
            self.report.add("left", why);
        }
        (hidden, unread)
    }

    /// Whether each sidecar still has a `config.md` to compare a file with.
    fn comparable(&self) -> bool {
        let there =
            |store: &&str| path_kind(&gemini::target(store)).is_ok_and(|kind| kind.is_some());
        self.stores.iter().all(there)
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

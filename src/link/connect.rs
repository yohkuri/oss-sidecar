//! `link`: makes the connection between a checkout and its sidecar, or
//! repairs it, in every worktree of the clone that it can reach. See
//! "Linking" in docs/design.md.

use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use serde_json::json;

use super::{Checkout, belongs, sidecar};
use crate::base::posix_path::{basename, join, split};
use crate::base::shlex::quote;
use crate::connection::aside::Aside;
use crate::connection::settings::{self, CODEX_DENY, Change, Changed, Entries, Settings};
use crate::connection::standing::{self, Paths, Standing, Standings, standing, standings};
use crate::connection::{self, codex, exclude, gemini};
use crate::fsx::{FileType, contains, path_kind};
use crate::git::{Git, NoWorktree};
use crate::ownership::{self, Entry, Records, entry, text};
use crate::prelude::STORE_KEY;
use crate::public::PROVISIONAL_KEY;
use crate::report::Report;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The directory name that the guard lets the clone carry, in its Git
/// config. Only an explicit `link` sets it: a hook that did would let a
/// staged leak exempt itself.
pub(crate) const ALLOW_KEY: &str = "oss-sidecar.allowName";

/// The pattern of each item in the clone's exclude file, and how the item
/// stands in one worktree.
fn patterns(standings: &Standings) -> [(&'static str, Standing); 3] {
    [
        ("/GEMINI.md", standings.gemini),
        ("/.codex/", standings.codex),
        ("/.claude/settings.local.json", standings.settings),
    ]
}

/// Symlinks that people make by hand to have an agent read the sidecar, and
/// what is wrong with them.
const LEGACY: [(&str, &str); 2] = [
    (
        "CLAUDE.local.md",
        "; it can stop Claude Code from reading AGENTS.md",
    ),
    ("AGENTS.override.md", ""),
];

/// A worktree that can be reached.
struct Worktree {
    top: String,
    git_dir: String,
    main: bool,
    standings: Standings,
}

/// Links the clone of the worktree at `top` to the sidecar at `store`, or
/// without one, to that which it is linked to, and returns the roots of the
/// worktrees that it reached. `home` is the user's home directory.
///
/// What was done goes to `report`, also before an error stops it. Running
/// it again goes on from there.
pub fn link(
    git: &Git,
    home: &str,
    store: Option<&str>,
    top: &str,
    allow_name: bool,
    report: &mut Report,
) -> Result<Vec<String>> {
    let _lock = ownership::lock(&git.common_dir(top)?)?;
    // Read under the lock: an unlink may have just finished.
    let linked = git.config_get(top, STORE_KEY)?;
    let store = match (store, &linked) {
        (Some(store), _) => store,
        (None, Some(linked)) => existing(linked, top)?,
        (None, None) => {
            let (name, top) = (crate::NAME, quote(top));
            let why = format!("not linked yet; in its sidecar, run {name} link {top}");
            return Err(why.into());
        }
    };
    let target = sidecar(store)?;
    let problems = target.manifest.problems();
    if !problems.is_empty() {
        return Err(format!("{}: {}", target.manifest.path, problems.join("; ")).into());
    }
    let checkout = Checkout::find(git, top)?;
    let public = &target.manifest.public;
    let check = belongs(git, public, top)?;
    let bind = !check.ok && git.remotes(top)?.is_empty();
    if !check.ok && !bind {
        return Err(format!("{top}: {}", check.reason).into());
    }
    checkout.allows(&target.store, home)?;
    let mut worktrees = reachable(git, &checkout, report)?;
    // All of them before anything is changed, so that one that cannot be
    // read stops the command first.
    let git_dirs = worktrees.iter().map(|tree| tree.git_dir.as_str());
    let records = Records::load(&checkout.common_dir, git_dirs)?;

    let store = target.store.as_str();
    let previous = records.common().store().filter(|old| *old != store);
    let previous = previous.map(str::to_owned);
    if linked.as_deref() != Some(store) {
        git.config_set(top, STORE_KEY, store)?;
        report.add("set", format!("{STORE_KEY} = {store}"));
    }
    if bind {
        let public = public.to_string();
        git.config_set(top, PROVISIONAL_KEY, &public)?;
        let why = "until the checkout has a remote";
        report.add("set", format!("{PROVISIONAL_KEY} = {public}, {why}"));
    }
    if let Some(previous) = &previous {
        report.add("note", format!("the link moves from {previous}"));
    }
    set_allowed_name(git, top, basename(store), allow_name, report)?;

    let mut connection = Connection {
        git,
        store,
        previous: previous.as_deref(),
        common_dir: &checkout.common_dir,
        records,
        report,
    };
    connection.follow_settings(&worktrees)?;
    if connection.exclude(&worktrees)? {
        for tree in &mut worktrees {
            tree.standings = standings(git, &tree.top)?;
        }
    }
    let mut owns_codex = Vec::new();
    for tree in &worktrees {
        connection.gemini(tree)?;
        owns_codex.push(connection.codex(tree)?);
        connection.legacy(tree)?;
    }
    if let Some(main) = &checkout.main {
        let each = settings::per_worktree(main, home)?;
        let any = owns_codex.contains(&true);
        for (tree, owns) in worktrees.iter().zip(owns_codex) {
            if each || tree.main {
                connection.settings(tree, if each { owns } else { any })?;
            }
        }
    }
    let config = gemini::target(store);
    if !Path::new(&config).is_file() {
        let why = "missing, and the agents are told to read it";
        connection
            .report
            .problem("missing", format!("{config}: {why}"));
    }
    // Last, since until then it names the sidecar that a link cut off midway
    // has left things of, whose path the guard has to look for.
    let close = |record: &mut ownership::Record| record.set_store(store);
    connection.records.change_common(close)?;
    Ok(worktrees.into_iter().map(|tree| tree.top).collect())
}

/// The sidecar that the checkout at `top` is linked to, which has to be
/// where the link says.
fn existing<'l>(linked: &'l str, top: &str) -> Result<&'l str> {
    if Path::new(linked).is_dir() {
        return Ok(linked);
    }
    let (name, top) = (crate::NAME, quote(top));
    let why = format!(
        "the sidecar {linked} is not there; if it moved, run {name} link {top} where it is now"
    );
    Err(why.into())
}

/// The worktrees of the clone whose directory is there and is that worktree.
fn reachable(git: &Git, checkout: &Checkout, report: &mut Report) -> Result<Vec<Worktree>> {
    let mut found = Vec::new();
    for (index, listed) in checkout.worktrees.iter().enumerate() {
        let main = index == 0;
        let path = if main {
            checkout.main.as_deref()
        } else {
            Some(listed.path.as_str())
        };
        let Some(path) = path else {
            let why = "the main worktree, with the settings of Claude Code: a separate Git \
                       directory does not tell where it is, so run the command there";
            report.problem("skipped", why);
            continue;
        };
        let common = &checkout.common_dir;
        match git.worktree_at(path, common, main.then_some(common))? {
            Ok(git_dir) => found.push(Worktree {
                standings: standings(git, path)?,
                top: path.to_owned(),
                git_dir,
                main,
            }),
            Err(why) if why == NoWorktree::Missing => {
                report.add("skipped", format!("{path}: {why}"));
            }
            Err(why) => report.problem("skipped", format!("{path}: {why}")),
        }
    }
    Ok(found)
}

/// Lets the guard pass the sidecar's directory name `name` in the clone, if
/// `allow`, and otherwise makes it check the name again.
fn set_allowed_name(
    git: &Git,
    top: &str,
    name: &str,
    allow: bool,
    report: &mut Report,
) -> Result<()> {
    let current = git.config_get(top, ALLOW_KEY)?;
    if allow {
        let state = if current.as_deref() == Some(name) {
            "ok"
        } else {
            git.config_set(top, ALLOW_KEY, name)?;
            "set"
        };
        let why = "the guard passes this name in the clone";
        report.add(state, format!("{ALLOW_KEY} = {name}: {why}"));
    } else if let Some(current) = current {
        git.config_unset(top, ALLOW_KEY)?;
        let why = format!("the guard checks the name {current} again");
        let how = "to let it pass, link with --allow-name";
        report.add("unset", format!("{ALLOW_KEY}: {why}; {how}"));
    }
    Ok(())
}

/// What `link` writes, once everything is found to be in order.
struct Connection<'a> {
    git: &'a Git<'a>,
    /// The sidecar's real path.
    store: &'a str,
    /// The other sidecar that the clone was linked to before.
    previous: Option<&'a str>,
    common_dir: &'a str,
    records: Records,
    report: &'a mut Report,
}

impl Connection<'_> {
    /// Brings the entries of settings whose files and Git directory are both
    /// gone to where those are now, if the clone was moved, and drops them if
    /// the worktree was removed, as by `git worktree remove`.
    fn follow_settings(&mut self, worktrees: &[Worktree]) -> Result<()> {
        let entries: Vec<Entry> = self.records.common().shared().cloned().collect();
        for mut entry in entries {
            let gone = |key| {
                let path = text(&entry, key)?;
                path_kind(path)
                    .is_ok_and(|kind| kind.is_none())
                    .then_some(path)
            };
            let (Some(old), Some(_)) = (gone("git_dir"), gone("file")) else {
                continue;
            };
            let (parent, name) = split(old);
            let git_dir = if basename(parent) == "worktrees" {
                join(&join(self.common_dir, "worktrees"), name)
            } else {
                self.common_dir.to_owned()
            };
            let before = text(&entry, "id").unwrap_or_default().to_owned();
            let id = settings_id(&git_dir);
            let moved =
                path_kind(&git_dir)?.is_some() && self.records.common().shared_entry(&id).is_none();
            if let Some(tree) = worktrees.iter().find(|tree| tree.git_dir == git_dir) {
                let file = join(&tree.top, settings::PATH);
                entry.insert("file".to_owned(), file.into());
            }
            entry.insert("git_dir".to_owned(), git_dir.into());
            self.records.change_common(|record| {
                record.drop_shared(&before);
                if moved {
                    record.put_shared(&id, entry);
                }
            })?;
        }
        Ok(())
    }

    /// Records `entry` as the shared one `id`, or that there is none.
    fn set_shared(&mut self, id: &str, entry: Option<Entry>) -> Result<()> {
        self.records.change_common(|record| match entry {
            Some(entry) => record.put_shared(id, entry),
            None => record.drop_shared(id),
        })?;
        Ok(())
    }

    /// Adds the patterns of the items that Git would show in any worktree to
    /// the clone's exclude file, and returns whether there were any to add.
    fn exclude(&mut self, worktrees: &[Worktree]) -> Result<bool> {
        let present = exclude::read(self.common_dir)?;
        let mut missing = Vec::new();
        for (pattern, standing) in worktrees.iter().flat_map(|tree| patterns(&tree.standings)) {
            let known = missing.contains(&pattern) || present.iter().any(|line| line == pattern);
            if standing == Standing::Shown && !known {
                missing.push(pattern);
            }
        }
        if missing.is_empty() {
            return Ok(false);
        }
        let file = exclude::path(self.common_dir);
        let recorded = self.records.common().shared_entry("exclude").cloned();
        let with = |added: &[&str]| {
            let recorded = recorded.as_ref().and_then(|entry| entry.get("patterns"));
            let recorded = recorded.and_then(|list| list.as_array());
            let recorded = recorded.into_iter().flatten().filter_map(|v| v.as_str());
            let patterns: BTreeSet<&str> = recorded.chain(added.iter().copied()).collect();
            let patterns: Vec<&str> = patterns.into_iter().collect();
            entry([
                ("kind", "exclude".into()),
                ("file", file.as_str().into()),
                ("patterns", patterns.into()),
            ])
        };
        // Before they are added, so that a call cut off in between leaves
        // them known as the tool's; then only those that it did add.
        self.set_shared("exclude", Some(with(&missing)))?;
        let added = match exclude::add(self.common_dir, &missing) {
            Ok(added) => added,
            Err(e) => {
                self.set_shared("exclude", recorded)?;
                return Err(e.into());
            }
        };
        for pattern in &added {
            self.report.add("added", format!("{pattern} to {file}"));
        }
        self.set_shared("exclude", Some(with(&added)))?;
        Ok(true)
    }

    /// Whether the tool may have an item at `path`, which stands as
    /// `standing`; otherwise it says why not.
    fn may_write(&mut self, path: &str, standing: Standing) -> bool {
        let (state, why) = match standing {
            Standing::Ignored => return true,
            Standing::Tracked => (
                "skipped",
                "the project tracks it, so nothing is written there",
            ),
            Standing::Blocked => ("foreign", "not a directory the tool made; left alone"),
            Standing::Shown => (
                "skipped",
                "a .gitignore rule keeps Git from ignoring it, so nothing is written there",
            ),
        };
        self.report.problem(state, format!("{path}: {why}"));
        false
    }

    /// [`Connection::may_write`], asking Git again, right before writing.
    fn may_still_write(&mut self, path: &str, tree: &Worktree, paths: Paths) -> Result<bool> {
        let standing = standing(self.git, &tree.top, paths)?;
        Ok(self.may_write(path, standing))
    }

    /// Reports an item that was not made, as `failed` says, and returns the
    /// error that has to stop the command instead.
    fn not_written(&mut self, path: &str, failed: connection::Error) -> Result<()> {
        match failed {
            connection::Error::Record(e) => Err(e.into()),
            connection::Error::Item(e) => {
                self.report.unchecked("error", format!("{path}: {e}"));
                Ok(())
            }
        }
    }

    /// Reports an item that is not the tool's, which the record of the
    /// worktree then does not list.
    fn not_ours(&mut self, tree: &Worktree, item: &str, path: &str, used: bool) -> Result<()> {
        self.records
            .change_worktree(&tree.git_dir, |record| record.drop_item(item))?;
        if used {
            let why = "as the tool would make it, but made by someone else; unlink leaves it";
            self.report.add("used", format!("{path}: {why}"));
        } else {
            let why = "not the tool's; left alone";
            self.report.problem("foreign", format!("{path}: {why}"));
        }
        Ok(())
    }

    fn gemini(&mut self, tree: &Worktree) -> Result<()> {
        let path = join(&tree.top, gemini::PATH);
        if !self.may_write(&path, tree.standings.gemini) {
            return Ok(());
        }
        let item = self.records.worktree(&tree.git_dir).item(gemini::PATH);
        let stale = match gemini::inspect(&tree.top, item, self.store) {
            Err(e) => return self.not_written(&path, e.into()),
            Ok(gemini::State::Ours) => {
                // A call cut off before it recorded so may have made it.
                let done = gemini::done(self.store);
                self.records
                    .change_worktree(&tree.git_dir, |record| record.put_item(gemini::PATH, done))?;
                self.report.add("ok", path);
                return Ok(());
            }
            Ok(gemini::State::Used) => return self.not_ours(tree, gemini::PATH, &path, true),
            Ok(gemini::State::Foreign) => return self.not_ours(tree, gemini::PATH, &path, false),
            Ok(gemini::State::Absent) => None,
            Ok(gemini::State::Stale { current }) => Some(current),
        };
        if !self.may_still_write(&path, tree, standing::GEMINI)? {
            return Ok(());
        }
        let (stale, records) = (stale.as_deref(), &mut self.records);
        match gemini::write(&tree.top, &tree.git_dir, self.store, stale, records) {
            Err(e) => self.not_written(&path, e),
            Ok(()) => {
                let state = if stale.is_some() {
                    "replaced"
                } else {
                    "created"
                };
                let target = gemini::target(self.store);
                self.report.add(state, format!("{path} -> {target}"));
                Ok(())
            }
        }
    }

    /// Returns whether the worktree's `.codex/` is the tool's afterwards.
    fn codex(&mut self, tree: &Worktree) -> Result<bool> {
        let path = join(&tree.top, codex::PATH);
        if !self.may_write(&path, tree.standings.codex) {
            return Ok(false);
        }
        let item = self.records.worktree(&tree.git_dir).item(codex::NAME);
        let ours = match codex::inspect(&tree.top, item, self.store, self.previous) {
            Err(e) => {
                self.not_written(&path, e.into())?;
                return Ok(false);
            }
            Ok(codex::State::Absent) => return self.new_codex(tree, &path),
            Ok(codex::State::NotADirectory) => {
                return Ok(self.may_write(&path, Standing::Blocked));
            }
            Ok(codex::State::Used) => {
                self.not_ours(tree, codex::NAME, &path, true)?;
                return Ok(false);
            }
            Ok(codex::State::Foreign) => {
                self.not_ours(tree, codex::NAME, &path, false)?;
                return Ok(false);
            }
            Ok(codex::State::Ours(ours)) => ours,
        };
        let in_order = |ours: &codex::Ours| -> io::Result<bool> {
            Ok(ours.extra()?.is_empty() && ours.config()? == codex::Config::Current)
        };
        match in_order(&ours) {
            Err(e) => return self.not_written(&path, e.into()).map(|()| true),
            Ok(true) => {
                self.report.add("ok", path.as_str());
                if let Err(e) = self.codex_done(tree, &ours) {
                    self.not_written(&path, e)?;
                }
                return Ok(true);
            }
            Ok(false) if !self.may_still_write(&path, tree, standing::CODEX)? => return Ok(false),
            Ok(false) => {}
        }
        if let Err(e) = self.restore_codex(tree, &path, &ours) {
            self.not_written(&path, e)?;
        }
        Ok(true)
    }

    fn new_codex(&mut self, tree: &Worktree, path: &str) -> Result<bool> {
        if !self.may_still_write(path, tree, standing::CODEX)? {
            return Ok(false);
        }
        let made = codex::create(&tree.top, &tree.git_dir, self.store, &mut self.records);
        match made {
            Err(e) => self.not_written(path, e).map(|()| false),
            Ok(()) => {
                let config = join(&tree.top, codex::CONFIG_PATH);
                self.report.add("created", config);
                Ok(true)
            }
        }
    }

    /// Brings the tool's `.codex/` in order: only its `config.toml` in it,
    /// as the tool writes it now. What someone else put there goes into the
    /// sidecar.
    fn restore_codex(
        &mut self,
        tree: &Worktree,
        path: &str,
        ours: &codex::Ours,
    ) -> std::result::Result<(), connection::Error> {
        for name in ours.extra()? {
            self.move_aside(tree, path, ours, &name)?;
        }
        // Only now: where the file system ignores case, one of those may
        // have been config.toml in another spelling.
        let config = ours.config()?;
        let name = codex::CONFIG.as_str();
        match config {
            codex::Config::Current => self.report.add("ok", path),
            codex::Config::Changed if !self.move_aside(tree, path, ours, name)? => return Ok(()),
            _ => {
                ours.write()?;
                let new = config == codex::Config::Missing;
                let state = if new { "created" } else { "restored" };
                self.report.add(state, join(path, name));
            }
        }
        self.codex_done(tree, ours)
    }

    fn codex_done(
        &mut self,
        tree: &Worktree,
        ours: &codex::Ours,
    ) -> std::result::Result<(), connection::Error> {
        let done = ours.done()?;
        self.records
            .change_worktree(&tree.git_dir, |record| record.put_item(codex::NAME, done))?;
        Ok(())
    }

    /// Moves `name` out of the tool's `.codex/` at `path` into the sidecar,
    /// and returns whether it did.
    fn move_aside(
        &mut self,
        tree: &Worktree,
        path: &str,
        ours: &codex::Ours,
        name: &str,
    ) -> std::result::Result<bool, ownership::Error> {
        let from = join(path, name);
        let aside = Aside::open(self.git, self.store, self.common_dir, &tree.git_dir);
        match aside.and_then(|aside| ours.move_aside(name, &aside)) {
            Err(e) => {
                let why = format!("{from}: not the tool's, and cannot be moved aside: {e}");
                self.report.problem("foreign", why);
                Ok(false)
            }
            Ok(to) => {
                // Told before it is recorded, which may fail.
                self.report.add("moved", format!("{from} -> {to}"));
                self.records.change_common(|record| record.add_moved(&to))?;
                Ok(true)
            }
        }
    }

    /// Reports a symlink made by hand into the sidecar.
    fn legacy(&mut self, tree: &Worktree) -> Result<()> {
        for (name, note) in LEGACY {
            let path = join(&tree.top, name);
            if path_kind(&path)? == Some(FileType::Symlink) && contains(self.store, &path)? {
                let why = "points into the sidecar; the hooks tell agents of it, so remove this";
                self.report
                    .problem("legacy", format!("{path}: {why}{note}"));
            }
        }
        Ok(())
    }

    /// Puts the sidecar, and with `deny` the rule against editing `.codex/`,
    /// into the worktree's settings, and takes out a sidecar the tool put
    /// there before.
    fn settings(&mut self, tree: &Worktree, deny: bool) -> Result<()> {
        let settings = match Settings::open(&tree.top) {
            Err(e) => return self.settings_failed(&e),
            Ok(settings) => settings,
        };
        let path = settings.path();
        if !self.may_write(path, tree.standings.settings) {
            return Ok(());
        }
        let id = settings_id(&tree.git_dir);
        let before = self.records.common().shared_entry(&id).cloned();
        let recorded = before.clone().unwrap_or_else(|| {
            entry([
                ("kind", "settings".into()),
                ("git_dir", tree.git_dir.as_str().into()),
                ("rel", settings::PATH.into()),
            ])
        });
        let mut change = Change::default();
        let directories = settings::DIRECTORIES.to_owned();
        let mut stale = added_by_tool(&recorded)
            .remove(&directories)
            .unwrap_or_default();
        stale.retain(|directory| directory != self.store);
        change.remove.insert(directories.clone(), stale);
        change.add.insert(directories, vec![self.store.to_owned()]);
        if deny {
            let rule = vec![CODEX_DENY.to_owned()];
            change.add.insert(settings::DENY.to_owned(), rule);
        }

        let mut changed = match settings.preview(&change) {
            Err(e) => return self.settings_failed(&e),
            Ok(changed) => changed,
        };
        if !changed.added.is_empty() || !changed.removed.is_empty() {
            if !self.may_still_write(path, tree, standing::SETTINGS)? {
                return Ok(());
            }
            // Before they are added, so that a call cut off in between leaves
            // them known as the tool's; then only what it did.
            let planned = settings_entry(&recorded, path, &changed);
            self.set_shared(&id, Some(planned))?;
            changed = match settings.apply(&change) {
                Err(e) => {
                    self.set_shared(&id, before)?;
                    return self.settings_failed(&e);
                }
                Ok(changed) => changed,
            };
        }
        for (lists, state, way) in [
            (&changed.removed, "dropped", "from"),
            (&changed.added, "added", "to"),
        ] {
            for (list, entries) in lists {
                for entry in entries {
                    self.report
                        .add(state, format!("{list} {entry} {way} {path}"));
                }
            }
        }
        if changed.added.is_empty() && changed.removed.is_empty() {
            self.report.add("ok", path);
        }

        let mut done = settings_entry(&recorded, path, &changed);
        let mut added = added_by_tool(&done);
        if let Some(directories) = added.get_mut(settings::DIRECTORIES) {
            directories.retain(|directory| directory == self.store);
        }
        added.retain(|_, entries| !entries.is_empty());
        let keep = !added.is_empty() || done.contains_key("created_dir");
        done.insert("added".to_owned(), json!(added));
        self.set_shared(&id, keep.then_some(done))
    }

    fn settings_failed(&mut self, e: &settings::Error) -> Result<()> {
        let state = match e.kind {
            settings::Kind::LinkedDirectory | settings::Kind::NotAFile => "skipped",
            settings::Kind::NotADirectory => "foreign",
            settings::Kind::Invalid | settings::Kind::Failed => "error",
        };
        if e.kind == settings::Kind::Failed {
            self.report.unchecked(state, e.to_string());
        } else {
            self.report.problem(state, e.to_string());
        }
        Ok(())
    }
}

/// What the common record lists the settings of the worktree with this Git
/// directory as.
fn settings_id(git_dir: &str) -> String {
    format!("settings:{git_dir}")
}

/// The entries in the settings that the record `entry` says the tool added.
fn added_by_tool(entry: &Entry) -> Entries {
    let added = entry.get("added").cloned().unwrap_or_default();
    serde_json::from_value(added).unwrap_or_default()
}

/// The record `recorded` of the settings at `path`, once `changed` is done.
fn settings_entry(recorded: &Entry, path: &str, changed: &Changed) -> Entry {
    let mut entry = recorded.clone();
    entry.insert("file".to_owned(), path.into());
    if changed.made_directory {
        entry.insert("created_dir".to_owned(), true.into());
    }
    if !changed.existed && !changed.added.is_empty() {
        entry.insert("created_file".to_owned(), true.into());
    }
    let mut added = added_by_tool(recorded);
    for (list, entries) in &changed.added {
        let there = added.entry(list.clone()).or_default();
        there.extend(entries.iter().cloned());
        there.sort();
        there.dedup();
    }
    entry.insert("added".to_owned(), json!(added));
    entry
}

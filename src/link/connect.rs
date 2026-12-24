//! `link`: makes the connection between a checkout and its sidecar, or
//! repairs it, in every worktree of the clone that it can reach. See
//! "Linking" in docs/design.md. `doctor` finds the worktrees, and tells of
//! some things, as this does.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use super::{Checkout, Reach, astray, away, mismatch, replaces, sidecar};
use crate::base::posix_path::{basename, join, split};
use crate::base::shlex::quote;
use crate::connection::aside::Aside;
use crate::connection::settings::{self, Changed, Deny, Owned, Settings};
use crate::connection::standing::{self, Paths, Standing, Standings, standing, standings};
use crate::connection::{self, codex, exclude, gemini};
use crate::fsx::{FileType, contains, path_kind};
use crate::git::{Git, NoWorktree};
use crate::ownership::{self, Entry, Records, entry, text};
use crate::prelude::STORE_KEY;
use crate::public::PROVISIONAL_KEY;
use crate::report::{Action, Report};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The directory name that the guard lets the clone carry, in its Git
/// config. Only an explicit `link` sets it: a hook that did would let a
/// staged leak exempt itself.
pub(crate) const ALLOW_KEY: &str = "oss-sidecar.allowName";

/// The path of each item in a worktree, and how it stands there.
fn items(standings: &Standings) -> [(&'static str, Standing); 3] {
    [
        (gemini::PATH, standings.gemini),
        (codex::PATH, standings.codex),
        (settings::PATH, standings.settings),
    ]
}

/// Why nothing is written at a path of the project's.
const TRACKED: &str = "the project tracks it, so nothing is written there";

/// Why Git shows an item that would be the tool's, because of what is at
/// `theirs`.
pub(crate) fn shown_for(theirs: &[String]) -> String {
    let theirs = theirs.join(" and ");
    format!(
        "Git does not ignore it, and link does not hide it, since that would hide {theirs} too, \
         not the tool's; nothing is written there"
    )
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
pub(crate) struct Worktree {
    pub(crate) top: String,
    pub(crate) git_dir: String,
    pub(crate) main: bool,
    pub(crate) standings: Standings,
}

/// Links the clone of the worktree at `top` to the sidecar at `store`, or
/// without one, to that which it is linked to, and returns the roots of the
/// worktrees that it reached. `home` is the user's home directory.
///
/// What was done goes to `report`, also before an error stops it. Running
/// it again goes on from there.
///
/// A `first` link, by `new` or `adopt`, refuses to take the place of another
/// link instead, also one that turned up since they checked.
pub fn link(
    git: &Git,
    home: &str,
    store: Option<&str>,
    top: &str,
    allow_name: bool,
    first: bool,
    report: &mut Report,
) -> Result<Vec<String>> {
    let common_dir = git.common_dir(top)?;
    let _lock = ownership::lock(&common_dir)?;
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
    let checkout = Checkout::with(git, top, common_dir)?;
    let public = &target.manifest.public;
    let mismatch = mismatch(git, public, top)?;
    let bind = mismatch.is_some() && git.remotes(top)?.is_empty();
    if let Some(why) = mismatch.filter(|_| !bind) {
        return Err(format!("{top}: {why}").into());
    }
    let planned = match bind && first {
        true => git.config_get(top, PROVISIONAL_KEY)?,
        false => None,
    };
    checkout.allows(&target.store, home)?;
    let mut worktrees = reachable(git, &checkout, report)?;
    if let Some(why) = astray(top, worktrees.iter().map(|tree| tree.top.as_str())) {
        return Err(why.into());
    }
    // All of them before anything is changed, so that one that cannot be
    // read stops the command first.
    let git_dirs = worktrees.iter().map(|tree| tree.git_dir.as_str());
    let mut records = Records::load(&checkout.common_dir, git_dirs)?;

    let store = target.store.as_str();
    let old = records.common().store();
    if first {
        let planned = planned.as_deref().map(|planned| (planned, public));
        if let Some(why) = replaces(top, store, linked.as_deref(), old, planned) {
            return Err(why.into());
        }
    }
    let previous = old.filter(|old| *old != store).map(str::to_owned);
    if linked.as_deref() != Some(store) {
        git.config_set(top, STORE_KEY, store)?;
        report.add("set", format!("{STORE_KEY} = {store}"));
    }
    // Also on the first link: one cut off midway may leave items that an
    // unlink cannot take, and that still name this sidecar after a link to
    // another. After the link, which makes the guard stop until a link is
    // done, so that a link that could not set it leaves nothing.
    if old != Some(store) {
        records.change_common(|record| record.plan_store(store))?;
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
        common_dir: &checkout.common_dir,
        records,
        unhidden: BTreeMap::new(),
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
        connection.codex(tree)?;
        // Also one that could not be read, or that Git shows.
        let record = connection.records.worktree(&tree.git_dir);
        owns_codex.push((tree, record.item(codex::NAME).is_some()));
        legacy(store, &tree.top, connection.report)?;
    }
    if let Some(main) = &checkout.main {
        let each = settings::per_worktree(main, home)?;
        let any = owns_codex.iter().any(|(_, owns)| *owns);
        let shared = Deny::of(any, checkout.all_reached(&worktrees));
        for (tree, owns) in owns_codex {
            if each || tree.main {
                let own = Deny::of(owns, true);
                connection.settings(tree, if each { own } else { shared })?;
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
pub(crate) fn reachable(
    git: &Git,
    checkout: &Checkout,
    report: &mut Report,
) -> Result<Vec<Worktree>> {
    let mut found = Vec::new();
    for (main, reach) in checkout.reach(git)? {
        match reach {
            Reach::Unknown => {
                let why = "the main worktree, with the settings of Claude Code: a separate Git \
                           directory does not tell where it is, so run the command there";
                report.problem("skipped", why);
            }
            Reach::Away {
                path,
                why: why @ NoWorktree::Missing,
            } => report.add("skipped", away(&path, why)),
            Reach::Away { path, why } => report.problem("skipped", away(&path, why)),
            Reach::Here { path, git_dir } => found.push(Worktree {
                standings: standings(git, &path)?,
                top: path,
                git_dir,
                main,
            }),
        }
    }
    Ok(found)
}

/// The items that `link` lets Git show in every worktree, each with the paths
/// of what is there and not the tool's: a pattern would hide that too,
/// and Git overwrites a file that it ignores without asking, as on a pull.
/// `block` has the patterns that are there already.
pub(crate) fn unhidden(
    worktrees: &[Worktree],
    records: &Records,
    store: &str,
    block: &[String],
) -> BTreeMap<&'static str, Vec<String>> {
    let mut found: BTreeMap<_, Vec<String>> = BTreeMap::new();
    for tree in worktrees {
        let record = records.worktree(&tree.git_dir);
        for (path, standing) in items(&tree.standings) {
            if standing != Standing::Shown || block.contains(&format!("/{path}")) {
                continue;
            }
            // One that cannot be read is told of later.
            let foreign = match path {
                gemini::PATH => {
                    let found = gemini::inspect(&tree.top, record.item(path), store);
                    matches!(found, Ok(gemini::State::Foreign))
                }
                codex::PATH => {
                    let found = codex::inspect(&tree.top, record.item(codex::NAME), store);
                    matches!(found, Ok(codex::State::Foreign))
                }
                // The user's own file, too, is one for this machine alone.
                _ => false,
            };
            if foreign {
                found.entry(path).or_default().push(join(&tree.top, path));
            }
        }
    }
    found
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
    common_dir: &'a str,
    records: Records,
    /// As [`unhidden`] gives them.
    unhidden: BTreeMap<&'static str, Vec<String>>,
    report: &'a mut Report,
}

impl Connection<'_> {
    /// Brings the entry of the main worktree's settings to where its file
    /// and Git directory are now, when the clone moved. Those of linked
    /// worktrees whose file and Git directory are gone are dropped, since `git worktree remove` deletes both: one
    /// made again under the same name is not taken for the removed one.
    fn follow_settings(&mut self, worktrees: &[Worktree]) -> Result<()> {
        let entries = self.records.common().shared();
        let entries = entries
            .filter_map(|entry| Some((settings_gone(entry, self.common_dir)?, entry.clone())));
        let entries: Vec<(Gone, Entry)> = entries.collect();
        for (gone, mut entry) in entries {
            let before = text(&entry, "id").unwrap_or_default().to_owned();
            let git_dir = self.common_dir.to_owned();
            let id = settings::id(&git_dir);
            let moved = gone == Gone::Moved && self.records.common().shared_entry(&id).is_none();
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

    /// Adds the patterns of the items that Git would show in any worktree to
    /// the clone's exclude file, but not one that would hide what is not the
    /// tool's, and returns whether there were any to add.
    fn exclude(&mut self, worktrees: &[Worktree]) -> Result<bool> {
        let present = exclude::read(self.common_dir)?;
        self.unhidden = unhidden(worktrees, &self.records, self.store, &present);
        let mut missing: Vec<String> = Vec::new();
        for (path, standing) in worktrees.iter().flat_map(|tree| items(&tree.standings)) {
            let pattern = format!("/{path}");
            if standing == Standing::Shown
                && !self.unhidden.contains_key(path)
                && !missing.contains(&pattern)
                && !present.contains(&pattern)
            {
                missing.push(pattern);
            }
        }
        if missing.is_empty() {
            return Ok(false);
        }
        let missing: Vec<&str> = missing.iter().map(String::as_str).collect();
        let file = exclude::path(self.common_dir);
        let recorded = self.records.common().shared_entry("exclude").cloned();
        let with = |added: &[&str]| {
            let recorded = recorded.iter().flat_map(exclude::recorded);
            let patterns: BTreeSet<&str> = recorded.chain(added.iter().copied()).collect();
            let patterns: Vec<&str> = patterns.into_iter().collect();
            entry([
                ("kind", "exclude".into()),
                ("file", file.as_str().into()),
                ("patterns", patterns.into()),
            ])
        };
        let common_dir = self.common_dir;
        let add = || exclude::add(common_dir, &missing);
        let added = self.records.plan_shared("exclude", with(&missing), add)??;
        for pattern in &added {
            self.report.add("added", format!("{pattern} to {file}"));
        }
        // Only those that it did add.
        let done = with(&added);
        self.records
            .change_common(|record| record.put_shared("exclude", done))?;
        Ok(true)
    }

    /// Whether the tool may have the item at `path` in the worktree, which
    /// stands as `standing`; otherwise it says why not.
    fn may_write(&mut self, tree: &Worktree, path: &str, standing: Standing) -> bool {
        let (state, why) = match (standing, self.unhidden.get(path)) {
            (Standing::Ignored, _) => return true,
            (Standing::Tracked, _) => ("skipped", TRACKED.to_owned()),
            (Standing::Blocked, _) => {
                let why = "not a directory the tool made; left alone";
                ("foreign", why.to_owned())
            }
            (Standing::Shown, Some(theirs)) => ("skipped", shown_for(theirs)),
            (Standing::Shown, None) => {
                let why = "another rule keeps Git from ignoring it (see doctor), so nothing is \
                           written there";
                ("skipped", why.to_owned())
            }
        };
        let path = join(&tree.top, path);
        self.report.problem(state, format!("{path}: {why}"));
        false
    }

    /// [`Connection::may_write`], asking Git again, right before writing.
    fn may_still_write(&mut self, tree: &Worktree, paths: Paths) -> Result<bool> {
        let standing = standing(self.git, &tree.top, paths)?;
        Ok(self.may_write(tree, paths[0], standing))
    }

    /// Reports an item that the project tracks. The record lets go of it,
    /// unless what the tool made is still there, as `left` says.
    fn tracked(&mut self, tree: &Worktree, item: &str, path: &str, left: bool) -> Result<()> {
        if left {
            let why = "the project tracks it, but what the tool writes there is still in it; left \
                       alone, and doctor says whether Git holds the sidecar's path";
            self.report.problem("skipped", format!("{path}: {why}"));
            return Ok(());
        }
        self.records
            .change_worktree(&tree.git_dir, |record| record.drop_item(item))?;
        self.report.add("note", format!("{path}: {TRACKED}"));
        Ok(())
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
            report_used(self.report, path);
        } else {
            let why = "not the tool's; left alone";
            self.report.problem("foreign", format!("{path}: {why}"));
        }
        Ok(())
    }

    fn gemini(&mut self, tree: &Worktree) -> Result<()> {
        let path = join(&tree.top, gemini::PATH);
        let item = self.records.worktree(&tree.git_dir).item(gemini::PATH);
        let found = match gemini::inspect(&tree.top, item, self.store) {
            Err(e) => return self.not_written(&path, e.into()),
            Ok(found) => found,
        };
        match tree.standings.gemini {
            Standing::Tracked => {
                return self.tracked(tree, gemini::PATH, &path, found.leads_to_sidecar());
            }
            Standing::Shown if found == gemini::State::Foreign => {}
            standing if !self.may_write(tree, gemini::PATH, standing) => return Ok(()),
            _ => {}
        }
        let stale = match found {
            gemini::State::Ours => {
                // A call cut off before it recorded so may have made it.
                let done = gemini::done(self.store);
                self.records
                    .change_worktree(&tree.git_dir, |record| record.put_item(gemini::PATH, done))?;
                self.report.add("ok", path);
                return Ok(());
            }
            gemini::State::Used => return self.not_ours(tree, gemini::PATH, &path, true),
            gemini::State::Foreign => return self.not_ours(tree, gemini::PATH, &path, false),
            gemini::State::Absent => None,
            gemini::State::Stale { current } => Some(current),
        };
        if !self.may_still_write(tree, standing::GEMINI)? {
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

    /// Afterwards, the record says whether the worktree's `.codex/` is the
    /// tool's.
    fn codex(&mut self, tree: &Worktree) -> Result<()> {
        let path = join(&tree.top, codex::PATH);
        let item = self.records.worktree(&tree.git_dir).item(codex::NAME);
        let found = codex::inspect(&tree.top, item, self.store);
        let found = found.and_then(|found| Ok((codex::holds_config(&found)?, found)));
        let (left, found) = match found {
            Err(e) => return self.not_written(&path, e.into()),
            Ok(found) => found,
        };
        match tree.standings.codex {
            Standing::Tracked => return self.tracked(tree, codex::NAME, &path, left),
            Standing::Shown if matches!(found, codex::State::Foreign) => {}
            standing if !self.may_write(tree, codex::PATH, standing) => {
                if standing == Standing::Blocked {
                    let drop = |record: &mut ownership::Record| record.drop_item(codex::NAME);
                    self.records.change_worktree(&tree.git_dir, drop)?;
                }
                return Ok(());
            }
            _ => {}
        }
        let ours = match found {
            codex::State::Absent => return self.new_codex(tree, &path),
            codex::State::Used => return self.not_ours(tree, codex::NAME, &path, true),
            codex::State::Foreign => return self.not_ours(tree, codex::NAME, &path, false),
            codex::State::Ours(ours) => ours,
        };
        let in_order = |ours: &codex::Ours| -> io::Result<bool> {
            Ok(ours.extra()?.is_empty() && ours.config()? == codex::Config::Current)
        };
        let made = match in_order(&ours) {
            Err(e) => Err(e.into()),
            Ok(true) => {
                self.report.add("ok", path.as_str());
                ours.record_done(&tree.git_dir, &mut self.records)
            }
            Ok(false) if !self.may_still_write(tree, standing::CODEX)? => return Ok(()),
            Ok(false) => self.restore_codex(tree, &path, &ours),
        };
        match made {
            Err(e) => self.not_written(&path, e),
            Ok(()) => Ok(()),
        }
    }

    fn new_codex(&mut self, tree: &Worktree, path: &str) -> Result<()> {
        if !self.may_still_write(tree, standing::CODEX)? {
            return Ok(());
        }
        let made = codex::create(&tree.top, &tree.git_dir, self.store, &mut self.records);
        match made {
            // A directory that it made is recorded, also without its file.
            Err(e) => self.not_written(path, e),
            Ok(()) => {
                let config = join(&tree.top, codex::CONFIG_PATH);
                self.report.add("created", config);
                Ok(())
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
            self.move_aside(path, ours, &name)?;
        }
        // Only now: where the file system ignores case, one of those may
        // have been config.toml in another spelling.
        let config = ours.config()?;
        let name = codex::CONFIG.as_str();
        match config {
            codex::Config::Current => self.report.add("ok", path),
            codex::Config::Changed if !self.move_aside(path, ours, name)? => return Ok(()),
            _ => {
                ours.write()?;
                let new = config == codex::Config::Missing;
                let state = if new { "created" } else { "restored" };
                self.report.add(state, join(path, name));
            }
        }
        ours.record_done(&tree.git_dir, &mut self.records)
    }

    /// Moves `name` out of the tool's `.codex/` at `path` into the sidecar,
    /// and returns whether it did.
    fn move_aside(
        &mut self,
        path: &str,
        ours: &codex::Ours,
        name: &str,
    ) -> std::result::Result<bool, ownership::Error> {
        let from = join(path, name);
        let aside = Aside::open(self.git, self.store);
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

    /// Puts the sidecar into the worktree's settings, does with the rule
    /// against editing `.codex/` as `deny` says, and takes out a sidecar the
    /// tool put there before.
    fn settings(&mut self, tree: &Worktree, deny: Deny) -> Result<()> {
        let settings = match Settings::open(&tree.top) {
            Err(e) => return self.settings_failed(&e),
            Ok(settings) => settings,
        };
        let path = settings.path();
        if !self.may_write(tree, settings::PATH, tree.standings.settings) {
            return Ok(());
        }
        let id = settings::id(&tree.git_dir);
        let owned = Owned::new(self.records.common(), &tree.git_dir);
        let change = owned.change(self.store, deny);
        let mut changed = match settings.preview(&change) {
            Err(e) => return self.settings_failed(&e),
            Ok(changed) => changed,
        };
        if !changed.is_empty() {
            if !self.may_still_write(tree, standing::SETTINGS)? {
                return Ok(());
            }
            let planned = owned.planned(path, &changed);
            let apply = || settings.apply(&change);
            changed = match self.records.plan_shared(&id, planned, apply)? {
                Err(e) => return self.settings_failed(&e),
                Ok(changed) => changed,
            };
        }
        report_settings(self.report, &changed, path);
        if changed.is_empty() {
            self.report.add("ok", path);
        }
        let done = owned.done(path, &changed, self.store, deny);
        self.records.change_common(|record| match done {
            Some(done) => record.put_shared(&id, done),
            None => record.drop_shared(&id),
        })?;
        Ok(())
    }

    fn settings_failed(&mut self, e: &settings::Error) -> Result<()> {
        settings_failed(self.report, e);
        Ok(())
    }
}

/// Reports each symlink made by hand in the worktree at `top` that leads into
/// the sidecar at `store`.
pub(crate) fn legacy(store: &str, top: &str, report: &mut Report) -> io::Result<()> {
    for (name, note) in LEGACY {
        let path = join(top, name);
        if path_kind(&path)? == Some(FileType::Symlink) && contains(store, &path)? {
            let why = "points into the sidecar; the hooks tell agents of it, so remove this";
            report.problem("legacy", format!("{path}: {why}{note}"));
        }
    }
    Ok(())
}

/// Reports an item as the tool would make it, which someone else made.
pub(crate) fn report_used(report: &mut Report, path: &str) {
    let why = "as the tool would make it, but made by someone else; unlink leaves it";
    report.add("used", format!("{path}: {why}"));
}

/// Reports the entries that `changed` took out of and put into the settings
/// at `path`.
pub(super) fn report_settings(report: &mut Report, changed: &Changed, path: &str) {
    for (list, entries) in &changed.removed {
        for entry in entries {
            report.did(Action::Dropped, format!("{list} {entry} from {path}"));
        }
    }
    for (list, entries) in &changed.added {
        for entry in entries {
            report.add("added", format!("{list} {entry} to {path}"));
        }
    }
}

/// What became of the worktree whose settings the record's entry `entry`
/// is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Gone {
    /// A linked worktree, which `git worktree remove` takes with its Git
    /// directory.
    Removed,
    /// The main worktree, which moved with its Git directory.
    Moved,
}

/// What became of the worktree whose settings `entry` is of, which the clone
/// with the common Git directory `common_dir` records; None where nothing
/// did.
///
/// A main worktree is always this clone's, so its entry is of another place
/// only once the clone moved, or was copied, whatever is there by now, such
/// as a new clone. A linked worktree is gone once its Git directory and its
/// file both are.
pub(super) fn settings_gone(entry: &Entry, common_dir: &str) -> Option<Gone> {
    let git_dir = text(entry, "git_dir")?;
    let (parent, _) = split(git_dir);
    if basename(parent) != "worktrees" {
        return (git_dir != common_dir).then_some(Gone::Moved);
    }
    let gone = |path: &str| path_kind(path).is_ok_and(|kind| kind.is_none());
    (gone(git_dir) && text(entry, "file").is_some_and(gone)).then_some(Gone::Removed)
}

/// Reports settings that were not read or not written.
pub(crate) fn settings_failed(report: &mut Report, e: &settings::Error) {
    match e {
        settings::Error::Refused(why) => report.problem("skipped", why.as_str()),
        settings::Error::Failed(why) => report.unchecked("error", why.as_str()),
    }
}

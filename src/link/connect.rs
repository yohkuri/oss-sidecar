//! `link`: makes the connection between a checkout and its sidecar, or
//! repairs it, in every worktree of the clone that it can reach. See
//! "Linking" in docs/design.md. `doctor` finds the worktrees, and tells of
//! some things, as this does.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use super::{Checkout, Reach, astray, away, moved, replaces, sidecar};
use crate::base::posix_path::{basename, join, realpath, split};
use crate::base::shlex::quote;
use crate::connection::aside::Aside;
use crate::connection::settings::{self, Changed, Deny, Owned, Settings};
use crate::connection::standing::{self, Paths, Standing, Standings, standing, standings};
use crate::connection::{self, codex, exclude, gemini};
use crate::fsx::{FileType, Found, contains, path_kind, read_regular};
use crate::git::{self, Git, NoWorktree, holds};
use crate::ownership::{self, Entry, Records, entry, text};
use crate::prelude::STORE_KEY;
use crate::public::{PROVISIONAL_KEY, mismatch};
use crate::report::{Action, Report};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The directory name that the guard lets the clone carry, in its Git
/// config. Only an explicit `link` sets it: a hook that did would let a
/// staged leak exempt itself.
pub(crate) const ALLOW_KEY: &str = "oss-sidecar.allowName";

/// The paths of each item in a worktree, and how it stands there.
fn items(standings: &Standings) -> [(Paths, Standing); 3] {
    [
        (standing::GEMINI, standings.gemini),
        (standing::CODEX, standings.codex),
        (standing::SETTINGS, standings.settings),
    ]
}

/// Why nothing is written at a path of the project's.
const TRACKED: &str = "the project tracks it, so nothing is written there";

/// What to do about something of the tool's at a path that the project has a
/// file of its own at.
pub(crate) const IN_PLACE: &str = "the project tracks it, but what the tool wrote is in the \
                                   worktree in its place; git restore puts the project's back";

/// What to add on something of the user's that leads to the sidecar.
pub(super) const LEADS: &str = "; it leads to the sidecar, so do not add it to Git";

/// Why the tool writes no settings where [`Settings::open`] goes through a
/// `.claude` that stands as [`Standing::Blocked`].
pub(crate) const APART: &str = "in a repository of its own, whose Git would show the sidecar's \
                                path there; nothing is written, so add the sidecar with \
                                /add-dir or --add-dir. What an earlier version wrote there goes \
                                with unlink";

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
        block: Vec::new(),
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
    // One that Git gives no answer for, doctor tells of.
    let state = standing(git, store, standing::STATE);
    if let Ok(state) = state
        && state != Standing::Ignored
    {
        let path = join(store, standing::STATE.item);
        let tracked = match state {
            Standing::Tracked => ", and take it out of Git with git rm -r --cached .state",
            _ => "",
        };
        let why = format!(
            "not an ignored, untracked directory in the sidecar, so hooks keep no state there, \
             and tell little; have the sidecar's .gitignore list /.state/{tracked}"
        );
        connection
            .report
            .problem("not-ignored", format!("{path}: {why}"));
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
    Err(format!("the sidecar {linked} is not there; {}", moved(top)).into())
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

/// The items that `link` adds no pattern for, each with the paths of what is
/// there, shown by Git and not the tool's: a pattern would hide that too, and
/// Git overwrites a file that it ignores without asking, as on a pull. What
/// leads to the sidecar is hidden all the same. `block` has the patterns that
/// are there already.
pub(crate) fn unhidden(
    git: &Git,
    worktrees: &[Worktree],
    records: &Records,
    store: &str,
    block: &[String],
) -> std::result::Result<BTreeMap<&'static str, Vec<String>>, git::Error> {
    let mut found: BTreeMap<_, Vec<String>> = BTreeMap::new();
    for tree in worktrees {
        let record = records.worktree(&tree.git_dir);
        for (paths, standing) in items(&tree.standings) {
            if hidden(block, paths) {
                continue;
            }
            // One that cannot be read is told of later.
            let foreign = match (paths.item, standing) {
                (gemini::PATH, Standing::Shown) => {
                    let found = gemini::inspect(&tree.top, record.item(gemini::PATH), store);
                    matches!(found, Ok(gemini::State::Foreign))
                        && !names_sidecar(&tree.top, gemini::PATH, &[store])
                }
                (codex::PATH, Standing::Shown) => {
                    let found = codex::inspect(&tree.top, record.item(codex::NAME), store);
                    matches!(found, Ok(codex::State::Foreign))
                        && codex::has_config(&tree.top)
                        && !names_sidecar(&tree.top, codex::PATH, &[store])
                }
                (codex::PATH, Standing::Tracked) => {
                    let stores: Vec<&str> = records.common().stores().chain([store]).collect();
                    config_beside_theirs(git, &tree.top, &stores)?
                }
                // The user's own settings, too, are for this machine alone.
                _ => false,
            };
            if foreign {
                let path = join(&tree.top, paths.written);
                found.entry(paths.item).or_default().push(path);
            }
        }
    }
    Ok(found)
}

/// Whether one of the patterns `block` hides the item with these paths.
pub(crate) fn hidden(block: &[String], paths: Paths) -> bool {
    block.iter().any(|pattern| paths.hidden_by(pattern))
}

/// Whether Git shows a `config.toml` of the user's in the `.codex/` of the
/// worktree at `top`, where the project tracks other files. One that names
/// one of the sidecars at `stores` is not meant.
fn config_beside_theirs(
    git: &Git,
    top: &str,
    stores: &[&str],
) -> std::result::Result<bool, git::Error> {
    // Of what is in a submodule, the clone's patterns hide nothing, and Git
    // fails when asked from outside.
    let submodule = path_kind(&join(top, ".codex/.git")).is_ok_and(|kind| kind.is_some());
    if submodule || !codex::has_config(top) || names_sidecar(top, codex::PATH, stores) {
        return Ok(false);
    }
    Ok(standing(git, top, standing::CODEX_CONFIG)? == Standing::Shown)
}

/// Whether what is at the item's `path` in the worktree at `top`, though not
/// the tool's, leads to one of the sidecars at `stores`, as one made by hand
/// does.
pub(super) fn names_sidecar(top: &str, path: &str, stores: &[&str]) -> bool {
    let file = match path {
        codex::PATH => codex::CONFIG_PATH,
        path => path,
    };
    if is_symlink(top, file) {
        let at = join(top, file);
        // By its path too, since Git would take the symlink of a sidecar that
        // is gone all the same.
        let target = realpath(&at).unwrap_or_default();
        let leads =
            |store: &&str| holds(target.as_bytes(), store) || contains(store, &at).unwrap_or(false);
        return stores.iter().any(leads);
    }
    let found = read_regular(top, file);
    matches!(found, Ok(Found::File(data)) if stores.iter().any(|store| holds(&data, store)))
}

fn is_symlink(top: &str, path: &str) -> bool {
    path_kind(&join(top, path)).is_ok_and(|kind| kind == Some(FileType::Symlink))
}

/// What to tell of the item with these paths in the worktree, which stands as
/// `standing` and is not the tool's. `then` is what comes of it, and `block`
/// the patterns of the tool's in the clone's exclude file.
pub(crate) fn foreign(
    tree: &Worktree,
    paths: Paths,
    standing: Standing,
    store: &str,
    block: &[String],
    then: &str,
) -> String {
    let leads = names_sidecar(&tree.top, paths.item, &[store]);
    let mut more = if leads { LEADS } else { "" }.to_owned();
    let (it, losable) = match paths.item {
        codex::PATH => ("its config.toml", codex::has_config(&tree.top)),
        // Nothing is lost with a symlink to the sidecar.
        path => ("it", !leads || !is_symlink(&tree.top, path)),
    };
    if standing == Standing::Ignored && hidden(block, paths) && losable {
        more += &format!(
            "; Git ignores {it} by the tool's pattern, and so may overwrite it, as on a pull"
        );
        if !leads {
            more += ": to have the project track it, git add -f it";
        }
    }
    let path = join(&tree.top, paths.item);
    format!("{path}: not the tool's; left alone{then}{more}. Once it is gone, link makes its own")
}

/// Whether the index or HEAD of the worktree at `top` gives one of the
/// sidecars at `stores` away at `path`, or may, and tells of each file that
/// does. What is in the worktree does not say: a branch may track a file of
/// its own there, and a leak may be gone from it.
pub(crate) fn gives_away(
    git: &Git,
    top: &str,
    path: &str,
    stores: &[&str],
    report: &mut Report,
) -> bool {
    let files = match git.committed_with(top, path, stores) {
        Ok(files) => files,
        // As where a partial clone lacks a blob.
        Err(e) => {
            let path = join(top, path);
            let why = format!("{path}: whether it holds the sidecar's path is unknown; {e}");
            report.unchecked("unchecked", why);
            return true;
        }
    };
    for file in &files {
        let why = "the index or HEAD holds the sidecar's path; take the file out of the index \
                   with git rm --cached if it is still there, or only the path out of a file \
                   of the project's own, and amend or rebase the commits that hold it. Push none \
                   of them, and unlink only after that: the guard then stops checking the clone";
        report.problem("tracked", format!("{}: {why}", join(top, file)));
    }
    !files.is_empty()
}

/// What of the tool's is in a `.codex/` where the project tracks something.
/// Git puts the project's files into the very directory that the tool made,
/// so only its `config.toml` tells.
pub(crate) enum AmongTheirs<'f> {
    Nothing,
    /// Its `config.toml`, which the project does not track: it goes.
    Config(&'f codex::Ours),
    /// A `config.toml` that stays, whoever made it, and that the user has to
    /// see to, as this says. It names the file, since the files beside it are
    /// the user's or the project's.
    Left(String),
}

/// What of the tool's is in the `.codex/` of the worktree at `top`, `found`
/// there, where the project tracks something. `stores` are the sidecars that
/// a `config.toml` there may name.
pub(crate) fn among_theirs<'f>(
    git: &Git,
    top: &str,
    found: &'f codex::State,
    stores: &[&str],
) -> Result<AmongTheirs<'f>> {
    let written = match found {
        codex::State::Absent | codex::State::Foreign => false,
        codex::State::Used => true,
        codex::State::Ours(ours) => ours.config()?.is_written(),
    };
    let leads = names_sidecar(top, codex::PATH, stores);
    if !written && !leads {
        // Nor can Git be asked about it where `.codex` is a submodule.
        return Ok(AmongTheirs::Nothing);
    }
    let left = |why| AmongTheirs::Left(format!("{}: {why}", join(top, codex::CONFIG_PATH)));
    if !git.tracked_among(top, &[codex::CONFIG_PATH])?.is_empty() {
        return Ok(match written {
            true => left(IN_PLACE),
            false => AmongTheirs::Nothing,
        });
    }
    Ok(match found {
        codex::State::Ours(ours) if written => AmongTheirs::Config(ours),
        _ if leads => left(
            "it leads to the sidecar, and is not the tool's, or was changed since, so do not add \
             it to Git, which may overwrite it while it ignores it, as on a pull; move it out, or \
             take the sidecar's path out of it",
        ),
        _ => AmongTheirs::Nothing,
    })
}

/// Removes the tool's `config.toml` in the worktree at `top`, and that alone.
pub(super) fn remove_config(ours: &codex::Ours, top: &str, report: &mut Report) -> io::Result<()> {
    if !report.dry_run {
        ours.remove_config()?;
    }
    report.did(Action::Removed, join(top, codex::CONFIG_PATH));
    Ok(())
}

/// Removes the tool's `.codex/` in the worktree at `top`, or its
/// `config.toml` alone where others put files beside it, and returns whether
/// the directory is gone, or would be.
pub(super) fn remove_codex(ours: &codex::Ours, top: &str, report: &mut Report) -> io::Result<bool> {
    let (path, config) = (join(top, codex::PATH), join(top, codex::CONFIG_PATH));
    match ours.config()? {
        codex::Config::Missing => {}
        codex::Config::Current | codex::Config::Stale => {
            remove_config(ours, top, report)?;
        }
        codex::Config::Changed => {
            let why = "changed since the tool wrote it; left alone; to keep it, move it out until \
                       the tool's .codex/ is gone";
            report.problem("changed", format!("{config}: {why}"));
            return Ok(false);
        }
    }
    let extra = ours.extra()?;
    if !extra.is_empty() {
        let why = format!(
            "holds files the tool did not write ({}); to keep them, move them out until it is gone",
            extra.join(", ")
        );
        report.problem("kept", format!("{path}: {why}"));
        return Ok(false);
    }
    if !report.dry_run {
        fs::remove_dir(join(top, codex::NAME))?;
    }
    report.did(Action::Removed, path);
    Ok(true)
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
    /// The patterns in the tool's block of the clone's exclude file.
    block: Vec<String>,
    /// As [`unhidden`] gives them.
    unhidden: BTreeMap<&'static str, Vec<String>>,
    report: &'a mut Report,
}

impl Connection<'_> {
    /// Brings the entry of the main worktree's settings to where its file
    /// and Git directory are now, when the clone moved. Those of linked
    /// worktrees whose file and Git directory are gone are dropped, since
    /// `git worktree remove` deletes both: one made again under the same name
    /// is not taken for the removed one.
    fn follow_settings(&mut self, worktrees: &[Worktree]) -> Result<()> {
        let entries = self.records.common().shared();
        let entries = entries
            .filter_map(|entry| Some((settings_gone(entry, self.common_dir)?, entry.clone())));
        let entries: Vec<(Gone, Entry)> = entries.collect();
        let git_dir = self.common_dir;
        let id = settings::id(git_dir);
        let main = worktrees.iter().find(|tree| tree.git_dir == git_dir);
        for (gone, mut entry) in entries {
            let before = text(&entry, "id").unwrap_or_default().to_owned();
            let moved = gone == Gone::Moved && self.records.common().shared_entry(&id).is_none();
            self.records.change_common(|record| {
                record.drop_shared(&before);
                if moved {
                    if let Some(main) = main {
                        let file = join(&main.top, settings::PATH);
                        entry.insert("file".to_owned(), file.into());
                    }
                    entry.insert("git_dir".to_owned(), git_dir.into());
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
        self.block = exclude::read(self.common_dir)?;
        let (records, block) = (&self.records, &self.block);
        self.unhidden = unhidden(self.git, worktrees, records, self.store, block)?;
        let mut missing: Vec<String> = Vec::new();
        for (paths, standing) in worktrees.iter().flat_map(|tree| items(&tree.standings)) {
            let pattern = paths.pattern();
            if standing == Standing::Shown
                && !self.unhidden.contains_key(paths.item)
                && !missing.contains(&pattern)
                && !hidden(&self.block, paths)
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
            self.block.push((*pattern).to_owned());
        }
        // Only those that it did add.
        let done = with(&added);
        self.records
            .change_common(|record| record.put_shared("exclude", done))?;
        Ok(true)
    }

    /// Whether the tool may have the item with these paths in the worktree,
    /// which stands as `standing`; otherwise it says why not.
    fn may_write(&mut self, tree: &Worktree, paths: Paths, standing: Standing) -> bool {
        let (state, why) = match (standing, self.unhidden.get(paths.item)) {
            (Standing::Ignored, _) => return true,
            (Standing::Tracked, _) => ("skipped", TRACKED.to_owned()),
            (Standing::Blocked, _) if paths.item == settings::PATH => ("skipped", APART.to_owned()),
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
        // What others put in a directory of the item's is not meant.
        let path = match standing {
            Standing::Shown => paths.written,
            _ => paths.item,
        };
        let path = join(&tree.top, path);
        self.report.problem(state, format!("{path}: {why}"));
        false
    }

    /// [`Connection::may_write`], asking Git again, right before writing.
    fn may_still_write(&mut self, tree: &Worktree, paths: Paths) -> Result<bool> {
        let standing = standing(self.git, &tree.top, paths)?;
        Ok(self.may_write(tree, paths, standing))
    }

    /// Whether Git holds what the tool made at `path`, as [`gives_away`] has
    /// it, also where the record does not list it: a worktree of a branch that
    /// has it got it from Git.
    fn leaked(&mut self, tree: &Worktree, path: &str) -> bool {
        let stores: Vec<&str> = self.records.common().stores().collect();
        gives_away(self.git, &tree.top, path, &stores, self.report)
    }

    /// Has the record of the worktree no longer list the item with these
    /// paths.
    fn let_go(&mut self, tree: &Worktree, paths: Paths) -> Result<()> {
        let drop = |record: &mut ownership::Record| record.drop_item(paths.name());
        Ok(self.records.change_worktree(&tree.git_dir, drop)?)
    }

    /// Reports an item that the project tracks. The record lets go of it,
    /// unless something of the tool's is in the worktree, of which `left`
    /// tells.
    fn tracked(&mut self, tree: &Worktree, paths: Paths, left: Option<String>) -> Result<()> {
        if let Some(why) = left {
            self.report.problem("skipped", why);
            return Ok(());
        }
        self.let_go(tree, paths)?;
        let path = join(&tree.top, paths.item);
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

    /// Reports an item as the tool would make it, which someone else made and
    /// the record does not list.
    fn used(&mut self, tree: &Worktree, paths: Paths) -> Result<()> {
        self.let_go(tree, paths)?;
        report_used(self.report, &join(&tree.top, paths.item));
        Ok(())
    }

    /// Reports what is at the item's `paths`, stands as `standing`, and is not
    /// the tool's; the record of the worktree then does not list the item.
    fn foreign(&mut self, tree: &Worktree, paths: Paths, standing: Standing) -> Result<()> {
        self.let_go(tree, paths)?;
        let why = foreign(tree, paths, standing, self.store, &self.block, "");
        self.report.problem("foreign", why);
        Ok(())
    }

    /// Takes the tool's own item away where Git shows it, and no pattern may
    /// hide it or another rule outranks that, since `git add` would take it,
    /// and says why. `remove` returns whether it is gone.
    fn withdraw(
        &mut self,
        tree: &Worktree,
        paths: Paths,
        remove: impl FnOnce(&mut Report) -> io::Result<bool>,
    ) -> Result<()> {
        if standing(self.git, &tree.top, paths)? == Standing::Shown {
            let path = join(&tree.top, paths.item);
            match remove(self.report) {
                Err(e) => return self.not_written(&path, e.into()),
                Ok(true) => self.let_go(tree, paths)?,
                Ok(false) => {
                    let why = "Git does not ignore what is left there, so git add takes it; move \
                               it out";
                    self.report.problem("not-ignored", format!("{path}: {why}"));
                    return Ok(());
                }
            }
        }
        self.may_write(tree, paths, Standing::Shown);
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
                if self.leaked(tree, gemini::PATH) {
                    return Ok(());
                }
                let left = found.leads_to_sidecar();
                let left = left.then(|| format!("{path}: {IN_PLACE}"));
                return self.tracked(tree, standing::GEMINI, left);
            }
            Standing::Shown if found == gemini::State::Foreign => {}
            Standing::Shown => {
                let current = found.ours(self.store);
                return self.withdraw(tree, standing::GEMINI, |report| {
                    if let Some(current) = current {
                        gemini::remove(&path, &current)?;
                        report.did(Action::Removed, path.as_str());
                    }
                    Ok(true)
                });
            }
            standing if !self.may_write(tree, standing::GEMINI, standing) => return Ok(()),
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
            gemini::State::Used => return self.used(tree, standing::GEMINI),
            gemini::State::Foreign => {
                return self.foreign(tree, standing::GEMINI, tree.standings.gemini);
            }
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
        let found = match found {
            Err(e) => return self.not_written(&path, e.into()),
            Ok(found) => found,
        };
        match tree.standings.codex {
            Standing::Tracked => return self.tracked_codex(tree, &path, &found),
            Standing::Shown if matches!(found, codex::State::Foreign) => {}
            Standing::Shown => {
                return self.withdraw(tree, standing::CODEX, |report| match &found {
                    codex::State::Ours(ours) => remove_codex(ours, &tree.top, report),
                    _ => Ok(true),
                });
            }
            standing if !self.may_write(tree, standing::CODEX, standing) => {
                if standing == Standing::Blocked {
                    self.let_go(tree, standing::CODEX)?;
                }
                return Ok(());
            }
            _ => {}
        }
        let ours = match found {
            codex::State::Absent => return self.new_codex(tree, &path),
            codex::State::Used => return self.used(tree, standing::CODEX),
            codex::State::Foreign => {
                return self.foreign(tree, standing::CODEX, tree.standings.codex);
            }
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

    /// Does with the `.codex/` at `path`, `found` there, what the project
    /// tracking something in it takes.
    fn tracked_codex(&mut self, tree: &Worktree, path: &str, found: &codex::State) -> Result<()> {
        if self.leaked(tree, codex::PATH) {
            return Ok(());
        }
        let stores = self.records.common().stores().collect::<Vec<_>>();
        let left = match among_theirs(self.git, &tree.top, found, &stores)? {
            AmongTheirs::Nothing => None,
            AmongTheirs::Left(why) => Some(why),
            AmongTheirs::Config(ours) => {
                if let Err(e) = remove_config(ours, &tree.top, self.report) {
                    return self.not_written(path, e.into());
                }
                None
            }
        };
        self.tracked(tree, standing::CODEX, left)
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
            self.move_aside(path, ours, &name);
        }
        // Only now: where the file system ignores case, one of those may
        // have been config.toml in another spelling.
        let config = ours.config()?;
        let name = codex::CONFIG.as_str();
        match config {
            codex::Config::Current => self.report.add("ok", path),
            codex::Config::Changed if !self.move_aside(path, ours, name) => return Ok(()),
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
    fn move_aside(&mut self, path: &str, ours: &codex::Ours, name: &str) -> bool {
        let from = join(path, name);
        let aside = Aside::open(self.git, self.store);
        match aside.and_then(|aside| ours.move_aside(name, &aside)) {
            Err(e) => {
                let why = format!("{from}: not the tool's, and cannot be moved aside: {e}");
                self.report.problem("foreign", why);
                false
            }
            Ok(to) => {
                self.report.add("moved", format!("{from} -> {to}"));
                true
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
        if !self.may_write(tree, standing::SETTINGS, tree.standings.settings) {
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
    /// The main worktree, which moved with its Git directory, or was copied.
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

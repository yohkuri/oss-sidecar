//! `link`: makes the connection between a checkout and its sidecar, or
//! repairs it, in every worktree of the clone that it can reach. See
//! "Linking" in docs/design.md. `doctor` finds the worktrees, and tells of
//! some things, as this does.

use std::cell::LazyCell;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use super::{Checkout, Reach, astray, away, moved, replaces, sidecar};
use crate::approval::{self, SCRIPTS, approved_path};
use crate::base::posix_path::{basename, dirname, join, realpath};
use crate::base::shlex::quote;
use crate::connection::settings::{self, Changed, Deny, Settings};
use crate::connection::standing::{
    self, Paths, Standing, Standings, in_repository, standing, standings,
};
use crate::connection::{self, codex, exclude, gemini};
use crate::fsx::{FileType, Found, contains, holds_just, path_kind, read_regular, same_path};
use crate::git::{self, Git, NoWorktree, holds};
use crate::ownership::{self, Record, Records};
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

/// What to do about a file that the project tracks, once it leads to the
/// sidecar in the worktree.
pub(crate) const TRACKED_LEAD: &str = "Git tracks it, and it holds the sidecar's path or a copy \
                                       of its config.md, so take that out of it, or restore the \
                                       project's own, before you commit it";

/// [`TRACKED_LEAD`] for the settings, which may hold the user's own entries.
pub(crate) const TRACKED_SETTINGS: &str = "the project tracks it, and it holds the sidecar's path \
                                           in the worktree, though not in Git; take that out of \
                                           it, and leave your own entries there, or, if it is \
                                           a symlink, restore the project's own";

/// What to add on something of the user's that leads to the sidecar.
pub(super) const LEADS: &str = "; it leads to the sidecar, so do not add it to Git";

/// What to know of a file that could not be compared with the sidecar's.
pub(super) const UNKNOWN: &str =
    "see that it is no copy of a sidecar's config.md before you add it to Git";

/// Why the tool writes no settings that stand as [`Standing::Apart`].
pub(crate) const APART: &str = "in a repository of its own, whose Git would show the sidecar's \
                                path there; nothing is written, so add the sidecar with \
                                /add-dir or --add-dir, and for the tool's .codex/ put \
                                Edit(/.codex/**) in permissions.deny there by hand. What the \
                                tool wrote there before goes with unlink";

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
    let verified = old == Some(store);
    if linked.as_deref() != Some(store) {
        // What the tool made may lead to the one linked before, also where the
        // record of that is gone, and soon nothing else names it.
        if let Some(linked) = &linked {
            records.change_common(|record| record.plan_store(linked))?;
        }
        // Approved from that one, so not to run under this one.
        for script in approval::withdraw(&checkout.common_dir, &SCRIPTS)? {
            let (name, path) = (crate::NAME, approved_path(&checkout.common_dir, script));
            let why = format!("{path}: approved for the link before; run {name} approve again");
            report.add("removed", why);
        }
        git.config_set(top, STORE_KEY, store)?;
        report.add("set", format!("{STORE_KEY} = {store}"));
    }
    // Also on the first link: one cut off midway may leave items that an
    // unlink cannot take, and that still name this sidecar after a link to
    // another. After the link, which makes the guard stop until a link is
    // done, so that a first link that could not set it leaves nothing.
    if !verified {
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
    if allow_name {
        allow(git, top, basename(store), report)?;
    }

    let mut connection = Connection {
        git,
        store,
        common_dir: &checkout.common_dir,
        records,
        block: Vec::new(),
        unhidden: BTreeMap::new(),
        report,
    };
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
        owns_codex.push((tree, record.codex.is_some()));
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
    let close = |record: &mut Record| record.set_store(store);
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
    let stores = stores(records, store);
    for tree in worktrees {
        let record = records.worktree(&tree.git_dir);
        for (paths, standing) in items(&tree.standings) {
            if hidden(block, paths) {
                continue;
            }
            // One that cannot be read is told of later.
            let foreign = match (paths.item, standing) {
                (gemini::PATH, Standing::Shown) => {
                    let found = gemini::inspect(&tree.top, record.gemini.as_ref(), store);
                    matches!(found, Ok(gemini::State::Foreign))
                        && !names_sidecar(git, &tree.top, gemini::PATH, &stores)
                }
                (codex::PATH, Standing::Shown) => {
                    let found = codex::inspect(&tree.top, record.codex.as_ref(), store);
                    matches!(found, Ok(codex::State::Foreign))
                        && codex::has_config(&tree.top)
                        && !names_sidecar(git, &tree.top, codex::PATH, &stores)
                }
                (codex::PATH, Standing::Tracked) => config_beside_theirs(git, &tree.top, &stores)?,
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
    block.contains(&paths.pattern())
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
    let submodule = in_repository(&join(top, codex::NAME)).unwrap_or(false);
    if submodule || !codex::has_config(top) || names_sidecar(git, top, codex::PATH, stores) {
        return Ok(false);
    }
    Ok(standing(git, top, standing::CODEX_CONFIG)? == Standing::Shown)
}

/// The sidecars that what is in the clone may lead to: that at `store`, and
/// those that the clone's record names.
pub(crate) fn stores<'a>(records: &'a Records, store: &'a str) -> Vec<&'a str> {
    let mut stores: Vec<&str> = records.common().stores().collect();
    if !stores.contains(&store) {
        stores.push(store);
    }
    stores
}

/// [`leads_to_sidecar`], but not where that is unknown.
fn names_sidecar(git: &Git, top: &str, path: &str, stores: &[&str]) -> bool {
    leads_to_sidecar(git, top, path, stores).unwrap_or(false)
}

/// Whether what is at the item's `path` in the worktree at `top`, though not
/// the tool's, leads to one of the sidecars at `stores`, as one made by hand
/// does. So does a `GEMINI.md` with all that the sidecar's `config.md` holds:
/// a copy of the checkout may have followed the symlink. An error is one that
/// keeps the file from being read.
pub(crate) fn leads_to_sidecar(
    git: &Git,
    top: &str,
    path: &str,
    stores: &[&str],
) -> io::Result<bool> {
    let paths = match path {
        // The directory may be the symlink.
        codex::PATH => &[codex::NAME, codex::CONFIG_PATH][..],
        _ => &[path],
    };
    for path in paths {
        let at = join(top, path);
        if Path::new(&at).is_symlink() && symlink_leads(&at, stores)? {
            return Ok(true);
        }
    }
    let path = paths[paths.len() - 1];
    let Found::File(data) = read_regular(top, path)? else {
        return Ok(false);
    };
    if stores.iter().any(|store| holds(&data, store)) {
        return Ok(true);
    }
    if path != gemini::PATH || data.trim_ascii().is_empty() {
        return Ok(false);
    }
    let mut unread = None;
    for store in stores {
        let theirs = gemini::target(store);
        match holds_just(&theirs, &data) {
            Ok(true) if is_theirs(git, top, &theirs, &data) => {}
            Ok(true) => return Ok(true),
            // With other line ends, as the guard finds one.
            Ok(false) if gemini::copies(store).contains(&data) => return Ok(true),
            Ok(false) => {}
            Err(e) => unread = Some(io::Error::new(e.kind(), format!("{theirs}: {e}"))),
        }
    }
    unread.map_or(Ok(false), Err)
}

/// Whether a `GEMINI.md` with `data`, all that `config` holds too, is no copy,
/// since `config` is a symlink to it, or to a file of the project's: one in a
/// worktree of this clone, which Git holds there as it is.
fn is_theirs(git: &Git, top: &str, config: &str, data: &[u8]) -> bool {
    let theirs = || {
        let real = realpath(config).ok()?;
        if realpath(&join(top, gemini::PATH)).ok()? == real {
            return Some(true);
        }
        let around = git::nearest_dot_git(dirname(&real))?;
        let [ours, its] = [top, &around].map(|top| git.common_dir(top).ok());
        if !same_path(&ours?, &its?).ok()? {
            return Some(false);
        }
        let path = Path::new(&real).strip_prefix(&around).ok()?.to_str()?;
        let forms = gemini::forms(data.to_owned());
        let held = |held: &[u8]| forms.iter().any(|form| form == held);
        Some(!git.committed_with(&around, path, held).ok()?.is_empty())
    };
    Path::new(config).is_symlink() && theirs().unwrap_or(false)
}

/// Whether the symlink `at` leads to one of the sidecars at `stores`, or says
/// so, which is what Git takes: what it passes on the way may be a symlink out
/// of the sidecar.
fn symlink_leads(at: &str, stores: &[&str]) -> io::Result<bool> {
    let said = Path::new(dirname(at)).join(fs::read_link(at)?);
    let reals: Vec<String> = said
        .ancestors()
        .filter_map(|path| realpath(path.to_str()?).ok())
        .collect();
    let leads = |store: &&str| {
        // By the path too, since Git would take the symlink of a sidecar that is
        // gone all the same.
        said.starts_with(store)
            || reals.iter().any(|real| {
                Path::new(real).starts_with(store) || contains(store, real).unwrap_or(false)
            })
    };
    Ok(stores.iter().any(leads))
}

/// What to tell of the item with these paths in the worktree, which stands as
/// `standing` and is not the tool's. `stores` are the sidecars that it may lead
/// to, `then` is what comes of it, and `block` the patterns of the tool's in the
/// clone's exclude file.
pub(crate) fn foreign(
    git: &Git,
    tree: &Worktree,
    paths: Paths,
    standing: Standing,
    stores: &[&str],
    block: &[String],
    then: &str,
) -> String {
    let path = join(&tree.top, paths.item);
    let found = leads_to_sidecar(git, &tree.top, paths.item, stores);
    let mut more = match &found {
        Ok(true) => LEADS.to_owned(),
        Ok(false) => String::new(),
        Err(e) => format!("; {e}, so {UNKNOWN}"),
    };
    let leads = matches!(found, Ok(true));
    let (it, losable) = match paths.item {
        codex::PATH => {
            // The Git of a repository of its own goes by no pattern of the clone's.
            let apart = in_repository(&join(&tree.top, codex::NAME)).unwrap_or(false);
            ("its config.toml", !apart && codex::has_config(&tree.top))
        }
        // Nothing is lost with a symlink to the sidecar.
        _ => ("it", !leads || !Path::new(&path).is_symlink()),
    };
    if standing == Standing::Ignored && hidden(block, paths) && losable {
        more += &format!(
            "; Git ignores {it} by the tool's pattern, and so may overwrite it, as on a pull"
        );
        if !leads {
            // It may be a copy from a sidecar that is gone.
            more += ": to have the project track it, if nothing in it is private, git add -f it";
        }
    }
    format!("{path}: not the tool's; left alone{then}{more}. Once it is gone, link makes its own")
}

/// What a file that gives a sidecar away holds, as [`given_away`] finds it.
pub(crate) const GIVES_AWAY: &str = "the sidecar's path or a copy of its config.md";

/// The files at `path` or below it that give one of the sidecars at `stores`
/// away in the index or at HEAD of the worktree at `top`: those that hold its
/// path, or are a copy of its `config.md`.
pub(crate) fn given_away(
    git: &Git,
    top: &str,
    path: &str,
    stores: &[&str],
) -> std::result::Result<Vec<String>, git::Error> {
    // Read only once Git holds something there.
    let copies = LazyCell::new(|| {
        let copies = stores.iter().flat_map(|store| gemini::copies(store));
        copies.collect::<Vec<_>>()
    });
    git.committed_with(top, path, |data| {
        stores.iter().any(|store| holds(data, store)) || copies.iter().any(|copy| copy == data)
    })
}

/// Whether the index or HEAD of the worktree at `top` gives one of the
/// sidecars at `stores` away at `path`, or may, and tells of each file that
/// does, as [`given_away`] has it. What is in the worktree does not say: a branch
/// may track a file of its own there, and a leak may be gone from it.
pub(crate) fn gives_away(
    git: &Git,
    top: &str,
    path: &str,
    stores: &[&str],
    report: &mut Report,
) -> bool {
    let files = match given_away(git, top, path, stores) {
        Ok(files) => files,
        // As where a partial clone lacks a blob.
        Err(e) => {
            let path = join(top, path);
            let why = format!("{path}: whether it gives the sidecar away is unknown; {e}");
            report.unchecked("unchecked", why);
            return true;
        }
    };
    for file in &files {
        let why = format!(
            "the index or HEAD holds {GIVES_AWAY}; if only the index does, git restore --staged \
             takes it out. Else take the file out with git rm --cached, or only that out of a file \
             of the project's own, and amend or rebase the commits that hold it. Push none of \
             them, and unlink only after that: the guard then stops checking the clone"
        );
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
    let leads = names_sidecar(git, top, codex::PATH, stores);
    if !written && !leads {
        // Nor can Git be asked about it where `.codex` is a submodule.
        return Ok(AmongTheirs::Nothing);
    }
    let place = codex::place(top);
    let left = |why| AmongTheirs::Left(format!("{}: {why}", join(top, place)));
    if !git.tracked_among(top, &[place])?.is_empty() {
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

/// Lets the guard pass the sidecar's directory name `name` in the clone.
fn allow(git: &Git, top: &str, name: &str, report: &mut Report) -> Result<()> {
    let state = if git.config_get(top, ALLOW_KEY)?.as_deref() == Some(name) {
        "ok"
    } else {
        git.config_set(top, ALLOW_KEY, name)?;
        "set"
    };
    let why = "the guard passes this name in the clone";
    report.add(state, format!("{ALLOW_KEY} = {name}: {why}"));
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
        let before = self.records.common().exclude.clone();
        let with = |added: &[&str]| {
            let mut patterns = before.clone().unwrap_or_default();
            patterns.extend(added.iter().map(|&pattern| pattern.to_owned()));
            Some(patterns)
        };
        self.records
            .change_common(|record| record.exclude = with(&missing))?;
        let added = exclude::add(self.common_dir, &missing);
        // Only those that it did add: any other there is not the tool's.
        let done = added.as_ref().map_or(before.clone(), |added| with(added));
        self.records.change_common(|record| record.exclude = done)?;
        for pattern in added? {
            self.report.add("added", format!("{pattern} to {file}"));
            self.block.push(pattern.to_owned());
        }
        Ok(true)
    }

    /// Whether the tool may have the item with these paths in the worktree,
    /// which stands as `standing`; otherwise it says why not.
    fn may_write(&mut self, tree: &Worktree, paths: Paths, standing: Standing) -> bool {
        let (state, why) = match (standing, self.unhidden.get(paths.item)) {
            (Standing::Ignored, _) => return true,
            (Standing::Tracked, _) => ("skipped", TRACKED.to_owned()),
            (Standing::Apart, _) => ("skipped", APART.to_owned()),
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
        let drop = |record: &mut Record| match paths.item {
            gemini::PATH => record.gemini = None,
            _ => record.codex = None,
        };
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
        let stores = stores(&self.records, self.store);
        let why = foreign(self.git, tree, paths, standing, &stores, &self.block, "");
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
        let item = &self.records.worktree(&tree.git_dir).gemini;
        let found = match gemini::inspect(&tree.top, item.as_ref(), self.store) {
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
                    .change_worktree(&tree.git_dir, |record| record.gemini = Some(done))?;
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
        let item = &self.records.worktree(&tree.git_dir).codex;
        let found = codex::inspect(&tree.top, item.as_ref(), self.store);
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
        let mut alone = true;
        for name in ours.extra()? {
            alone &= self.move_aside(path, ours, &name);
        }
        // Only now: where the file system ignores case, one of those may
        // have been config.toml in another spelling.
        let config = ours.config()?;
        let name = codex::CONFIG.as_str();
        match config {
            codex::Config::Current if alone => self.report.add("ok", path),
            codex::Config::Current => {}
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
        match ours.move_aside(self.git, self.store, name) {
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
        let before = self.records.worktree(&tree.git_dir).settings.clone();
        let owned = before.clone().unwrap_or_default();
        let change = owned.change(self.store, deny);
        let mut changed = match settings.preview(&change) {
            Err(e) => return self.settings_failed(&e),
            Ok(changed) => changed,
        };
        if !changed.is_empty() {
            if !self.may_still_write(tree, standing::SETTINGS)? {
                return Ok(());
            }
            // First, so that a call cut off after it leaves what it was to
            // add known as the tool's.
            let planned = owned.planned(&changed);
            self.records
                .change_worktree(&tree.git_dir, |record| record.settings = Some(planned))?;
            changed = match settings.apply(&change, self.common_dir) {
                Err(e) => {
                    // Nothing was written: an entry that the user makes later
                    // stays the user's.
                    self.records
                        .change_worktree(&tree.git_dir, |record| record.settings = before)?;
                    return self.settings_failed(&e);
                }
                Ok(changed) => changed,
            };
        }
        report_settings(self.report, &changed, path);
        if changed.is_empty() {
            self.report.add("ok", path);
        }
        let done = owned.done(&changed, self.store, deny);
        self.records
            .change_worktree(&tree.git_dir, |record| record.settings = done)?;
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

/// Reports settings that were not read or not written.
pub(crate) fn settings_failed(report: &mut Report, e: &settings::Error) {
    match e {
        settings::Error::Refused(why) => report.problem("skipped", why.as_str()),
        settings::Error::Failed(why) => report.unchecked("error", why.as_str()),
    }
}

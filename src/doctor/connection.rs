//! Whether what `link` makes in the worktrees of a clone is there and in
//! order, and whether the clone gives any of it away.

use std::collections::BTreeMap;
use std::fmt;
use std::io;

use crate::NAME;
use crate::base::posix_path::{basename, isabs, join};
use crate::base::shlex::quote;
use crate::connection::settings::{self, DENY, Deny, Entries, Owned, Settings};
use crate::connection::standing::{self, Paths, Standing};
use crate::connection::{codex, exclude, gemini};
use crate::fsx::path_kind;
use crate::git::{Git, IgnoreRule};
use crate::link::connect::{
    AmongTheirs, IN_PLACE, Worktree, among_theirs, foreign, gives_away, left_config, legacy,
    reachable, report_used, settings_failed, shown_for, unhidden,
};
use crate::link::{Checkout, astray};
use crate::ownership::Records;
use crate::report::Report;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Checks the items of each worktree that can be reached from the one at
/// `top`, linked to the sidecar at `store`, as `link` would find them, and
/// the settings, and returns the roots of the worktrees. `home` is the user's
/// home directory. An error leaves the rest of them unchecked; `link` stops
/// at it, too.
pub fn check(
    git: &Git,
    home: &str,
    top: &str,
    store: &str,
    report: &mut Report,
) -> Result<Vec<String>> {
    let checkout = Checkout::find(git, top)?;
    let worktrees = reachable(git, &checkout, report)?;
    if let Some(why) = astray(top, worktrees.iter().map(|tree| tree.top.as_str())) {
        report.problem("skipped", why);
    }
    let git_dirs = worktrees.iter().map(|tree| tree.git_dir.as_str());
    let records = Records::load(&checkout.common_dir, git_dirs)?;
    let verified = records.common().store();
    if verified != Some(store) {
        let other = verified.map_or_else(String::new, |other| format!(", but {other}"));
        let why = format!(
            "{NAME} link has not verified {store}{other}; until it does, the guard stops every \
             commit, and hooks repair nothing"
        );
        report.problem("unverified", why);
    }
    let block = exclude::read(&checkout.common_dir)?;
    if block.contains(&format!("/{}", codex::PATH)) {
        let file = exclude::path(&checkout.common_dir);
        let why = format!(
            "/{} in {file}: from an earlier version, it hides your own files there too, which Git \
             may then overwrite, as on a pull; run {NAME} unlink and then, in the sidecar, {NAME} \
             link {}, once. If unlink says that the pattern stays, take that line out of the file \
             before you link",
            codex::PATH,
            quote(top)
        );
        report.problem("stale", why);
    }
    let mut items = Items {
        git,
        store,
        records: &records,
        block: &block,
        unhidden: unhidden(git, &worktrees, &records, store, &block)?,
        report,
    };
    let mut owns_codex = Vec::new();
    for tree in &worktrees {
        let start = items.report.lines.len();
        items.gemini(tree)?;
        let between = items.report.lines.len();
        let owns = items.codex(tree)?;
        let end = items.report.lines.len();
        // One line for those of which nothing was told: a note, too, takes an
        // item off it.
        let mut fine = Vec::new();
        fine.extend((start == between).then_some(gemini::PATH));
        fine.extend((between == end).then_some(codex::PATH));
        if !fine.is_empty() {
            let fine = format!("{}: {}", tree.top, fine.join(" and "));
            items.report.add("ok", fine);
        }
        // Of every worktree, whether or not Claude Code reads them there.
        let given_away =
            tree.standings.settings == Standing::Tracked && items.gives_away(tree, settings::PATH);
        owns_codex.push((tree, owns, given_away));
        legacy(store, &tree.top, items.report)?;
    }
    if let Some(main) = &checkout.main {
        let each = settings::per_worktree(main, home)?;
        let any = owns_codex.iter().any(|(_, owns, _)| *owns);
        let shared = Deny::of(any, checkout.all_reached(&worktrees));
        for (tree, owns, given_away) in owns_codex {
            if (each || tree.main) && !given_away {
                let own = Deny::of(owns, true);
                items.settings(tree, if each { own } else { shared })?;
            }
        }
    } else {
        // `reachable` said why the settings are not checked.
        items.report.incomplete = true;
    }
    for path in records.common().moved() {
        if path_kind(path)?.is_some() {
            let why = "moved out of .codex/ earlier; delete it once you are done with it";
            report.add("note", format!("{path}: {why}"));
        }
    }
    Ok(worktrees.into_iter().map(|tree| tree.top).collect())
}

/// The sidecars that what the tool made may name.
fn stores<'a>(records: &'a Records, store: &'a str) -> Vec<&'a str> {
    records.common().stores().chain([store]).collect()
}

/// Whose the item in a worktree is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Whose {
    Tools,
    Foreign,
    /// Not there, or not known, or none to tell of.
    Other,
}

struct Items<'a> {
    git: &'a Git<'a>,
    store: &'a str,
    records: &'a Records,
    /// The patterns of the tool's in the clone's exclude file.
    block: &'a [String],
    /// As [`unhidden`] gives them.
    unhidden: BTreeMap<&'static str, Vec<String>>,
    report: &'a mut Report,
}

impl Items<'_> {
    /// Whether the tracked item at `path` gives the sidecar away, as
    /// [`gives_away`] has it.
    fn gives_away(&mut self, tree: &Worktree, path: &str) -> bool {
        let stores = stores(self.records, self.store);
        gives_away(self.git, &tree.top, path, &stores, self.report)
    }

    /// Whether `link` may write the item with these paths, which stands as
    /// `standing`; otherwise it says why not, and that it takes the tool's own
    /// item away.
    fn may_write(
        &mut self,
        tree: &Worktree,
        paths: Paths,
        standing: Standing,
        whose: Whose,
    ) -> Result<bool> {
        let shown = join(&tree.top, paths.written);
        match standing {
            // What stands in the way of `.codex/` is what `inspect` finds, and
            // what the project tracks is told before.
            Standing::Ignored | Standing::Blocked | Standing::Tracked => return Ok(true),
            // It is told of as what it is.
            Standing::Shown if whose == Whose::Foreign => return Ok(true),
            Standing::Shown => {
                let takes = match whose {
                    Whose::Tools => {
                        format!("{NAME} link takes it away unless someone changed it, since ")
                    }
                    Whose::Foreign | Whose::Other => String::new(),
                };
                let why = match self.unhidden.get(paths.item) {
                    Some(theirs) if whose == Whose::Tools => format!(
                        "Git does not ignore it, so git add takes it; {takes}to hide it would \
                         hide {} too, not the tool's",
                        theirs.join(" and ")
                    ),
                    Some(theirs) => shown_for(theirs),
                    None => {
                        let why = self.why_shown(tree, paths, &takes)?;
                        format!("Git does not ignore it, so git add takes it; {why}")
                    }
                };
                self.report
                    .problem("not-ignored", format!("{shown}: {why}"));
            }
        }
        Ok(false)
    }

    /// Tells of the item at `path` that the project tracks, and returns
    /// whether the record, which lists it if `recorded`, keeps it: `left`
    /// tells of something of the tool's that `link` leaves in the worktree.
    fn tracked(
        &mut self,
        tree: &Worktree,
        path: &str,
        recorded: bool,
        left: Option<String>,
    ) -> bool {
        if self.gives_away(tree, path) {
            return recorded;
        }
        if let Some(why) = left {
            self.report.problem("tracked", why);
            return recorded;
        }
        let shown = join(&tree.top, path);
        let why = "the project tracks it, so link writes nothing there";
        self.report.add("note", format!("{shown}: {why}"));
        if recorded {
            let why = "the record lists it as the tool's still";
            let why = format!("{shown}: {why}; {NAME} link takes it off");
            self.report.problem("stale", why);
        }
        false
    }

    /// Whether `link` can have Git ignore the item, and the rule that keeps
    /// Git from it, for which `link` does what `takes` says.
    fn why_shown(&self, tree: &Worktree, paths: Paths, takes: &str) -> Result<String> {
        let rules = self.git.ignore_rules(&tree.top, &[paths.written])?;
        let rule = rules.into_iter().flatten().find(IgnoreRule::is_negative);
        // The clone's exclude file, where `link` adds a rule, comes after the
        // .gitignore files of the worktree, and before the user's own file.
        let own = rule
            .as_ref()
            .is_some_and(|rule| !isabs(&rule.source) && basename(&rule.source) == ".gitignore");
        if !own && !self.block.iter().any(|pattern| paths.hidden_by(pattern)) {
            return Ok(format!("{NAME} link adds it to info/exclude"));
        }
        let rule = rule.map_or_else(
            || "another rule".to_owned(),
            |rule| format!("{} in {}", rule.pattern, rule.source),
        );
        Ok(format!(
            "{takes}{rule} outranks the one that link adds, so link writes nothing there"
        ))
    }

    fn unread(&mut self, path: &str, e: impl fmt::Display) {
        self.report.unchecked("unchecked", format!("{path}: {e}"));
    }

    fn missing(&mut self, path: &str) {
        let why = format!("{path}: not there; {NAME} link makes it");
        self.report.problem("missing", why);
    }

    fn stale(&mut self, path: &str) {
        let why = format!("{path}: made for another sidecar; {NAME} link replaces it");
        self.report.problem("stale", why);
    }

    /// `then` is what comes of it.
    fn foreign(&mut self, tree: &Worktree, paths: Paths, standing: Standing, then: &str) {
        let why = foreign(tree, paths, standing, self.store, self.block, then);
        self.report.problem("foreign", why);
    }

    fn gemini(&mut self, tree: &Worktree) -> Result<()> {
        let path = join(&tree.top, gemini::PATH);
        let item = self.records.worktree(&tree.git_dir).item(gemini::PATH);
        let found = gemini::inspect(&tree.top, item, self.store);
        if tree.standings.gemini == Standing::Tracked {
            match found {
                Err(e) => self.unread(&path, e),
                Ok(found) => {
                    let left = found.leads_to_sidecar();
                    let left = left.then(|| format!("{path}: {IN_PLACE}"));
                    self.tracked(tree, gemini::PATH, item.is_some(), left);
                }
            }
            return Ok(());
        }
        let whose = match found {
            Ok(gemini::State::Ours | gemini::State::Stale { .. }) => Whose::Tools,
            Ok(gemini::State::Foreign) => Whose::Foreign,
            _ => Whose::Other,
        };
        let standing = tree.standings.gemini;
        if !self.may_write(tree, standing::GEMINI, standing, whose)? {
            return Ok(());
        }
        match found {
            Err(e) => self.unread(&path, e),
            Ok(gemini::State::Ours) => {}
            Ok(gemini::State::Used) => report_used(self.report, &path),
            Ok(gemini::State::Absent) => self.missing(&path),
            Ok(gemini::State::Foreign) => self.foreign(tree, standing::GEMINI, standing, ""),
            Ok(gemini::State::Stale { .. }) => self.stale(&path),
        }
        Ok(())
    }

    /// Returns whether the worktree's `.codex/` is the tool's, or will be
    /// once `link` makes it, which then also needs its rule in the settings.
    fn codex(&mut self, tree: &Worktree) -> Result<bool> {
        let path = join(&tree.top, codex::PATH);
        let item = self.records.worktree(&tree.git_dir).item(codex::NAME);
        let found = codex::inspect(&tree.top, item, self.store);
        if tree.standings.codex == Standing::Tracked {
            let Ok(found) = found else {
                // `link` stops at it, and the record stays.
                self.tracked(tree, codex::PATH, false, None);
                return Ok(item.is_some());
            };
            let stores = stores(self.records, self.store);
            let left = match among_theirs(self.git, &tree.top, &found, &stores)? {
                AmongTheirs::Left(why) => Some(left_config(&tree.top, why)),
                AmongTheirs::Config(_) | AmongTheirs::Nothing => None,
            };
            return Ok(self.tracked(tree, codex::PATH, item.is_some(), left));
        }
        let whose = match found {
            Ok(codex::State::Ours(_)) => Whose::Tools,
            Ok(codex::State::Foreign) => Whose::Foreign,
            _ => Whose::Other,
        };
        let standing = tree.standings.codex;
        if !self.may_write(tree, standing::CODEX, standing, whose)? {
            return Ok(item.is_some());
        }
        match found {
            Err(e) => {
                self.unread(&path, e);
                return Ok(item.is_some());
            }
            Ok(codex::State::Absent) => {
                self.missing(&path);
                return Ok(true);
            }
            Ok(codex::State::Used) => report_used(self.report, &path),
            Ok(codex::State::Foreign) => {
                let then = format!(", and {NAME} codex refuses to start");
                self.foreign(tree, standing::CODEX, standing, &then);
            }
            Ok(codex::State::Ours(ours)) => {
                if let Err(e) = self.own_codex(tree, &path, &ours) {
                    self.unread(&path, e);
                }
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Checks what is in the tool's `.codex/` at `path`.
    fn own_codex(&mut self, tree: &Worktree, path: &str, ours: &codex::Ours) -> io::Result<()> {
        let (extra, config) = (ours.extra()?, ours.config()?);
        for name in extra {
            let why = format!("not written by the tool; {NAME} link moves it aside");
            self.report
                .problem("foreign", format!("{}: {why}", join(path, &name)));
        }
        let path = join(&tree.top, codex::CONFIG_PATH);
        match config {
            codex::Config::Current => {}
            codex::Config::Missing => self.missing(&path),
            codex::Config::Stale => self.stale(&path),
            codex::Config::Changed => {
                let why = format!("not what the tool wrote; {NAME} link moves it aside");
                self.report.problem("changed", format!("{path}: {why}"));
            }
        }
        Ok(())
    }

    /// Checks the worktree's settings, where `link` does with the rule against
    /// editing `.codex/` as `deny` says: what it would change there is wrong.
    fn settings(&mut self, tree: &Worktree, deny: Deny) -> Result<()> {
        // First, as `link` does: it says why it does not go through a
        // `.claude` that is a symlink.
        let settings = match Settings::open(&tree.top) {
            Err(e) => {
                settings_failed(self.report, &e);
                return Ok(());
            }
            Ok(settings) => settings,
        };
        let standing = tree.standings.settings;
        // Those that give the sidecar away do not get here.
        if standing == Standing::Tracked {
            let why = "the project tracks it, so link does not add the sidecar for Claude Code";
            self.report
                .problem("tracked", format!("{}: {why}", settings.path()));
            return Ok(());
        }
        if !self.may_write(tree, standing::SETTINGS, standing, Whose::Other)? {
            return Ok(());
        }
        let owned = Owned::new(self.records.common(), &tree.git_dir);
        let changed = match settings.preview(&owned.change(self.store, deny)) {
            Err(e) => {
                settings_failed(self.report, &e);
                return Ok(());
            }
            Ok(changed) => changed,
        };
        let path = settings.path();
        let mut tell = |state, entries: &Entries, then: &dyn Fn(&str) -> String| {
            for (list, entries) in entries {
                for entry in entries {
                    let why = format!("{list} {entry} in {path}: {}", then(list));
                    self.report.problem(state, why);
                }
            }
        };
        tell("missing", &changed.added, &|_| {
            format!("not there; {NAME} link adds it")
        });
        tell("stale", &changed.removed, &|list| {
            let why = match list {
                DENY => "for a .codex/ of the tool's, and there is none any more",
                _ => "for another sidecar",
            };
            format!("{why}; {NAME} link drops it")
        });
        if changed.is_empty() {
            self.report.add("ok", path);
        }
        Ok(())
    }
}

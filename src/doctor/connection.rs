//! Whether what `link` makes in the worktrees of a clone is there and in
//! order, and whether the clone gives any of it away.

use std::fmt;
use std::io;

use crate::NAME;
use crate::base::posix_path::{basename, isabs, join};
use crate::connection::settings::{self, Entries, Owned, Settings};
use crate::connection::standing::{self, Paths, Standing};
use crate::connection::{codex, exclude, gemini};
use crate::fsx::path_kind;
use crate::git::{Git, IgnoreRule};
use crate::link::Checkout;
use crate::link::connect::{Worktree, legacy, reachable, report_used, settings_failed};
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
    let mut items = Items {
        git,
        store,
        records: &records,
        block: &block,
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
        for (tree, owns, given_away) in owns_codex {
            if (each || tree.main) && !given_away {
                items.settings(tree, if each { owns } else { any })?;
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

struct Items<'a> {
    git: &'a Git<'a>,
    store: &'a str,
    records: &'a Records,
    /// The patterns of the tool's in the clone's exclude file.
    block: &'a [String],
    report: &'a mut Report,
}

impl Items<'_> {
    /// Whether the tracked item at `path` gives the sidecar away, or may, and
    /// says in which files. What is in the worktree does not tell: a branch
    /// may track a file of its own there, and a leak may be gone from it.
    fn gives_away(&mut self, tree: &Worktree, path: &str) -> bool {
        let files = match self.git.committed_with(&tree.top, path, self.store) {
            Ok(files) => files,
            // As where a partial clone lacks a blob. `link` reads none, and
            // so goes on.
            Err(e) => {
                let why = format!("whether it holds the sidecar's path is unknown; {e}");
                self.unread(&join(&tree.top, path), why);
                return true;
            }
        };
        for file in &files {
            let why = "the index or HEAD holds the sidecar's path; take the file out of the index \
                       with git rm --cached if it is still there, or only the path out of a file \
                       of the project's own, commit that, and push no commit that holds the path";
            self.report
                .problem("tracked", format!("{}: {why}", join(&tree.top, file)));
        }
        !files.is_empty()
    }

    /// Whether `link` may write the item with these paths, which stands as
    /// `standing`; otherwise it says why not.
    fn may_write(&mut self, tree: &Worktree, paths: Paths, standing: Standing) -> Result<bool> {
        let path = paths[0];
        let shown = join(&tree.top, path);
        match standing {
            // What stands in the way of `.codex/` is what `inspect` finds.
            Standing::Ignored | Standing::Blocked => return Ok(true),
            Standing::Tracked if self.gives_away(tree, path) => {}
            Standing::Tracked => {
                let why = "the project tracks it, so link writes nothing there";
                self.report.add("note", format!("{shown}: {why}"));
            }
            Standing::Shown => {
                let why = self.why_shown(tree, paths)?;
                let why = format!("{shown}: Git does not ignore it, so git add takes it; {why}");
                self.report.problem("not-ignored", why);
            }
        }
        Ok(false)
    }

    /// Whether `link` can have Git ignore the item, and the rule that keeps
    /// Git from it.
    fn why_shown(&self, tree: &Worktree, paths: Paths) -> Result<String> {
        // Without the slash of a directory, with which Git names no such rule.
        let asked: Vec<&str> = paths
            .iter()
            .map(|path| path.trim_end_matches('/'))
            .collect();
        let rules = self.git.ignore_rules(&tree.top, &asked)?;
        let shows = |rule: Option<IgnoreRule>| rule.filter(IgnoreRule::is_negative);
        let rules: Vec<_> = rules.into_iter().map(shows).collect();
        // The clone's exclude file, where `link` adds a rule, comes after the
        // .gitignore files of the worktree, and before the user's own file.
        let own = rules[0]
            .as_ref()
            .is_some_and(|rule| !isabs(&rule.source) && basename(&rule.source) == ".gitignore");
        if !own && !self.block.contains(&format!("/{}", paths[0])) {
            return Ok(format!("{NAME} link adds it to info/exclude"));
        }
        let rule = rules.iter().flatten().next().map_or_else(
            || "another rule".to_owned(),
            |rule| format!("{} in {}", rule.pattern, rule.source),
        );
        Ok(format!(
            "{rule} outranks the one that link adds, so link writes nothing there"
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
    fn foreign(&mut self, path: &str, then: &str) {
        let why = format!("not the tool's; left alone{then}. Once it is gone, link makes its own");
        self.report.problem("foreign", format!("{path}: {why}"));
    }

    fn gemini(&mut self, tree: &Worktree) -> Result<()> {
        if !self.may_write(tree, standing::GEMINI, tree.standings.gemini)? {
            return Ok(());
        }
        let path = join(&tree.top, gemini::PATH);
        let item = self.records.worktree(&tree.git_dir).item(gemini::PATH);
        match gemini::inspect(&tree.top, item, self.store) {
            Err(e) => self.unread(&path, e),
            Ok(gemini::State::Ours) => {}
            Ok(gemini::State::Used) => report_used(self.report, &path),
            Ok(gemini::State::Absent) => self.missing(&path),
            Ok(gemini::State::Foreign) => self.foreign(&path, ""),
            Ok(gemini::State::Stale { .. }) => self.stale(&path),
        }
        Ok(())
    }

    /// Returns whether the worktree's `.codex/` is the tool's, or will be
    /// once `link` makes it, which then also needs its rule in the settings.
    fn codex(&mut self, tree: &Worktree) -> Result<bool> {
        if !self.may_write(tree, standing::CODEX, tree.standings.codex)? {
            return Ok(false);
        }
        let path = join(&tree.top, codex::PATH);
        let item = self.records.worktree(&tree.git_dir).item(codex::NAME);
        let verified = self.records.common().store();
        match codex::inspect(&tree.top, item, self.store, verified) {
            Err(e) => self.unread(&path, e),
            Ok(codex::State::Absent) => {
                self.missing(&path);
                return Ok(true);
            }
            Ok(codex::State::Used) => report_used(self.report, &path),
            Ok(codex::State::NotADirectory | codex::State::Foreign) => {
                self.foreign(&path, &format!(", and {NAME} codex refuses to start"));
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

    /// Checks the worktree's settings, which with `deny` need the rule
    /// against editing `.codex/`: what `link` would change there is wrong.
    fn settings(&mut self, tree: &Worktree, deny: bool) -> Result<()> {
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
        if !self.may_write(tree, standing::SETTINGS, standing)? {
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
        let mut tell = |state, entries: &Entries, then: &str| {
            for (list, entries) in entries {
                for entry in entries {
                    let why = format!("{list} {entry} in {path}{then}");
                    self.report.problem(state, why);
                }
            }
        };
        tell(
            "missing",
            &changed.added,
            &format!(": not there; {NAME} link adds it"),
        );
        tell(
            "stale",
            &changed.removed,
            &format!(": for another sidecar; {NAME} link drops it"),
        );
        if changed.is_empty() {
            self.report.add("ok", path);
        }
        Ok(())
    }
}

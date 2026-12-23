//! Whether what `link` makes in the worktrees of a clone is there and in
//! order, and whether the clone gives any of it away.

use std::fmt;

use crate::NAME;
use crate::base::posix_path::{basename, isabs, join};
use crate::connection::settings::{self, Entries, Owned, Settings};
use crate::connection::standing::Standing;
use crate::connection::{codex, exclude, gemini};
use crate::fsx::path_kind;
use crate::git::{self, Git, IgnoreRule};
use crate::link::Checkout;
use crate::link::connect::{Worktree, legacy, reachable, settings_failed, settings_id};
use crate::ownership::Records;
use crate::report::Report;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Checks the items of each worktree that can be reached from the one at
/// `top`, linked to the sidecar at `store`, as `link` would find them, and
/// the settings. `home` is the user's home directory. An error leaves the
/// rest of them unchecked; `link` stops at it, too.
pub fn check(git: &Git, home: &str, top: &str, store: &str, report: &mut Report) -> Result<()> {
    let checkout = Checkout::find(git, top)?;
    let worktrees = reachable(git, &checkout, report)?;
    // Then the settings, which count for every worktree, are not checked.
    report.incomplete |= checkout.main.is_none();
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
        previous: verified.filter(|verified| *verified != store),
        records: &records,
        block: &block,
        report,
    };
    let mut owns_codex = Vec::new();
    for tree in &worktrees {
        let start = items.report.lines.len();
        items.gemini(tree)?;
        let between = items.report.lines.len();
        owns_codex.push((tree, items.codex(tree)?));
        let end = items.report.lines.len();
        // One line for those of which there was nothing to tell.
        let mut fine = Vec::new();
        fine.extend((start == between).then_some(gemini::PATH));
        fine.extend((between == end).then_some(codex::PATH));
        if !fine.is_empty() {
            let fine = format!("{}: {}", tree.top, fine.join(" and "));
            items.report.add("ok", fine);
        }
        legacy(store, &tree.top, items.report)?;
    }
    if let Some(main) = &checkout.main {
        let each = settings::per_worktree(main, home)?;
        let any = owns_codex.iter().any(|(_, owns)| *owns);
        for (tree, owns) in owns_codex {
            if each || tree.main {
                items.settings(tree, if each { owns } else { any })?;
            }
        }
    }
    for path in records.common().moved() {
        if path_kind(path)?.is_some() {
            let why = "moved out of .codex/ earlier; delete it once you are done with it";
            report.add("note", format!("{path}: {why}"));
        }
    }
    Ok(())
}

struct Items<'a> {
    git: &'a Git<'a>,
    store: &'a str,
    /// The other sidecar that the last `link` verified.
    previous: Option<&'a str>,
    records: &'a Records,
    /// The patterns of the tool's in the clone's exclude file.
    block: &'a [String],
    report: &'a mut Report,
}

impl Items<'_> {
    /// Whether `link` may write the item at `path`, which stands as
    /// `standing` and whose content is in `file`; otherwise it says why not.
    fn may_write(
        &mut self,
        tree: &Worktree,
        path: &str,
        file: &str,
        standing: Standing,
    ) -> Result<bool> {
        let shown = join(&tree.top, path);
        match standing {
            // What stands in the way of `.codex/` is what `inspect` finds.
            Standing::Ignored | Standing::Blocked => return Ok(true),
            // What is in the worktree does not tell: a branch may track a
            // file of its own there, and a leak may be gone from it.
            Standing::Tracked if self.git.committed_holds(&tree.top, file, self.store)? => {
                let why = "the index or HEAD holds the sidecar's path; take it out with git rm \
                           --cached, commit that, and push no commit that holds it";
                self.report.problem("tracked", format!("{shown}: {why}"));
            }
            Standing::Tracked if path == settings::PATH => {
                let why = "the project tracks it, so link does not add the sidecar for Claude Code";
                self.report.problem("tracked", format!("{shown}: {why}"));
            }
            Standing::Tracked => {
                let why = "the project tracks it, so link writes nothing there";
                self.report.add("note", format!("{shown}: {why}"));
            }
            Standing::Shown => {
                let why = self.why_shown(tree, path, file)?;
                let why = format!("{shown}: Git does not ignore it, so git add takes it; {why}");
                self.report.problem("not-ignored", why);
            }
        }
        Ok(false)
    }

    /// Whether `link` can have Git ignore the item, and the rule that keeps
    /// Git from it.
    fn why_shown(
        &self,
        tree: &Worktree,
        path: &str,
        file: &str,
    ) -> std::result::Result<String, git::Error> {
        // Asked about a directory with a slash, Git names no rule that shows
        // it. Without one it names none while the directory is not there.
        let asked = [path.trim_end_matches('/'), file];
        let rules = self.git.ignore_rules(&tree.top, &asked)?;
        let shows = |rule: &Option<IgnoreRule>| {
            let rule = rule.as_ref().filter(|rule| rule.is_negative())?;
            Some((rule.pattern.clone(), rule.source.clone()))
        };
        // The clone's exclude file, where `link` adds a rule, comes after the
        // .gitignore files of the worktree, and before the user's own file.
        let outranked = |source: &str| !isabs(source) && basename(source) == ".gitignore";
        let own = shows(&rules[0]).is_some_and(|(_, source)| outranked(&source));
        if !own && !self.block.contains(&format!("/{path}")) {
            return Ok(format!("{NAME} link adds it to info/exclude"));
        }
        let rule = rules.iter().find_map(shows);
        let rule = rule.map_or_else(
            || "another rule".to_owned(),
            |(pattern, source)| format!("{pattern} in {source}"),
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

    fn used(&mut self, path: &str) {
        let why = "as the tool would make it, but made by someone else; unlink leaves it";
        self.report.add("used", format!("{path}: {why}"));
    }

    /// `then` is what comes of it.
    fn foreign(&mut self, path: &str, then: &str) {
        let why = format!("not the tool's; left alone{then}. Once it is gone, link makes its own");
        self.report.problem("foreign", format!("{path}: {why}"));
    }

    fn gemini(&mut self, tree: &Worktree) -> Result<()> {
        if !self.may_write(tree, gemini::PATH, gemini::PATH, tree.standings.gemini)? {
            return Ok(());
        }
        let path = join(&tree.top, gemini::PATH);
        let item = self.records.worktree(&tree.git_dir).item(gemini::PATH);
        match gemini::inspect(&tree.top, item, self.store) {
            Err(e) => self.unread(&path, e),
            Ok(gemini::State::Ours) => {}
            Ok(gemini::State::Used) => self.used(&path),
            Ok(gemini::State::Absent) => self.missing(&path),
            Ok(gemini::State::Foreign) => self.foreign(&path, ""),
            Ok(gemini::State::Stale { .. }) => self.stale(&path),
        }
        Ok(())
    }

    /// Returns whether the worktree's `.codex/` is the tool's.
    fn codex(&mut self, tree: &Worktree) -> Result<bool> {
        if !self.may_write(tree, codex::PATH, codex::CONFIG_PATH, tree.standings.codex)? {
            return Ok(false);
        }
        let path = join(&tree.top, codex::PATH);
        let item = self.records.worktree(&tree.git_dir).item(codex::NAME);
        match codex::inspect(&tree.top, item, self.store, self.previous) {
            Err(e) => self.unread(&path, e),
            Ok(codex::State::Absent) => self.missing(&path),
            Ok(codex::State::Used) => self.used(&path),
            Ok(codex::State::NotADirectory | codex::State::Foreign) => {
                self.foreign(&path, &format!(", and {NAME} codex refuses to start"));
            }
            Ok(codex::State::Ours(ours)) => {
                self.own_codex(tree, &path, &ours);
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Checks what is in the tool's `.codex/` at `path`.
    fn own_codex(&mut self, tree: &Worktree, path: &str, ours: &codex::Ours) {
        let (extra, config) = match (ours.extra(), ours.config()) {
            (Ok(extra), Ok(config)) => (extra, config),
            (Err(e), _) | (_, Err(e)) => return self.unread(path, e),
        };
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
        if !self.may_write(tree, settings::PATH, settings::PATH, standing)? {
            return Ok(());
        }
        let id = settings_id(&tree.git_dir);
        let owned = Owned::new(self.records.common().shared_entry(&id), &tree.git_dir);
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

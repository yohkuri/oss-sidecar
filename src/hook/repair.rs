//! What hooks repair in a linked worktree.
//!
//! At session start, a hook makes the worktree's `GEMINI.md` and `.codex/`
//! where the record does not list them and the path is free, and restores
//! `config.toml` in a `.codex/` that the record shows the tool made. After a
//! tool call and at Stop it only restores that, since Claude Code does not
//! keep its tools out of `.codex/`. Anything more is left for `link`. See
//! "Worktree self-repair", "Ownership" and "Keeping `.codex/` the tool's
//! own" in docs/design.md.

use std::error::Error;
use std::time::Duration;

use crate::NAME;
use crate::base::posix_path::{self, join};
use crate::connection::aside::Aside;
use crate::connection::codex::{self, Config, Ours};
use crate::connection::gemini;
use crate::connection::settings::{self, CODEX_DENY, Settings};
use crate::connection::standing::{Standing, Standings, in_repository, standings};
use crate::git::{self, Git};
use crate::link::connect::{AmongTheirs, among_theirs};
use crate::link::{self, Linked};
use crate::manifest;
use crate::ownership::{self, Record, Records, is_pending};
use crate::prelude::STORE_KEY;

/// How long a hook waits for `link` or another hook to finish.
pub const LOCK_WAIT: Duration = Duration::from_secs(1);
/// What a hook keeps of its deadline for the rest of the call.
pub const LOCK_MARGIN: Duration = Duration::from_secs(1);

/// The session state's key for the problems last told, by worktree.
pub const TOLD: &str = "repair";

/// When a hook repairs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// Also makes what is missing and looks for the deny.
    SessionStart,
    /// After a tool call or at Stop: only restores `config.toml` in the
    /// tool's `.codex/`.
    AfterTool,
}

/// What a repair did and left, in lines for the user, without the prefix
/// that hooks put before each.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// What it changed.
    pub done: Vec<String>,
    /// What it leaves for `link` or `doctor`.
    pub problems: Vec<String>,
    /// What only a session start looks for, and tells each time.
    pub start_problems: Vec<String>,
    /// Whether it wrote `config.toml` in place of another, which a Codex
    /// session that started before has loaded.
    pub replaced: bool,
}

/// Repairs the worktree at `top` toward the sidecar that `linked` verified,
/// and says what was done and what is left. `home` is the user's home
/// directory.
///
/// None when it did not look: for a newer manifest, a link or record that
/// does not hold under the lock, or a lock that stays taken. A later call
/// tries again then, so what was told before still holds.
pub fn run(git: &Git, home: &str, linked: &Linked, top: &str, when: When) -> Option<Found> {
    if linked.target.manifest.newer() {
        return None;
    }
    let mut repair = Repair {
        git,
        home,
        linked,
        top,
        found: Found::default(),
    };
    if when == When::SessionStart && repair.settled() {
        // Both items are as the tool made them: no lock and no Git.
        let deny = repair.deny();
        repair.tell(&deny);
        return Some(repair.found);
    }
    let wait = match git.deadline().remaining() {
        None => LOCK_WAIT,
        Some(left) => left.checked_sub(LOCK_MARGIN)?.min(LOCK_WAIT),
    };
    let repaired = match ownership::lock_within(&linked.common_dir, wait) {
        Ok(None) => return None,
        Ok(Some(_lock)) => repair.locked(when),
        Err(e) => Err(e.into()),
    };
    match repaired {
        Ok(false) => return None,
        Ok(true) => {}
        Err(e) => {
            // What was done is still told; the rest waits for `link`.
            let why =
                format!("the hook could not finish repairing {top} ({e}); run `{NAME} doctor`.");
            repair.found.problems.push(why);
        }
    }
    Some(repair.found)
}

/// Whether the worktree's `.codex/` holds anything but what the tool last
/// wrote there or, given the sidecar `store` that the link names, what it
/// would write for that one. False where the record lists no `.codex/`.
/// Starts no Git: Claude Code's hooks ask it after every tool call.
pub fn codex_drifted(top: &str, store: Option<&str>) -> bool {
    let Some(git_dir) = git::git_dir_from_marker(top) else {
        return false;
    };
    let Ok(record) = Record::load(&git_dir) else {
        return false;
    };
    record
        .item(codex::NAME)
        .is_some_and(|item| codex::drifted(top, item, store))
}

/// Whether the tool's `.codex/` drifted, as [`codex_drifted`] tells it,
/// in the worktree around any of `candidates`, found by looking for `.git`
/// upward along the physical path, as Git does. Starts no Git: it comes
/// before anything else after a tool call that wrote no file.
pub fn drift_near(candidates: &[String]) -> bool {
    let mut seen = Vec::new();
    for directory in candidates.iter().filter(|c| posix_path::isabs(c)) {
        let Some(top) = posix_path::realpath(directory)
            .ok()
            .and_then(|real| git::nearest_dot_git(&real))
        else {
            continue;
        };
        if !seen.contains(&top) {
            if codex_drifted(&top, None) {
                return true;
            }
            seen.push(top);
        }
    }
    false
}

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Repair<'r> {
    git: &'r Git<'r>,
    home: &'r str,
    linked: &'r Linked,
    top: &'r str,
    found: Found,
}

/// Whether Claude Code is kept from editing the tool's `.codex/`.
enum Deny {
    /// It is not known which settings Claude Code reads here.
    Unknown,
    /// The settings at this path lack the rule.
    Lacking(String),
    /// So do these, but `link` writes nothing there, since `.claude` is a
    /// repository of its own.
    Apart(String),
    /// The settings cannot be read, for this reason.
    Unreadable(String),
    Held,
}

impl Deny {
    /// Why the hook may not make the tool's `.codex/` take effect, or None.
    fn why_not(&self) -> Option<String> {
        match self {
            Deny::Unknown => Some(
                "the hook cannot tell which settings.local.json Claude Code reads here".to_owned(),
            ),
            Deny::Lacking(settings) => Some(format!("{settings} lacks {CODEX_DENY}")),
            Deny::Apart(settings) => Some(format!(
                "{settings} lacks {CODEX_DENY}, and is in a repository of its own, where the tool writes nothing"
            )),
            Deny::Unreadable(why) => Some(format!("the hook cannot read the settings ({why})")),
            Deny::Held => None,
        }
    }

    /// The command to run next: `link` adds a missing rule, but settings
    /// that do not read need to be put right first.
    fn next(&self) -> &'static str {
        match self {
            Deny::Unreadable(_) => "doctor",
            Deny::Unknown | Deny::Lacking(_) | Deny::Apart(_) | Deny::Held => "link",
        }
    }
}

impl<'r> Repair<'r> {
    fn store(&self) -> &'r str {
        &self.linked.target.store
    }

    /// Whether the record lists both items, done, and each is still what
    /// the tool made for this sidecar. Read without Git.
    fn settled(&self) -> bool {
        let Some(git_dir) = git::git_dir_from_marker(self.top) else {
            return false;
        };
        let Ok(records) = Records::load(&self.linked.common_dir, [git_dir.as_str()]) else {
            return false;
        };
        let record = records.worktree(&git_dir);
        let gemini = record.item(gemini::PATH);
        let gemini_done = gemini.is_some_and(|item| !is_pending(item))
            && matches!(
                gemini::inspect(self.top, gemini, self.store()),
                Ok(gemini::State::Ours)
            );
        let codex = record.item(codex::NAME);
        gemini_done && codex.is_some_and(|item| !codex::drifted(self.top, item, Some(self.store())))
    }

    /// Reads the link and the records again under the lock, and repairs.
    /// False when they do not hold: an unlink or a relink may have just
    /// finished, and the worktree may have become another's.
    fn locked(&mut self, when: When) -> Result<bool> {
        let common_dir = &self.linked.common_dir;
        let Ok(git_dir) = self.git.worktree_at(self.top, common_dir, None)? else {
            return Ok(false);
        };
        let linked = self.git.config_get(self.top, STORE_KEY)?;
        let holds = linked.is_some_and(|linked| {
            link::resolve_store(&linked).is_ok_and(|real| real == self.store())
        });
        if !holds {
            return Ok(false);
        }
        // Repairs follow only the sidecar that `link` verified; `doctor`
        // says why a record does not read.
        let Ok(mut records) = Records::load(common_dir, [git_dir.as_str()]) else {
            return Ok(false);
        };
        if records.common().store() != Some(self.store()) {
            return Ok(false);
        }
        if !manifest::load(self.store()).is_ok_and(|manifest| !manifest.newer()) {
            return Ok(false);
        }
        let standings = standings(self.git, self.top)?;
        if when == When::SessionStart {
            self.gemini(&git_dir, &standings, &mut records)?;
        }
        self.codex(&git_dir, &standings, &mut records, when)?;
        Ok(true)
    }

    fn gemini(
        &mut self,
        git_dir: &str,
        standings: &Standings,
        records: &mut Records,
    ) -> Result<()> {
        if standings.gemini != Standing::Ignored {
            return Ok(()); // `link` and `doctor` report it
        }
        let path = join(self.top, gemini::PATH);
        let item = records.worktree(git_dir).item(gemini::PATH);
        let recorded = item.is_some();
        let problem = match gemini::inspect(self.top, item, self.store())? {
            gemini::State::Absent if recorded => gone(&path),
            gemini::State::Absent => {
                gemini::write(self.top, git_dir, self.store(), None, records)?;
                let target = gemini::target(self.store());
                let done = format!(
                    "created {path} -> {target}; Antigravity reads it from its next session."
                );
                self.found.done.push(done);
                return Ok(());
            }
            gemini::State::Stale { current } => {
                format!(
                    "{path} points at {current}, not at this sidecar; `{NAME} link` replaces it."
                )
            }
            gemini::State::Foreign if recorded => {
                format!(
                    "{path} was changed after the tool made it, and is left alone; run `{NAME} doctor`."
                )
            }
            gemini::State::Ours => {
                // Also where a call was cut off before it recorded so.
                let done = gemini::done(self.store());
                records.change_worktree(git_dir, |record| record.put_item(gemini::PATH, done))?;
                return Ok(());
            }
            gemini::State::Foreign | gemini::State::Used => return Ok(()),
        };
        self.found.start_problems.push(problem);
        Ok(())
    }

    fn codex(
        &mut self,
        git_dir: &str,
        standings: &Standings,
        records: &mut Records,
        when: When,
    ) -> Result<()> {
        let path = join(self.top, codex::PATH);
        let item = records.worktree(git_dir).item(codex::NAME);
        let (recorded, pending) = (item.is_some(), item.is_some_and(is_pending));
        let state = match standings.codex {
            Standing::Ignored => codex::inspect(self.top, item, self.store())?,
            Standing::Blocked => {
                let problem = format!(
                    "{path} is not a directory the tool made, and Codex loads what it leads to; left alone."
                );
                self.found.problems.push(problem);
                return Ok(());
            }
            Standing::Tracked if recorded => return self.tracked_codex(git_dir, records),
            // `link` and `doctor` report it.
            Standing::Tracked | Standing::Shown => return Ok(()),
        };
        let ours = match state {
            codex::State::Absent if recorded => {
                self.found.problems.push(gone(&path));
                return Ok(());
            }
            codex::State::Absent => {
                if when == When::SessionStart {
                    self.new_codex(git_dir, &path, records)?;
                }
                return Ok(());
            }
            codex::State::Foreign => {
                let whose = if recorded {
                    "is no longer the directory the tool made"
                } else {
                    "holds content the tool did not write"
                };
                let problem =
                    format!("{path} {whose}, and Codex loads it; left alone. Run `{NAME} doctor`.");
                self.found.problems.push(problem);
                return Ok(());
            }
            codex::State::Used => return Ok(()), // `link` and `doctor` say so
            codex::State::Ours(ours) => ours,
        };
        for name in ours.extra()? {
            let problem =
                format!("{path}{name} was not written by the tool; `{NAME} link` moves it aside.");
            self.found.problems.push(problem);
        }
        let deny = (pending || when == When::SessionStart).then(|| self.deny());
        if pending
            && let Some(deny) = &deny
            && let Some(why) = deny.why_not()
        {
            // A `link` cut off before it finished: its config.toml may never
            // have taken effect.
            let next = deny.next();
            let problem = format!(
                "{path} was left unfinished, and is not completed, since {why}; run `{NAME} {next}`."
            );
            self.found.problems.push(problem);
            return Ok(());
        }
        self.restore(git_dir, &path, &ours, records)?;
        if when == When::SessionStart
            && let Some(deny) = &deny
        {
            self.tell(deny);
        }
        Ok(())
    }

    /// Has the record let go of a `.codex/` where the project tracks something
    /// by now, as `link` does, or every call would look into it again. What
    /// the tool wrote and is still there, and a leak, are left for `link`.
    fn tracked_codex(&mut self, git_dir: &str, records: &mut Records) -> Result<()> {
        let stores: Vec<&str> = records.common().stores().collect();
        let item = records.worktree(git_dir).item(codex::NAME);
        let found = codex::inspect(self.top, item, self.store())?;
        // First what one look tells, since the other reads all that the project
        // tracks there.
        let left = !matches!(
            among_theirs(self.git, self.top, &found, &stores)?,
            AmongTheirs::Nothing
        ) || !self
            .git
            .committed_with(self.top, codex::PATH, &stores)?
            .is_empty();
        if left {
            let path = join(self.top, codex::PATH);
            let problem = format!(
                "{path} is the project's by now, but the sidecar's path or a file of the tool's \
                 is left there; run `{NAME} link`, which says what to do."
            );
            self.found.problems.push(problem);
            return Ok(());
        }
        records.change_worktree(git_dir, |record| record.drop_item(codex::NAME))?;
        Ok(())
    }

    fn new_codex(&mut self, git_dir: &str, path: &str, records: &mut Records) -> Result<()> {
        let deny = self.deny();
        match deny.why_not() {
            None => {
                codex::create(self.top, git_dir, self.store(), records)?;
                let config = join(self.top, codex::CONFIG_PATH);
                let done = format!("created {config}; Codex reads it from its next session.");
                self.found.done.push(done);
            }
            Some(why) => {
                let next = deny.next();
                let problem = format!("{path} was not created, since {why}; run `{NAME} {next}`.");
                self.found.start_problems.push(problem);
            }
        }
        Ok(())
    }

    /// Writes the tool's `config.toml` again where it is missing, stale or
    /// changed, and moves a changed one into the sidecar first.
    fn restore(
        &mut self,
        git_dir: &str,
        path: &str,
        ours: &Ours,
        records: &mut Records,
    ) -> Result<()> {
        let config = join(path, codex::CONFIG.as_str());
        let state = ours.config()?;
        if state == Config::Changed {
            let aside = Aside::open(self.git, self.store());
            match aside.and_then(|aside| ours.move_aside(codex::CONFIG.as_str(), &aside)) {
                Err(e) => {
                    let problem = format!(
                        "{config} is not what the tool writes, and cannot be moved aside: {e}."
                    );
                    self.found.problems.push(problem);
                    return Ok(());
                }
                Ok(to) => {
                    let done =
                        format!("moved {config}, which is not what the tool writes, to {to}.");
                    self.found.done.push(done);
                }
            }
        }
        if state != Config::Current {
            ours.write()?;
            self.found.done.push(format!("restored {config}."));
            self.found.replaced = state != Config::Missing;
        }
        // Also where it is current, as after a call cut off before it
        // recorded so; a record as it was is not written again.
        ours.record_done(git_dir, records)?;
        Ok(())
    }

    fn deny(&self) -> Deny {
        let Some(main) = self.linked.main.as_deref() else {
            return Deny::Unknown;
        };
        if settings::per_worktree(main, self.home).unwrap_or(true) {
            return Deny::Unknown;
        }
        let settings = match Settings::open(main) {
            Err(e) => return Deny::Unreadable(e.to_string()),
            Ok(settings) => settings,
        };
        match settings.has_codex_deny() {
            Ok(true) => Deny::Held,
            Ok(false) if in_repository(main).unwrap_or(false) => {
                Deny::Apart(settings.path().to_owned())
            }
            Ok(false) => Deny::Lacking(settings.path().to_owned()),
            Err(e) => Deny::Unreadable(e.to_string()),
        }
    }

    /// Tells at session start what speaks against the deny where the tool
    /// owns `.codex/`.
    fn tell(&mut self, deny: &Deny) {
        let codex = join(self.top, codex::PATH);
        let problem = match deny {
            Deny::Lacking(settings) => {
                format!(
                    "{settings} lacks {CODEX_DENY} for the tool's {codex}; `{NAME} link` adds it."
                )
            }
            Deny::Unreadable(why) => format!(
                "the hook cannot read the settings ({why}) to see that Claude Code may not edit the tool's {codex}; run `{NAME} doctor`."
            ),
            // `link` and `doctor` tell of the settings that stand apart.
            Deny::Unknown | Deny::Apart(_) | Deny::Held => return,
        };
        self.found.start_problems.push(problem);
    }
}

fn gone(path: &str) -> String {
    format!("{path}, which the tool made, is gone; `{NAME} link` makes it again.")
}

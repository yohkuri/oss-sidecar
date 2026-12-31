//! PostToolUse, UserPromptSubmit, PreInvocation and Stop, Python's
//! `events`: notices about the branch's handoff note and the sidecar's
//! uncommitted changes, and the translations of the documents the session
//! wrote ([`super::translations`]), kept per session in its state
//! ([`super::session`]); in Claude Code, also the restore of the tool's
//! `.codex/` ([`super::repair`]); and at Stop, a current branch that tracks
//! `.codex/` where Codex trusts the checkout.
//!
//! Stop holds its notices for the next turn, but for those of the note, and a
//! write's notices that reach no model now wait for the next call. Handoff
//! checks only ever give notices; only the translations module continues a
//! turn. See "handoff" and "translations" under Modules, and "Deadlines and
//! failures" and "Event mapping" in docs/design.md.

use std::ffi::OsString;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::repair::{self, When};
use super::session::{self, NEXT_CALL, NEXT_TURN, State, hold, take};
use super::session_start::Told;
use super::translations::{self, Doc, STOP_RESERVE, SetFile, Stopped, time_for};
use super::workspace::{
    TRACKED_TOLD, find_link, first_link, home, tracked_warning, verify, written_files,
};
use super::{Call, PREFIX, Result, prefixed};
use crate::NAME;
use crate::agents::Agent;
use crate::base::digest::sha256;
use crate::base::posix_path::{basename, isabs, realpath};
use crate::git::{self, Call as GitCall, Git, status_paths};
use crate::manifest::{self, Handoff, Translations};
use crate::modules::handoff::{self, Verdict};
use crate::report::Report;

/// How many uncommitted paths a notice names.
const SHOWN: usize = 5;
/// The time that `git status` may take in the sidecar at Stop, so that a slow
/// one costs none of what else Stop tells.
const STATUS_LIMIT: Duration = Duration::from_millis(1500);
/// What the state keeps for a `git status` that failed or took too long.
const STATUS_FAILED: &str = "failed";

/// Fills the call's context and notices for `payload`, after updating the
/// session's state. Most calls end before anything is checked: a tool call
/// that wrote no Markdown file and left `.codex/` as it was, or a
/// model call in Antigravity with nothing held.
pub(super) fn run(
    call: &mut Call,
    payload: &Map<String, Value>,
    git: &Git,
    env: &[(OsString, OsString)],
    cwd: &str,
) -> Result<()> {
    let agent = call.agent;
    let post_tool = call.event == "PostToolUse";
    let stop = call.event == "Stop";
    let watch = agent.watches_codex(&call.event);
    let candidates = agent.workspaces(payload, env, cwd);
    let written = if post_tool {
        // Notes, documents and translations all are such files, though a
        // symlink to one may have any name.
        let markdown = |path: &str| path.ends_with(".md");
        written_files(&agent.written(payload), &candidates, cwd, markdown)
    } else {
        Vec::new()
    };
    if post_tool && written.is_empty() && !watch {
        return Ok(());
    }
    // Every notice here depends on the session's state.
    let Some(name) = session::file_name(agent, agent.session_id(payload)) else {
        return Ok(());
    };
    if post_tool && written.is_empty() && !repair::drift_near(&candidates) {
        return Ok(());
    }
    let turn_start = agent.turn_start(&call.event, payload);
    if call.event == "PreInvocation" && !turn_start {
        let held = first_link(git, &candidates)?;
        if !held.is_some_and(|linked| session::held_for_next_call(&linked, &name)) {
            return Ok(());
        }
    }
    let Some(found) = find_link(git, &candidates)? else {
        return Ok(());
    };
    let top = &found.top;
    call.linked = true;
    call.publish();
    // Without starting Git: the link names the sidecar whose content
    // .codex/ should hold.
    let drifted = watch && {
        let store = isabs(&found.linked)
            .then(|| realpath(&found.linked))
            .transpose()?;
        repair::codex_drifted(top, store.as_deref())
    };
    let root = realpath(top)?;
    let (mut notes, mut docs, mut set_files) = (Vec::new(), Vec::new(), Vec::new());
    if !written.is_empty() {
        notes = handoff::written_notes(&written, &found.linked)?;
        (docs, set_files) = translations::written_paths(&written, &root, &found.linked)?;
    }
    let documents = !docs.is_empty() || !set_files.is_empty();
    if post_tool && !drifted && notes.is_empty() && !(documents && translations_on(&found.linked)) {
        // Neither a watched write nor a repair: no link check.
        return Ok(());
    }
    let home = home(env)?;
    let Some(linked) = verify(call, git, &home, &found)? else {
        return Ok(());
    };
    call.store = Some(linked.target.store.clone());
    // An empty list clears earlier problems once the watched .codex/ settled.
    let problems = if drifted {
        let found = repair::run(git, &home, &linked, top, When::AfterTool);
        git.deadline().check()?;
        found.map(|found| {
            // What was restored stays told, whatever follows.
            call.notices.extend(prefixed(&found.done));
            call.publish();
            prefixed(&found.problems).collect::<Vec<_>>()
        })
    } else {
        watch.then(Vec::new)
    };
    let store = linked.target.store.as_str();
    if !matches!(linked.target.manifest.handoff, Handoff::On(_)) {
        notes.clear();
    }
    let settings = linked.target.manifest.translations.as_ref();
    if settings.is_none() {
        docs.clear();
        set_files.clear();
    }
    let wrote = !notes.is_empty() || !docs.is_empty() || !set_files.is_empty();
    if post_tool && !wrote && (!drifted || problems.is_none()) {
        // Nothing to keep: a repair-only call that did not look writes no
        // state.
        return Ok(());
    }
    // A branch switched within the turn shows here, whatever repair saw.
    let tracked = if stop {
        tracked_warning(git, top, env)?
    } else {
        None
    };
    // All of it, unless the session's state is saved and says what was told.
    let before = call.notices.len();
    let all = problems.iter().chain(&tracked).flatten();
    call.notices.extend(all.cloned());
    call.publish();
    if !session::state_usable(git, store)? {
        return Ok(());
    }
    // Before the state's lock, and bounded, so that the turn's other
    // context is not lost to a slow `git status`.
    let track_start = turn_start && settings.is_some();
    let found = if track_start {
        translations::scan_at_turn_start(git, top)
    } else {
        None
    };
    let at = Event {
        git,
        store,
        top,
        root: &root,
        handoff: &linked.target.manifest.handoff,
        settings,
        agent,
        payload,
    };
    let mut given = None;
    let saved = session::update(git.deadline(), store, &name, |state| {
        let (context, mut notices, block) = if post_tool {
            let (context, notices) = at.after_write(state, &notes, &docs, &set_files)?;
            (context, notices, None)
        } else if stop {
            let (notices, block) = at.stop(state, tracked.as_deref())?;
            (Vec::new(), notices, block)
        } else {
            if track_start {
                translations::note_turn_start(state, agent, payload, found, &root);
            }
            (at.next_context(state, turn_start)?, Vec::new(), None)
        };
        if let Some(problems) = &problems {
            // Problems a repair leaves are told when they change. Stop looks
            // every turn, so one that cleared is told again later.
            notices.extend(session::fresh_notices(state, repair::TOLD, top, problems));
        }
        let all = call.notices.split_off(before);
        given = Some((call.give_saved(context, notices, block), all));
        Ok(())
    });
    if saved.is_err()
        && let Some((given, all)) = given
    {
        // Also at a deadline that comes while the failure is logged.
        call.take_back(given);
        call.notices.extend(all);
        call.publish();
    }
    saved
}

/// Whether the manifest of the sidecar the link `linked` names, read
/// before the link is checked, has `[translations]`; false when it cannot
/// be read, as no module can then use the write. The link's check reads the
/// manifest again from where the link leads, so what it checks is never
/// this early read.
fn translations_on(linked: &str) -> bool {
    isabs(linked) && manifest::load(linked).is_ok_and(|found| found.translations.is_some())
}

/// What tells that the note at `path` is no longer as the session last saw it.
fn changed_note(path: &str) -> String {
    format!(
        "{PREFIX}the handoff note {path} changed since this session last read or wrote it; \
         re-read it before rewriting it."
    )
}

/// A call in the worktree `top`, whose real path is `root` and whose link
/// to the sidecar `store` checked out.
struct Event<'e> {
    git: &'e Git<'e>,
    store: &'e str,
    top: &'e str,
    root: &'e str,
    handoff: &'e Handoff,
    /// The translations module's settings, when it is on.
    settings: Option<&'e Translations>,
    agent: Agent,
    payload: &'e Map<String, Value>,
}

impl Event<'_> {
    /// After a tool call that wrote the notes `notes`, the Markdown files
    /// `docs` and the files `set_files` in translation sets: remembers the
    /// version of this branch's note and the digest each write to a public
    /// document left, and tells of what the lint finds in this branch's note,
    /// of a change that the write to it may have undone, of the notes of other
    /// branches and of what keeps a translation from being recorded, now or,
    /// where the model hears nothing now, at the next call.
    fn after_write(
        &self,
        state: &mut State,
        notes: &[String],
        docs: &[Doc],
        set_files: &[SetFile],
    ) -> Result<(Vec<String>, Vec<String>)> {
        let mut notices = if notes.is_empty() {
            Vec::new()
        } else {
            self.wrote_notes(state, notes)?
        };
        let mut context = notices.clone();
        if let Some(settings) = self.settings
            && (!docs.is_empty() || !set_files.is_empty())
        {
            let now = if docs.is_empty() {
                Value::Null
            } else {
                translations::turn(state, self.agent, self.payload)
            };
            let (more_context, more_notices) = translations::after_write(
                self.git, state, self.top, self.store, settings, self.root, docs, set_files, &now,
            )?;
            context.extend(more_context);
            notices.extend(more_notices);
        }
        if !self.agent.write_notice_now() {
            hold(state, NEXT_CALL, &context);
            return Ok((Vec::new(), Vec::new()));
        }
        Ok((context, notices))
    }

    fn wrote_notes(&self, state: &mut State, notes: &[String]) -> Result<Vec<String>> {
        let told = Told::current(self.git, self.store, self.top)?;
        let mut messages = Vec::new();
        let mut wrote_current = false;
        for path in notes {
            messages.push(match &told {
                Told::Branch { full_ref, note } => {
                    // By name: the directory may be a symlink, and `path` is real.
                    if basename(path) == basename(note) {
                        wrote_current = true;
                        continue;
                    }
                    format!(
                        "{PREFIX}{path} is the handoff note of another branch, not of {}, the \
                         branch here; this branch's note is {note}.",
                        handoff::branch_name(full_ref)
                    )
                }
                Told::Detached => format!(
                    "{PREFIX}{path} is a handoff note, but HEAD is detached here, so no branch's \
                     note applies."
                ),
            });
        }
        if let Told::Branch { note, .. } = &told
            && wrote_current
        {
            if handoff::wrote_over_change(state, note) {
                messages.push(format!(
                    "{PREFIX}the handoff note {note} had changed since this session last read or \
                     wrote it, before this write; check that the write did not undo that change."
                ));
            }
            handoff::remember_version(state, note);
            if let Handoff::On(settings) = self.handoff {
                let mut report = Report::new();
                handoff::lint(note, settings, &mut report);
                // An unread note may have been deleted.
                if report.attention && !report.incomplete {
                    // One notice, however many are held.
                    let found = report.to_string();
                    messages.push(format!(
                        "{PREFIX}after a write, `{NAME} handoff lint` found:\n{}",
                        found.trim_end()
                    ));
                }
            }
        }
        Ok(messages)
    }

    /// At Stop: the tracked `.codex/` when its warning is new, how the note
    /// is, the sidecar's uncommitted changes and the translations of the
    /// documents the session wrote, held for the next turn too, but for the
    /// note and what the turn went on for; and why the turn goes on, if it
    /// does.
    fn stop(
        &self,
        state: &mut State,
        tracked: Option<&[String]>,
    ) -> Result<(Vec<String>, Option<String>)> {
        let mut notices = match tracked {
            Some(tracked) => session::fresh_notices(state, TRACKED_TOLD, self.top, tracked),
            None => Vec::new(),
        };
        let note = match self.handoff {
            Handoff::On(_) => self.handoff_at_stop(state)?,
            _ => Vec::new(),
        };
        notices.extend(self.uncommitted(state)?);
        // Last, so that the documents are read as close to the decision as
        // can be.
        let stopped = match self.settings {
            Some(settings) => translations::at_stop(
                self.git,
                state,
                self.top,
                self.root,
                self.store,
                settings,
                self.agent,
                self.payload,
            )?,
            None => Stopped::default(),
        };
        notices.extend(stopped.held);
        hold(state, NEXT_TURN, &notices);
        notices.extend(note);
        notices.extend(stopped.user);
        Ok((notices, stopped.reason))
    }

    /// When the branch or HEAD is not where the session started, or a Stop
    /// found the note fresh elsewhere, a note that is missing or stale, once
    /// for each branch, HEAD and verdict, for the user alone: the next turn's
    /// context tells the model how the note is by then. And a note that
    /// changed since the session last read or wrote it, unless the start of the
    /// turn told of it, for the user alone too.
    fn handoff_at_stop(&self, state: &mut State) -> Result<Vec<String>> {
        handoff::settle_told(state, true);
        let Told::Branch {
            full_ref,
            note: path,
        } = Told::current(self.git, self.store, self.top)?
        else {
            // The next turn's context says HEAD is detached.
            return Ok(Vec::new());
        };
        let mut notices = Vec::new();
        let head = handoff::head_snapshot(self.git, self.top)?;
        let moved = handoff::start_point(state).map(|start| {
            start[0] != full_ref.as_str()
                || head.as_ref().is_some_and(|head| start[1] != head.as_str())
        });
        match moved {
            None => handoff::remember_start(state, Some(&full_ref), || Ok(head))?,
            Some(false) => {}
            Some(true) => {
                match handoff::verdict(&path, &full_ref, || Ok(head.clone()))? {
                    Verdict::Fresh => {
                        // From now on, a stale note counts wherever HEAD is,
                        // also where the session started.
                        handoff::leave_start(state);
                        if state.get("noticed").is_some_and(|key| key[0] == full_ref) {
                            state.remove("noticed");
                        }
                    }
                    found @ (Verdict::Missing | Verdict::Stale) => {
                        let key = json!([full_ref, head, found.as_str()]);
                        if state.get("noticed") != Some(&key) {
                            notices.push(format!(
                                "{PREFIX}the branch or HEAD changed in this session, and the \
                                 handoff note for {} is {}: {path}.",
                                handoff::branch_name(&full_ref),
                                found.as_str()
                            ));
                            state.insert("noticed".into(), key);
                            handoff::forget_note(state);
                        }
                    }
                    Verdict::Unknown => {}
                }
            }
        }
        if handoff::changed_at_stop(state, &path) {
            notices.push(changed_note(&path));
        }
        Ok(notices)
    }

    /// A notice when the sidecar's uncommitted changes, by path and state,
    /// differ from those at the previous such notice; a clean sidecar
    /// starts over.
    fn uncommitted(&self, state: &mut State) -> Result<Vec<String>> {
        let Some(timeout) = time_for(self.git, STATUS_LIMIT, STOP_RESERVE) else {
            // The next Stop looks again.
            return Ok(Vec::new());
        };
        let args = ["status", "--porcelain", "-z", "--untracked-files=all"];
        let call = GitCall::UNCHECKED.within(timeout);
        let output = match self.git.run(&args, self.store, call) {
            Ok(output) if output.code == 0 => output,
            Ok(_) => return Ok(self.unknown_status(state, "failed")),
            Err(git::Error::Timeout) => return Ok(self.unknown_status(state, "took too long")),
            Err(e) => return Err(e.into()),
        };
        if output.stdout.is_empty() {
            state.remove("uncommitted");
            return Ok(Vec::new());
        }
        let version = sha256(&output.stdout);
        if state.get("uncommitted").and_then(Value::as_str) == Some(version.as_str()) {
            return Ok(Vec::new());
        }
        state.insert("uncommitted".into(), version.into());
        let paths = status_paths(&output.stdout);
        let shown = paths.len().min(SHOWN);
        let more = match paths.len() - shown {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        let shown = paths[..shown].join(", ");
        // The turn may go on, and they may be committed by the model's next one.
        Ok(vec![format!(
            "{PREFIX}when a turn was about to end, the sidecar {} had uncommitted changes: \
             {shown}{more}.",
            self.store
        )])
    }

    /// The notice of a `git status` in the sidecar that gave no answer, for
    /// `why`, once until one does.
    fn unknown_status(&self, state: &mut State, why: &str) -> Vec<String> {
        if state.get("uncommitted").and_then(Value::as_str) == Some(STATUS_FAILED) {
            return Vec::new();
        }
        state.insert("uncommitted".into(), STATUS_FAILED.into());
        vec![format!(
            "{PREFIX}`git status` {why} in the sidecar {}, so its uncommitted changes are \
             unknown; run `{NAME} doctor`.",
            self.store
        )]
    }

    /// The context of a call that is no tool call or Stop: what waits for
    /// the next call, and at a turn's start, what waits for the next turn,
    /// that the branch's note changed since the session last read or wrote it,
    /// and the note when it differs from what the session was told.
    fn next_context(&self, state: &mut State, turn_start: bool) -> Result<Vec<String>> {
        let mut context = take(state, NEXT_CALL);
        if !turn_start {
            return Ok(context);
        }
        context.extend(take(state, NEXT_TURN));
        if matches!(self.handoff, Handoff::Off) {
            return Ok(context);
        }
        // Without a Stop since, the model may not have got what it was told.
        handoff::settle_told(state, false);
        let told = Told::current(self.git, self.store, self.top)?;
        let (full_ref, note) = told.parts();
        let checked = matches!(self.handoff, Handoff::On(_));
        // Before a write of the turn makes that version the session's own.
        if checked
            && let Some(note) = note
            && handoff::changed_at_turn_start(state, note)
        {
            context.push(changed_note(note));
        }
        if handoff::was_told(state, full_ref, note) {
            return Ok(context);
        }
        let verdict = match &told {
            Told::Branch { full_ref, note } if checked => handoff::verdict(note, full_ref, || {
                handoff::head_snapshot(self.git, self.top)
            })?,
            _ => Verdict::Unknown,
        };
        context.push(told.line(verdict));
        handoff::remember_note(state, full_ref, note, checked);
        Ok(context)
    }
}

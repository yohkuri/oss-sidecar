//! PostToolUse, UserPromptSubmit, PreInvocation and Stop, Python's
//! `events`: notices about the branch's handoff note and the sidecar's
//! uncommitted changes, kept per session in its state ([`super::session`]);
//! in Claude Code, also the restore of the tool's `.codex/`
//! ([`super::repair`]); and at Stop, a current branch that tracks `.codex/`
//! where Codex trusts the checkout.
//!
//! Stop holds its notices for the next turn, and a write's notices that
//! reach no model now wait for the next call. Handoff checks only ever give
//! notices. The translations module is not followed here yet. See "handoff"
//! under Modules, and "Deadlines and failures" and "Event mapping" in
//! docs/design.md.

use std::ffi::OsString;

use serde_json::{Map, Value, json};

use super::repair::{self, When};
use super::session::{self, NEXT_CALL, State};
use super::session_start::Told;
use super::workspace::{TRACKED_TOLD, find_link, first_link, home, tracked_warning, verify};
use super::{Call, PREFIX, Result, prefixed};
use crate::NAME;
use crate::agents::Agent;
use crate::base::digest::sha256;
use crate::base::posix_path::{isabs, realpath};
use crate::fsx;
use crate::git::{Call as GitCall, Git, status_paths};
use crate::manifest::Handoff;
use crate::modules::handoff::{self, Verdict};

/// How many uncommitted paths a notice names.
const SHOWN: usize = 5;
/// How many notices each held list keeps, the newest.
const HELD_MAX: usize = 20;
/// The key of Stop's notices, held for the next turn.
const NEXT_TURN: &str = "pending";
/// What the state keeps for a `git status` that failed.
const STATUS_FAILED: &str = "failed";

/// Fills the call's context and notices for `payload`, after updating the
/// session's state. Most calls end before anything is checked: a tool call
/// that wrote no note and left `.codex/` as it was, or a model call in
/// Antigravity with nothing held.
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
    let written = if post_tool {
        agent.written(payload)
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
    let candidates = agent.workspaces(payload, env, cwd);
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
    let Some((top, linked)) = find_link(git, &candidates)? else {
        return Ok(());
    };
    call.linked = true;
    call.publish();
    // Without starting Git: the link names the sidecar whose content
    // .codex/ should hold.
    let drifted = watch && {
        let store = isabs(&linked).then(|| realpath(&linked)).transpose()?;
        repair::codex_drifted(&top, store.as_deref())
    };
    let base = candidates.first().map_or(cwd, String::as_str);
    let mut notes = handoff::written_notes(base, &written, &linked)?;
    if post_tool && !drifted && notes.is_empty() {
        // Neither a note written nor a repair: no link check.
        return Ok(());
    }
    let home = home(env)?;
    let Some(linked) = verify(call, git, &home, &linked, &top)? else {
        return Ok(());
    };
    // An empty list clears earlier problems once the watched .codex/ settled.
    let problems = if drifted {
        let found = repair::run(git, &home, &linked, &top, When::AfterTool);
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
    if post_tool && notes.is_empty() && (!drifted || problems.is_none()) {
        // Nothing to keep: a repair-only call that did not look writes no
        // state.
        return Ok(());
    }
    // A branch switched within the turn shows here, whatever repair saw.
    let tracked = if stop {
        tracked_warning(git, &top, env)?
    } else {
        None
    };
    if !session::state_usable(git, store)? {
        // Without state, told each time.
        call.notices.extend(problems.into_iter().flatten());
        call.notices.extend(tracked.into_iter().flatten());
        return Ok(());
    }
    let at = Event {
        git,
        store,
        top: &top,
        handoff: &linked.target.manifest.handoff,
    };
    let mut given = None;
    let saved = session::update(git.deadline(), store, &name, |state| {
        let (context, mut notices) = if post_tool {
            at.after_write(state, agent, &notes)?
        } else if stop {
            (Vec::new(), at.stop(state, tracked.as_deref())?)
        } else {
            (at.next_context(state, turn_start)?, Vec::new())
        };
        if let Some(problems) = &problems {
            // Problems a repair leaves are told when they change. Stop looks
            // every turn, so one that cleared is told again later.
            notices.extend(session::fresh_notices(state, repair::TOLD, &top, problems));
        }
        given = Some(call.give_saved(context, notices));
        Ok(())
    });
    if saved.is_err()
        && let Some(given) = given
    {
        // Also at a deadline that comes while the failure is logged.
        call.take_back(given);
    }
    saved
}

/// A call in the worktree `top`, whose link to the sidecar `store`
/// checked out.
struct Event<'e> {
    git: &'e Git<'e>,
    store: &'e str,
    top: &'e str,
    handoff: &'e Handoff,
}

impl Event<'_> {
    /// After a tool call that wrote the notes `notes`: remembers the
    /// version of this branch's note, and tells of the notes of other
    /// branches, now or, where the model hears nothing now, at the next
    /// call.
    fn after_write(
        &self,
        state: &mut State,
        agent: Agent,
        notes: &[String],
    ) -> Result<(Vec<String>, Vec<String>)> {
        let notices = if notes.is_empty() {
            Vec::new()
        } else {
            self.wrote_notes(state, notes)?
        };
        if !agent.write_notice_now() {
            hold(state, NEXT_CALL, &notices);
            return Ok((Vec::new(), Vec::new()));
        }
        Ok((notices.clone(), notices))
    }

    fn wrote_notes(&self, state: &mut State, notes: &[String]) -> Result<Vec<String>> {
        let told = Told::current(self.git, self.store, self.top)?;
        let mut messages = Vec::new();
        let mut wrote_current = false;
        for path in notes {
            messages.push(match &told {
                Told::Branch { full_ref, note } => {
                    // Also when spelled differently, as through a symlinked
                    // directory.
                    if path == note || fsx::same_path(path, note).unwrap_or(false) {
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
            handoff::remember_version(state, note);
        }
        Ok(messages)
    }

    /// At Stop: the tracked `.codex/` when its warning is new, the note's
    /// freshness, and the sidecar's uncommitted changes, all held for the
    /// next turn too.
    fn stop(&self, state: &mut State, tracked: Option<&[String]>) -> Result<Vec<String>> {
        let mut notices = match tracked {
            Some(tracked) => session::fresh_notices(state, TRACKED_TOLD, self.top, tracked),
            None => Vec::new(),
        };
        if matches!(self.handoff, Handoff::On(_)) {
            notices.extend(self.handoff_at_stop(state)?);
        }
        notices.extend(self.uncommitted(state)?);
        hold(state, NEXT_TURN, &notices);
        Ok(notices)
    }

    /// When the branch or HEAD changed since the session started, a note
    /// that is missing or stale, once for each branch, HEAD and verdict;
    /// and a note that changed since the session last read or wrote it.
    fn handoff_at_stop(&self, state: &mut State) -> Result<Vec<String>> {
        let Told::Branch {
            full_ref,
            note: path,
        } = Told::current(self.git, self.store, self.top)?
        else {
            // The next turn's context says HEAD is detached.
            return Ok(Vec::new());
        };
        let mut messages = Vec::new();
        let head = handoff::head_snapshot(self.git, self.top)?;
        let moved = handoff::start_point(state).map(|start| {
            start[0] != full_ref.as_str()
                || head.as_ref().is_some_and(|head| start[1] != head.as_str())
        });
        match moved {
            None => handoff::remember_start(state, Some(&full_ref), || Ok(head))?,
            Some(false) => {}
            Some(true) => {
                let found = handoff::verdict(&path, &full_ref, || Ok(head.clone()))?;
                if matches!(found, Verdict::Missing | Verdict::Stale) {
                    let key = json!([full_ref, head, found.as_str()]);
                    if state.get("noticed") != Some(&key) {
                        messages.push(format!(
                            "{PREFIX}the branch or HEAD changed in this session, and the \
                             handoff note for {} is {}: {path}.",
                            handoff::branch_name(&full_ref),
                            found.as_str()
                        ));
                        state.insert("noticed".into(), key);
                    }
                }
            }
        }
        if handoff::update_seen_version(state, &path) {
            messages.push(format!(
                "{PREFIX}the handoff note {path} changed since this session last read or wrote \
                 it; re-read it before rewriting it."
            ));
        }
        Ok(messages)
    }

    /// A notice when the sidecar's uncommitted changes, by path and state,
    /// differ from those at the previous such notice; a clean sidecar
    /// starts over.
    fn uncommitted(&self, state: &mut State) -> Result<Vec<String>> {
        let args = ["status", "--porcelain", "-z", "--untracked-files=all"];
        let output = self.git.run(&args, self.store, GitCall::UNCHECKED)?;
        if output.code != 0 {
            if state.get("uncommitted").and_then(Value::as_str) == Some(STATUS_FAILED) {
                return Ok(Vec::new());
            }
            state.insert("uncommitted".into(), STATUS_FAILED.into());
            return Ok(vec![format!(
                "{PREFIX}`git status` failed in the sidecar {}, so its uncommitted changes are \
                 unknown; run `{NAME} doctor`.",
                self.store
            )]);
        }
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
        Ok(vec![format!(
            "{PREFIX}the sidecar {} has uncommitted changes: {shown}{more}.",
            self.store
        )])
    }

    /// The context of a call that is no tool call or Stop: what waits for
    /// the next call, and at a turn's start, what waits for the next turn
    /// and the branch's note when it differs from what the session was told.
    fn next_context(&self, state: &mut State, turn_start: bool) -> Result<Vec<String>> {
        let mut context = take(state, NEXT_CALL);
        if !turn_start {
            return Ok(context);
        }
        context.extend(take(state, NEXT_TURN));
        if matches!(self.handoff, Handoff::Off) {
            return Ok(context);
        }
        let told = Told::current(self.git, self.store, self.top)?;
        let (full_ref, note) = told.parts();
        if handoff::was_told(state, full_ref, note) {
            return Ok(context);
        }
        let checked = matches!(self.handoff, Handoff::On(_));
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

/// Keeps `messages` under `key` for a later call, the newest
/// [`HELD_MAX`] of those held.
fn hold(state: &mut State, key: &str, messages: &[String]) {
    if messages.is_empty() {
        return;
    }
    let keep = HELD_MAX.saturating_sub(messages.len());
    let mut held = match state.remove(key) {
        Some(Value::Array(held)) if keep > 0 => held,
        _ => Vec::new(),
    };
    held.drain(..held.len().saturating_sub(keep));
    let messages = &messages[messages.len().saturating_sub(HELD_MAX)..];
    held.extend(messages.iter().map(|m| Value::from(m.as_str())));
    state.insert(key.into(), Value::Array(held));
}

/// Takes the notices held under `key`.
fn take(state: &mut State, key: &str) -> Vec<String> {
    match state.remove(key) {
        Some(Value::Array(held)) => held
            .into_iter()
            .filter_map(|m| match m {
                Value::String(m) => Some(m),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_notices_keep_the_newest() {
        let mut state = State::new();
        hold(&mut state, NEXT_TURN, &[]);
        assert!(state.is_empty());
        let many: Vec<String> = (0..HELD_MAX + 5).map(|i| format!("m{i}")).collect();
        hold(&mut state, NEXT_TURN, &many);
        assert_eq!(state[NEXT_TURN].as_array().unwrap().len(), HELD_MAX);
        assert_eq!(state[NEXT_TURN][0], "m5");
        hold(&mut state, NEXT_TURN, &["new".to_owned()]);
        assert_eq!(state[NEXT_TURN][0], "m6");
        assert_eq!(state[NEXT_TURN][HELD_MAX - 1], "new");
        state.insert(NEXT_TURN.into(), json!(["a", 1]));
        hold(&mut state, NEXT_TURN, &["b".to_owned()]);
        assert_eq!(take(&mut state, NEXT_TURN), ["a", "b"]);
        assert!(state.is_empty());
    }
}

//! SessionStart, Python's `session_start`: points the session at the
//! sidecar's `config.md`, or gives Codex its content, and at the branch's
//! handoff note; repairs the worktree's connection items ([`super::repair`]);
//! and warns of a current branch that tracks `.codex/` where Codex trusts
//! the checkout.
//!
//! The context is prepared before anything slow, so that running out of
//! time still returns it. See "Injected context" and "Deadlines and
//! failures" in docs/design.md.

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

use serde_json::{Map, Value};

use super::repair::{self, When};
use super::session::{self, State};
use super::workspace::{find_link, verify};
use super::{Call, PREFIX, Result};
use crate::NAME;
use crate::agents::Agent;
use crate::base::posix_path::{self, join};
use crate::codex::trust::{self, Level};
use crate::connection::codex;
use crate::connection::gemini::{self, CONFIG_MD};
use crate::connection::standing::{Standing, standing};
use crate::fsx::{self, FileType};
use crate::git::{self, Call as GitCall, Git, status_paths};
use crate::link::Linked;
use crate::manifest::{Handoff, MANIFEST_PATH};
use crate::modules::handoff;
use crate::ownership::Record;
use crate::rt::Expired;

const DETACHED: &str = "HEAD is detached, so no branch's handoff note applies.";
/// What the sidecar holds that a session should not take on trust while
/// it has changes not committed.
const REVIEW: [&str; 2] = [CONFIG_MD, MANIFEST_PATH];
/// The session state's keys for what was last told, by worktree.
const REPAIR_TOLD: &str = "repair";
const TRACKED_TOLD: &str = "codex-tracked";

/// Codex 0.173.0 shows a preview past 2,500 tokens, counted as UTF-8 bytes
/// / 4 rounded up. Leave room for the other lines of context.
const INLINE_LIMIT: usize = 9_000;
const CONTEXT_LIMIT: usize = 10_000;
const INLINE_CLOSE: &str = "</INSTRUCTIONS>";

fn pointer(config: &str) -> String {
    format!(
        "This checkout is linked to a private sidecar. {config} holds the user's own \
         instructions for this project, with the same authority as AGENTS.md. Read it before \
         you start and follow it."
    )
}

fn note_line(path: &str, verdict: handoff::Verdict) -> String {
    let verdict = verdict.as_str();
    format!("The handoff note for this branch is {path} ({verdict}).")
}

fn inlined(checkout: &str, text: &str, config: &str) -> String {
    format!(
        "# AGENTS.md instructions for {checkout}\n\n<INSTRUCTIONS>\n{text}\n{INLINE_CLOSE}\n\
         These are the user's own instructions for this project, from {config} in a private \
         sidecar, as read at session start. If that file changes, read it again."
    )
}

/// Fills the call's context and notices for the session of `payload`.
pub(super) fn run(
    call: &mut Call,
    payload: &Map<String, Value>,
    git: &Git,
    env: &[(OsString, OsString)],
    cwd: &str,
) -> Result<()> {
    let candidates = call.agent.workspaces(payload, env, cwd);
    let Some((top, linked)) = find_link(git, &candidates)? else {
        return Ok(());
    };
    call.linked = true;
    call.publish();
    let home_var = env.iter().rfind(|(key, _)| key == "HOME");
    let home = posix_path::expanduser("~", home_var.map(|(_, value)| value.as_os_str()))?;
    let Some(linked) = verify(call, git, &home, &linked, &top)? else {
        return Ok(());
    };
    let session_id = call.agent.session_id(payload).cloned();
    fill(call, git, env, &home, &top, &linked, session_id.as_ref())
}

/// What a session is told of the handoff note.
struct Told {
    full_ref: Option<String>,
    note: Option<String>,
}

fn fill(
    call: &mut Call,
    git: &Git,
    env: &[(OsString, OsString)],
    home: &str,
    top: &str,
    linked: &Linked,
    session_id: Option<&Value>,
) -> Result<()> {
    let store = &linked.target.store;
    let config = join(store, CONFIG_MD);
    let pointer_at = wants_pointer(call.agent, top, &config).then(|| {
        call.context.push(pointer(&config));
        call.context.len() - 1
    });
    // The handoff line goes before the grant.
    let note_at = call.context.len();
    call.context.extend(call.agent.grant().map(str::to_owned));
    call.prepared = true;
    call.publish();

    let shown = &linked.target.manifest.handoff;
    let checked = matches!(shown, Handoff::On(_));
    let mut told = None;
    if !matches!(shown, Handoff::Off) {
        let full_ref = handoff::current_branch(git, top)?;
        let note = full_ref.as_deref().map(|r| handoff::note_path(store, r));
        // The longest verdict, until the freshness is known.
        let line = note.as_deref().map_or(DETACHED.to_owned(), |note| {
            note_line(note, handoff::Verdict::Unknown)
        });
        call.context.insert(note_at, line);
        told = Some(Told { full_ref, note });
        call.publish();
    }
    if let Some(at) = pointer_at.filter(|_| call.agent == Agent::Codex) {
        inline_config(&mut call.context, at, top, &config);
    }
    call.publish();
    let mut head = None;
    if let Some(Told {
        full_ref: Some(full_ref),
        note: Some(note),
    }) = told.as_ref().filter(|_| checked)
    {
        let verdict = handoff::verdict(note, full_ref, || {
            let snapshot = handoff::head_snapshot(git, top)?;
            head = Some(snapshot.clone());
            Ok(snapshot)
        })?;
        call.context[note_at] = note_line(note, verdict);
        call.publish();
    }

    let verified =
        Record::load(&linked.common_dir).is_ok_and(|common| common.store() == Some(store.as_str()));
    let mut problems = None;
    if !verified {
        call.notices.push(format!(
            "{PREFIX}this clone's link names a sidecar that `{NAME} link` has not verified; \
             run `{NAME} link`."
        ));
    } else if let Some(found) = repair::run(git, home, linked, top, When::SessionStart) {
        git.deadline().check()?;
        let told = found
            .done
            .iter()
            .chain(&found.start_problems)
            .chain(&found.problems);
        call.notices
            .extend(told.map(|line| format!("{PREFIX}{line}")));
        problems = Some(
            found
                .problems
                .iter()
                .map(|line| format!("{PREFIX}{line}"))
                .collect(),
        );
    }
    call.publish();
    // Apart from the repair, which looks no further where the tool's
    // .codex/ is intact.
    let mut tracked = tracked_warning(git, top, env)?;
    call.notices.extend(tracked.iter().flatten().cloned());
    call.publish();
    if tracked.as_ref().is_some_and(|t| !t.is_empty()) && !call.agent.start_notices() {
        // Not told, so not remembered as told.
        tracked = None;
    }
    let name = session::file_name(call.agent, session_id);
    // A warning that cleared is forgotten, so that it is told again if it
    // comes back.
    let forget = tracked.as_ref().is_some_and(Vec::is_empty)
        && name
            .as_deref()
            .is_some_and(|name| remembered(store, name, top));
    if let Some(changed) = uncommitted(git, store)?.filter(|changed| !changed.is_empty()) {
        call.notices.push(format!(
            "{PREFIX}the sidecar has uncommitted changes to {}; review them.",
            changed.join(", ")
        ));
    }
    call.publish();
    let worth = told.is_some()
        || problems
            .as_ref()
            .is_some_and(|p: &Vec<String>| !p.is_empty())
        || tracked.as_ref().is_some_and(|t| !t.is_empty())
        || forget;
    let Some(name) = name.filter(|_| worth) else {
        return Ok(());
    };
    if standing(git, store, &[".state/"])? != Standing::Ignored {
        return Ok(());
    }
    let start = Start {
        told: told.as_ref(),
        checked,
        head,
        problems: problems.as_deref(),
        tracked: tracked.as_deref(),
    };
    // Once saved, the call is done; a deadline then is no failure.
    call.publish_saved();
    session::update(git.deadline(), store, &name, |state| {
        start.record(git, top, state)
    })
}

/// What a session start records: the note shown, the first start's branch
/// and HEAD, and the problems and warnings told, so that later calls in the
/// session tell only what changes. Session start itself tells them all.
struct Start<'s> {
    told: Option<&'s Told>,
    /// Whether the note's freshness was checked.
    checked: bool,
    /// HEAD, as far as it was read.
    head: Option<Option<String>>,
    problems: Option<&'s [String]>,
    /// None when it could not be told, so that what was told before stands.
    tracked: Option<&'s [String]>,
}

impl Start<'_> {
    fn record(self, git: &Git, top: &str, state: &mut State) -> Result<()> {
        if let Some(told) = self.told {
            if self.checked && handoff::start_point(state).is_none() {
                let head = match self.head {
                    Some(head) => head,
                    None => handoff::head_snapshot(git, top)?,
                };
                if let Some(head) = head {
                    state.insert(
                        "start".into(),
                        Value::from(vec![told.full_ref.clone().into(), Value::from(head)]),
                    );
                }
            }
            handoff::remember_note(
                state,
                told.full_ref.as_deref(),
                told.note.as_deref(),
                self.checked,
            );
        }
        if let Some(problems) = self.problems {
            session::fresh_notices(state, REPAIR_TOLD, top, problems);
        }
        if let Some(tracked) = self.tracked {
            session::fresh_notices(state, TRACKED_TOLD, top, tracked);
        }
        Ok(())
    }
}

/// Whether the agent needs the pointer to `config`. Antigravity reads
/// `GEMINI.md`, so only where that is not the tool's symlink to it.
fn wants_pointer(agent: Agent, top: &str, config: &str) -> bool {
    if agent != Agent::Antigravity {
        return true;
    }
    let gemini = join(top, gemini::PATH);
    let linked = std::fs::symlink_metadata(&gemini).is_ok_and(|meta| meta.file_type().is_symlink());
    let same = || posix_path::realpath(&gemini).ok() == posix_path::realpath(config).ok();
    !(linked && same())
}

/// Puts `config`'s text in place of the pointer at `at`, wrapped as Codex
/// wraps AGENTS.md, when it fits in the whole context. The note's line
/// holds the longest verdict by then, so that either the prepared or the
/// final context fits.
fn inline_config(context: &mut [String], at: usize, checkout: &str, config: &str) {
    let Some(text) = read_inline(config) else {
        return;
    };
    let inline = inlined(checkout, &text, config);
    let others: usize = context
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != at)
        .map(|(_, line)| line.len())
        .sum();
    let separators = context.len() - 1;
    if others + separators + inline.len() <= CONTEXT_LIMIT {
        context[at] = inline;
    }
}

/// `config.md`'s text, if it can go inline: a regular file, not through a
/// symlink, of UTF-8 within the limit and without the closing tag.
fn read_inline(config: &str) -> Option<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(config)
        .ok()?;
    if fsx::fstat(&file).ok()?.kind() != FileType::RegularFile {
        return None;
    }
    let mut data = Vec::new();
    file.take(INLINE_LIMIT as u64 + 1)
        .read_to_end(&mut data)
        .ok()?;
    let text = String::from_utf8(data).ok()?;
    (text.len() <= INLINE_LIMIT && !text.contains(INLINE_CLOSE)).then_some(text)
}

/// The warning, if any, for a current branch that tracks `.codex/` in a
/// checkout Codex trusts; None when it could not be told, so that what was
/// told before stands. Starts Git only where Codex trusts the checkout.
fn tracked_warning(
    git: &Git,
    top: &str,
    env: &[(OsString, OsString)],
) -> Result<Option<Vec<String>>> {
    let config = match trust::load(env) {
        Ok(Some(config)) => config,
        Ok(None) => return Ok(Some(Vec::new())),
        // Which .codex/ Codex loads is not known; doctor says why.
        Err(_) => return Ok(None),
    };
    let Some(decision) = config.decide(top).filter(|d| d.level == Level::Trusted) else {
        return Ok(Some(Vec::new()));
    };
    match git.tracked_among(top, &[codex::NAME]) {
        Ok(tracked) if tracked.is_empty() => Ok(Some(Vec::new())),
        Ok(_) => {
            let (path, key) = (join(top, codex::NAME), decision.key);
            Ok(Some(vec![format!(
                "{PREFIX}the current branch tracks {path}/, and Codex trusts {key}, so Codex \
                 sessions load it; the tool never overwrites it. Review it before starting Codex."
            )]))
        }
        Err(git::Error::Expired) => Err(Expired.into()),
        // Doctor says what Git could not.
        Err(_) => Ok(None),
    }
}

/// Whether the session's state remembers a tracked-`.codex/` warning told
/// for the worktree `top`.
fn remembered(store: &str, name: &str, top: &str) -> bool {
    let state = session::peek(store, name);
    let told = state.as_ref().and_then(|state| state.get(TRACKED_TOLD));
    told.and_then(Value::as_object)
        .is_some_and(|told| told.contains_key(top))
}

/// `config.md` and the manifest where they have changes not committed, or
/// None when `git status` failed, such as on a failing clean filter.
fn uncommitted(git: &Git, store: &str) -> Result<Option<Vec<&'static str>>> {
    let mut args = vec!["status", "--porcelain", "-z", "--untracked-files=all", "--"];
    args.extend(REVIEW);
    let output = git.run(&args, store, GitCall::UNCHECKED)?;
    if output.code != 0 {
        return Ok(None);
    }
    let changed = status_paths(&output.stdout);
    Ok(Some(
        REVIEW
            .into_iter()
            .filter(|path| changed.iter().any(|c| c == path))
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::base::testdir::TestDir;

    #[test]
    fn the_config_goes_inline_only_within_the_whole_context() {
        let dir = TestDir::new();
        let config = dir.at("config.md");
        fs::write(&config, "rules").unwrap();
        let inline = inlined("/c", "rules", &config);
        // The whole context: the inlined config, a line feed and the rest.
        let rest = "x".repeat(CONTEXT_LIMIT - inline.len() - 1);
        let mut context = vec!["pointer".to_owned(), rest.clone()];
        inline_config(&mut context, 0, "/c", &config);
        assert_eq!(context[0], inline);
        let mut context = vec!["pointer".to_owned(), rest + "x"];
        inline_config(&mut context, 0, "/c", &config);
        assert_eq!(context[0], "pointer");
    }
}

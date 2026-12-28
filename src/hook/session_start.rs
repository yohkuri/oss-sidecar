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
use std::io::{self, Read};
use std::ops::Range;
use std::os::unix::fs::OpenOptionsExt;

use serde_json::{Map, Value};

use super::repair::{self, When};
use super::session::{self, State};
use super::workspace::{TRACKED_TOLD, find_link, home, tracked_warning, verify};
use super::{Call, PREFIX, Result, prefixed};
use crate::NAME;
use crate::agents::Agent;
use crate::base::posix_path::{self, join};
use crate::connection::codex;
use crate::connection::gemini::{self, CONFIG_MD};
use crate::connection::standing::STATE;
use crate::fsx::{self, FileType};
use crate::git::{self, Git, status_paths};
use crate::link::Linked;
use crate::manifest::{Handoff, MANIFEST_PATH};
use crate::modules::handoff;
use crate::ownership::Record;

const DETACHED: &str = "HEAD is detached, so no branch's handoff note applies.";
/// What the sidecar holds that a session should not take on trust while
/// it has changes not committed.
const REVIEW: [&str; 2] = [CONFIG_MD, MANIFEST_PATH];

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
    let Some(found) = find_link(git, &candidates)? else {
        return Ok(());
    };
    call.linked = true;
    call.publish();
    let home = home(env)?;
    let Some(linked) = verify(call, git, &home, &found)? else {
        return Ok(());
    };
    call.store = Some(linked.target.store.clone());
    let session_id = call.agent.session_id(payload);
    let start = Start {
        git,
        home: &home,
        top: &found.top,
        linked: &linked,
    };
    start.fill(call, env, session_id)
}

/// What a session is told of the handoff note.
pub(super) enum Told {
    Detached,
    Branch { full_ref: String, note: String },
}

impl Told {
    /// What the worktree `top` has the session told, of the notes in the
    /// sidecar `store`.
    pub(super) fn current(git: &Git, store: &str, top: &str) -> Result<Told> {
        Ok(match handoff::current_branch(git, top)? {
            Some(full_ref) => Told::Branch {
                note: handoff::note_path(store, &full_ref),
                full_ref,
            },
            None => Told::Detached,
        })
    }

    /// The branch's full ref and the note's path; neither for a detached
    /// HEAD.
    pub(super) fn parts(&self) -> (Option<&str>, Option<&str>) {
        match self {
            Told::Detached => (None, None),
            Told::Branch { full_ref, note } => (Some(full_ref), Some(note)),
        }
    }

    pub(super) fn line(&self, verdict: handoff::Verdict) -> String {
        match self {
            Told::Detached => DETACHED.to_owned(),
            Told::Branch { note, .. } => note_line(note, verdict),
        }
    }
}

/// A session start in the worktree `top`, whose link checked out.
struct Start<'s> {
    git: &'s Git<'s>,
    home: &'s str,
    top: &'s str,
    linked: &'s Linked,
}

impl Start<'_> {
    fn store(&self) -> &str {
        &self.linked.target.store
    }

    fn fill(
        &self,
        call: &mut Call,
        env: &[(OsString, OsString)],
        session_id: Option<&Value>,
    ) -> Result<()> {
        let checked = matches!(self.linked.target.manifest.handoff, Handoff::On(_));
        let (told, head) = self.prepare(call, checked)?;
        let problems = self.repair(call)?;
        call.publish();
        // Apart from the repair, which looks no further where the tool's
        // .codex/ is intact.
        let mut tracked = tracked_warning(self.git, self.top, env)?;
        call.notices.extend(tracked.iter().flatten().cloned());
        call.publish();
        if tracked.as_ref().is_some_and(|t| !t.is_empty()) && !call.agent.start_notices() {
            // Not told, so not remembered as told.
            tracked = None;
        }
        // Antigravity shows no notice at session start.
        if call.agent.start_notices() {
            let changed = match uncommitted(self.git, self.store()) {
                // Such as on a failing clean filter, which doctor tells.
                Err(git::Error::Failed(_)) => Vec::new(),
                changed => changed?,
            };
            if !changed.is_empty() {
                call.notices.push(format!(
                    "{PREFIX}the sidecar has uncommitted changes to {}; review them.",
                    changed.join(", ")
                ));
            }
            call.publish();
        }
        let Some(name) = session::file_name(call.agent, session_id) else {
            return Ok(());
        };
        // A warning that cleared is forgotten, so that it is told again if
        // it comes back.
        let forget = tracked.as_ref().is_some_and(Vec::is_empty)
            && session::remembered(self.store(), &name, TRACKED_TOLD, self.top);
        let problems = problems.map(|range| call.notices[range].to_vec());
        let worth = told.is_some()
            || problems.as_ref().is_some_and(|p| !p.is_empty())
            || tracked.as_ref().is_some_and(|t| !t.is_empty())
            || forget;
        if !self.keeps_state(call, worth)? {
            return Ok(());
        }
        // Once saved, the call is done; a deadline then is no failure.
        call.publish_saved();
        session::update(self.git.deadline(), self.store(), &name, |state| {
            if let Some(told) = &told {
                self.remember(state, told, checked, head)?;
            }
            if let Some(problems) = &problems {
                session::fresh_notices(state, repair::TOLD, self.top, problems);
            }
            if let Some(tracked) = &tracked {
                session::fresh_notices(state, TRACKED_TOLD, self.top, tracked);
            }
            Ok(())
        })
    }

    /// Whether the session's state can be kept, and is `worth` it. Tells where
    /// it cannot, since nothing that rests on it is told later.
    fn keeps_state(&self, call: &mut Call, worth: bool) -> Result<bool> {
        if !worth && !call.agent.start_notices() {
            return Ok(false);
        }
        let usable = match session::state_usable(self.git, self.store()) {
            // Such as where the sidecar is no repository, which doctor tells.
            Err(git::Error::Failed(_)) if !worth => return Ok(false),
            usable => usable?,
        };
        if !usable {
            call.notices.push(format!(
                "{PREFIX}the sidecar's {} is not an ignored, untracked directory, so the hooks \
                 keep no state: they tell nothing of the handoff note, uncommitted changes or \
                 translations later in the session; run `{NAME} doctor`.",
                STATE.item
            ));
            call.publish();
        }
        Ok(usable && worth)
    }

    /// Prepares the pointer, or Codex's inlined config, the grant and the
    /// note's line, publishing each step: what the session is told of the
    /// note, and HEAD as far as it was read.
    fn prepare(
        &self,
        call: &mut Call,
        checked: bool,
    ) -> Result<(Option<Told>, Option<Option<String>>)> {
        let config = gemini::target(self.store());
        if wants_pointer(call.agent, self.top, &config) {
            call.context.push(pointer(&config));
        }
        // The note's line goes before the grant.
        let note_at = call.context.len();
        call.context.extend(call.agent.grant().map(str::to_owned));
        call.publish();

        let mut told = None;
        if !matches!(self.linked.target.manifest.handoff, Handoff::Off) {
            told = Some(Told::current(self.git, self.store(), self.top)?);
        }
        if let Some(told) = &told {
            // The longest verdict, until the freshness is known.
            call.context
                .insert(note_at, told.line(handoff::Verdict::Unknown));
            call.publish();
        }
        if call.agent == Agent::Codex {
            inline_config(&mut call.context, self.top, &config);
            call.publish();
        }
        let mut head = None;
        if let Some(Told::Branch { full_ref, note }) = told.as_ref().filter(|_| checked) {
            let verdict = handoff::verdict(note, full_ref, || {
                let snapshot = handoff::head_snapshot(self.git, self.top)?;
                head = Some(snapshot.clone());
                Ok(snapshot)
            })?;
            call.context[note_at] = note_line(note, verdict);
            call.publish();
        }
        Ok((told, head))
    }

    /// Repairs the worktree toward a sidecar that `link` verified, and
    /// tells what was done and is left: where in the notices the problems
    /// that later calls tell only when they change are; None when it did not
    /// look.
    fn repair(&self, call: &mut Call) -> Result<Option<Range<usize>>> {
        let verified = Record::load(&self.linked.common_dir)
            .is_ok_and(|common| common.store() == Some(self.store()));
        if !verified {
            call.notices.push(format!(
                "{PREFIX}this clone's link names a sidecar that `{NAME} link` has not \
                 verified; run `{NAME} link`."
            ));
            return Ok(None);
        }
        let found = repair::run(
            self.git,
            self.home,
            self.linked,
            self.top,
            When::SessionStart,
        );
        let Some(found) = found else {
            return Ok(None);
        };
        self.git.deadline().check()?;
        call.notices
            .extend(prefixed(found.done.iter().chain(&found.start_problems)));
        if found.replaced && call.agent == Agent::Codex {
            let config = join(self.top, codex::CONFIG_PATH);
            call.notices.push(format!(
                "{PREFIX}Codex may have loaded {config} as it was before; quit it \
                 and start a new session."
            ));
        }
        let from = call.notices.len();
        call.notices.extend(prefixed(&found.problems));
        Ok(Some(from..call.notices.len()))
    }

    /// Records the note told, and, for a note whose freshness was
    /// `checked`, the first start's branch and HEAD, reading HEAD unless
    /// `head` holds it.
    fn remember(
        &self,
        state: &mut State,
        told: &Told,
        checked: bool,
        head: Option<Option<String>>,
    ) -> Result<()> {
        let (full_ref, note) = told.parts();
        if checked {
            handoff::remember_start(state, full_ref, || match head {
                Some(head) => Ok(head),
                None => handoff::head_snapshot(self.git, self.top),
            })?;
        }
        handoff::remember_note(state, full_ref, note, checked);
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

/// Puts `config`'s text in place of the pointer, the first line, wrapped
/// as Codex wraps AGENTS.md, when it fits in the whole context. The note's
/// line holds the longest verdict by then, so that either the prepared or
/// the final context fits.
fn inline_config(context: &mut [String], checkout: &str, config: &str) {
    let Some((pointer, rest)) = context.split_first_mut() else {
        return;
    };
    let Ok(text) = read_inline(config) else {
        return;
    };
    let inline = inlined(checkout, &text, config);
    let others: usize = rest.iter().map(String::len).sum();
    if others + rest.len() + inline.len() <= CONTEXT_LIMIT {
        *pointer = inline;
    }
}

/// `config.md`'s text, or why it cannot go inline: it has to be a regular
/// file, not through a symlink, of UTF-8 within the limit and without the
/// closing tag.
pub(crate) fn read_inline(config: &str) -> io::Result<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(config)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) => io::Error::other("it is a symlink"),
            _ => e,
        })?;
    if fsx::fstat(&file)?.kind() != FileType::RegularFile {
        return Err(io::Error::other("it is no regular file"));
    }
    let mut data = Vec::new();
    file.take(INLINE_LIMIT as u64 + 1).read_to_end(&mut data)?;
    if data.len() > INLINE_LIMIT {
        let why = format!("it holds more than {INLINE_LIMIT} bytes");
        return Err(io::Error::other(why));
    }
    let text = String::from_utf8(data).map_err(|_| io::Error::other("it is not UTF-8"))?;
    if text.contains(INLINE_CLOSE) {
        return Err(io::Error::other(format!("it contains {INLINE_CLOSE}")));
    }
    Ok(text)
}

/// `config.md` and the manifest where they have changes not committed.
pub(crate) fn uncommitted(
    git: &Git,
    store: &str,
) -> std::result::Result<Vec<&'static str>, git::Error> {
    let mut args = vec!["status", "--porcelain", "-z", "--untracked-files=all", "--"];
    args.extend(REVIEW);
    let output = git.run(&args, store, git::Call::CHECKED)?;
    let changed = status_paths(&output.stdout);
    let held = |path: &&str| changed.iter().any(|c| c == path);
    Ok(REVIEW.into_iter().filter(held).collect())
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
        inline_config(&mut context, "/c", &config);
        assert_eq!(context[0], inline);
        let mut context = vec!["pointer".to_owned(), rest + "x"];
        inline_config(&mut context, "/c", &config);
        assert_eq!(context[0], "pointer");
    }
}

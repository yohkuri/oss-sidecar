//! The translations module in hooks, Python's `translation_hooks`: the
//! record kept after a write to a document, and Stop's one continuation for
//! a translation the session left out. Nothing is asked of the model right
//! after the write, since a request then outweighed a user's request to
//! change no other file, and no translation is looked at; only a write into
//! another branch's set is told then.
//!
//! Only the documents the session wrote are checked: those file tools
//! wrote, and those Stop finds changed since the turn began, as a shell
//! command leaves them; a full scan belongs to `tr status` and `doctor`.
//! The session's state keeps the documents it wrote, with the digest each
//! write left, and the changed Markdown files as the turn began. See
//! "translations" under Modules, and "Event mapping", in docs/design.md.

use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::session::{self, State};
use super::{PREFIX, Result};
use crate::NAME;
use crate::agents::Agent;
use crate::base::digest::sha256;
use crate::base::posix_path::{below, join, realpath};
use crate::fsx;
use crate::git::Git;
use crate::manifest::Translations;
use crate::modules::handoff;
use crate::modules::translations::{
    self as tr, Error, State as Read, Status, is_source, translation_name,
};

/// Real path -> {"sha": the SHA-256 the session's last write left,
/// "worktree": the real root it was written in, "stop": [`BLOCKED`] or
/// [`TOLD`] once Stop has}.
const WRITTEN: &str = "written";
/// Worktree root -> why Stop could not check its translations, as
/// [`session::fresh_notices`] keeps it.
const UNCHECKED: &str = "unchecked";
/// Stop asked the model to go on for the document.
const BLOCKED: &str = "blocked";
/// Stop told the document's missing translation without going on.
const TOLD: &str = "told";
/// {"turn": the id of the turn it was taken in, or null from an agent that
/// gives none, "worktree": the real root, "head": HEAD's object id or null
/// before the first commit, "docs": {path from the root: the SHA-256 of a
/// changed or untracked Markdown file, or null when it is gone or could not
/// be read}, "stopped": whether a Stop has used it}. Each Stop moves it on
/// to what that Stop saw.
const TURN_BASE: &str = "turn_base";
/// Changed Markdown files past which no base is kept.
const MAX_BASE: usize = 200;
/// The time each look may take, and what it leaves of the call's.
const TURN_START_LIMIT: Duration = Duration::from_secs(1);
const TURN_START_RESERVE: Duration = Duration::from_millis(500);
const STOP_LIMIT: Duration = Duration::from_millis(1500);
const HEAD_LIMIT: Duration = Duration::from_secs(1);
/// Stop's time left for the check that follows its look.
pub(super) const STOP_RESERVE: Duration = Duration::from_secs(2);

/// A written Markdown file in the worktree, by its path from the root and
/// its real path.
pub type Doc = (String, String);

/// A written file in a translation set, by its real path and the set's
/// name.
pub type SetFile = (String, String);

/// Of the real paths `paths` that a tool call wrote, each given once, the
/// Markdown files in the worktree at the real `root`, and the files in the
/// translation sets of the sidecar `store`, each with its set's name.
pub fn written_paths(
    paths: &[String],
    root: &str,
    store: &str,
) -> std::io::Result<(Vec<Doc>, Vec<SetFile>)> {
    let sets = realpath(&join(store, "translations"))?;
    let mut docs: Vec<Doc> = Vec::new();
    let mut set_files = Vec::new();
    for real in paths {
        if let Some(rel) = below(real, &sets) {
            if let Some((set, _)) = rel.split_once('/') {
                set_files.push((real.clone(), set.to_owned()));
            }
        } else if real.ends_with(".md")
            && let Some(rel) = below(real, root)
        {
            docs.push((rel.to_owned(), real.clone()));
        }
    }
    Ok((docs, set_files))
}

/// The entries of [`WRITTEN`].
fn written(state: &State) -> Map<String, Value> {
    let held = state.get(WRITTEN).and_then(Value::as_object);
    held.cloned().unwrap_or_default()
}

fn keep(state: &mut State, written: Map<String, Value>) {
    if written.is_empty() {
        state.remove(WRITTEN);
    } else {
        state.insert(WRITTEN.into(), written.into());
    }
}

/// Records a write of `real` that left `digest`.
fn note_write(written: &mut Map<String, Value>, real: &str, digest: &str, root: &str) {
    let entry = json!({"sha": digest, "worktree": root});
    written.insert(real.to_owned(), entry);
}

/// What a notice says when the translations of the documents the session
/// wrote could not be checked, for `why`.
fn unchecked(why: &str) -> String {
    format!(
        "{PREFIX}the translations of the documents this session wrote could not be checked \
         ({why}); run `{NAME} tr status`."
    )
}

/// The changed and untracked Markdown files of a worktree, unmerged ones
/// aside, at one moment.
#[derive(Debug, PartialEq)]
pub struct Scan {
    /// HEAD's object id, None before the first commit.
    head: Option<String>,
    /// Path from the root -> the file's SHA-256, or null when it is gone or
    /// could not be read.
    docs: Map<String, Value>,
}

/// The time a look may take: `limit`, or less, so as to leave `reserve`
/// of the call's; None when that leaves nothing.
pub(super) fn time_for(git: &Git, limit: Duration, reserve: Duration) -> Option<Duration> {
    share(git.deadline().remaining(), limit, reserve)
}

/// [`time_for`], with `left` of the call's time, None when it has no end.
fn share(left: Option<Duration>, limit: Duration, reserve: Duration) -> Option<Duration> {
    let time = left.map_or(limit, |left| left.saturating_sub(reserve).min(limit));
    (!time.is_zero()).then_some(time)
}

/// The [`Scan`] of the worktree at `top`, None on a detached HEAD, past
/// [`MAX_BASE`] files, or when Git fails or the whole takes longer than
/// `timeout`.
fn scan(git: &Git, top: &str, timeout: Duration) -> Option<Scan> {
    let until = Instant::now() + timeout;
    let changes = git.changes(top, &["*.md"], timeout).ok()?;
    if changes.detached {
        return None;
    }
    let paths = changes.paths.into_iter().filter(|path| is_source(path));
    let mut docs: Map<String, Value> = paths.map(|path| (path, Value::Null)).collect();
    if docs.len() > MAX_BASE {
        return None;
    }
    for (path, digest) in &mut docs {
        if let Some(found) = digest_of(top, path) {
            *digest = found.into();
        }
        if Instant::now() > until {
            return None;
        }
    }
    Some(Scan {
        head: changes.head,
        docs,
    })
}

/// The look at a turn's start, before the state's lock and bounded, so
/// that a slow `git status` costs the turn none of its other context.
pub fn scan_at_turn_start(git: &Git, top: &str) -> Option<Scan> {
    let timeout = time_for(git, TURN_START_LIMIT, TURN_START_RESERVE)?;
    scan(git, top, timeout)
}

/// The SHA-256 of the document, None when it is no regular file or
/// cannot be read.
fn digest_of(top: &str, path: &str) -> Option<String> {
    tr::digest(top, path)?.ok()
}

fn set_base(state: &mut State, now: &Value, root: &str, stopped: bool, found: Scan) {
    let base = json!({
        "turn": now,
        "worktree": root,
        "stopped": stopped,
        "head": found.head,
        "docs": found.docs,
    });
    state.insert(TURN_BASE.into(), base);
}

/// Notes a turn's start, from the `payload` of `agent`: keeps `found`, the
/// changed Markdown files as the turn begins in the worktree at the real
/// `root`, for Stop to tell what the turn changed. A turn start within a
/// turn already noted, as a message sent while the turn runs might give,
/// keeps the earlier base; without turn ids each start is a new turn's.
pub fn note_turn_start(
    state: &mut State,
    agent: Agent,
    payload: &Map<String, Value>,
    found: Option<Scan>,
    root: &str,
) {
    let id = agent.turn_id(payload);
    if let Some(Some(id)) = id
        && state.get(TURN_BASE).is_some_and(|held| held["turn"] == id)
    {
        return;
    }
    match found {
        Some(found) if id != Some(None) => {
            set_base(state, &id.flatten().into(), root, false, found);
        }
        // Stop must not compare with an older turn.
        _ => {
            state.remove(TURN_BASE);
        }
    }
}

/// What a turn changed: of the documents `now` found readable, those whose
/// digest differs from what `before` holds, and of those `before` lacks,
/// which were then as HEAD held them, those whose digest differs from
/// HEAD's. `at_head` gives HEAD's digests of such paths in order, None for
/// one HEAD lacks; None for all when that cannot be told.
fn turn_changes<'n>(
    before: &Map<String, Value>,
    now: &'n Map<String, Value>,
    at_head: impl FnOnce(&[&str]) -> Option<Vec<Option<String>>>,
) -> Vec<&'n str> {
    let mut changed = Vec::new();
    // Clean as the turn began, or as its last Stop saw.
    let mut unseen = Vec::new();
    for (path, digest) in now {
        if digest.is_null() {
            // Gone or unread: nothing to translate from.
            continue;
        }
        match before.get(path) {
            None => unseen.push(path.as_str()),
            Some(earlier) if earlier != digest => changed.push(path.as_str()),
            Some(_) => {}
        }
    }
    if !unseen.is_empty()
        && let Some(held) = at_head(&unseen)
    {
        for (path, held) in unseen.into_iter().zip(held) {
            if now[path].as_str() != held.as_deref() {
                changed.push(path);
            }
        }
    }
    changed
}

/// Adds to `written` the Markdown files the turn `now` changed since it
/// began, or since its last Stop, that file tools did not leave as they
/// are, and moves the turn's base on to what this Stop sees. `same_turn`
/// says whether an earlier Stop came in this turn; a turn id that matched
/// tells it already.
fn shell_writes(
    git: &Git,
    state: &mut State,
    top: &str,
    root: &str,
    written: &mut Map<String, Value>,
    now: &Value,
    same_turn: Option<bool>,
) {
    let Some(held) = state.get(TURN_BASE) else {
        return;
    };
    if held["worktree"] != root || held["turn"] != *now {
        return;
    }
    if held["stopped"] == true && same_turn != Some(true) {
        // A turn's first Stop with a base an earlier Stop used: the base is
        // from an earlier turn, whose successor's start was not noted.
        state.remove(TURN_BASE);
        return;
    }
    let head = held["head"].as_str().map(str::to_owned);
    let before = held["docs"].as_object().cloned().unwrap_or_default();
    let timeout = time_for(git, STOP_LIMIT, STOP_RESERVE);
    let Some(found) = timeout.and_then(|timeout| scan(git, top, timeout)) else {
        state.remove(TURN_BASE);
        return;
    };
    let at_head = |paths: &[&str]| match &head {
        None => Some(vec![None; paths.len()]),
        Some(head) => {
            let timeout = time_for(git, HEAD_LIMIT, STOP_RESERVE)?;
            git.digests_at(top, head, paths, timeout).ok()
        }
    };
    for path in turn_changes(&before, &found.docs, at_head) {
        let digest = found.docs[path].as_str().expect("a changed file was read");
        let real = join(root, path);
        let entry = written.get(&real).and_then(|entry| entry.get("sha"));
        if entry.and_then(Value::as_str) != Some(digest) {
            note_write(written, &real, digest, root);
        }
    }
    set_base(state, now, root, true, found);
}

/// Keeps for Stop the digest that a write of each of the Markdown files
/// `docs` left in the worktree at `top`, whose real root is `root`. Whether
/// one is a public document is for Stop to find.
pub fn note_writes(state: &mut State, top: &str, root: &str, docs: &[Doc]) {
    if docs.is_empty() {
        return;
    }
    let mut written = written(state);
    for (rel, real) in docs {
        match digest_of(top, rel) {
            Some(digest) => note_write(&mut written, real, &digest, root),
            // Deleted or unread.
            None => {
                written.shift_remove(real);
            }
        }
    }
    keep(state, written);
}

/// What to tell of a write of the files `set_files` in translation sets of
/// the sidecar `store`: those that are not in the set of the branch of the
/// worktree at `top`.
pub fn other_sets(git: &Git, top: &str, store: &str, set_files: &[SetFile]) -> Result<Vec<String>> {
    let own = handoff::current_branch(git, top)?
        .map(|full_ref| (handoff::note_name(&full_ref), full_ref));
    let mut notices = Vec::new();
    for (path, name) in set_files {
        notices.push(match &own {
            Some((own, _)) if own == name => continue,
            Some((own, full_ref)) => format!(
                "{PREFIX}{path} is in the translation set of another branch, {name}; translations \
                 for {} go into {}.",
                handoff::branch_name(full_ref),
                tr::set_dir(store, own)
            ),
            None => format!(
                "{PREFIX}{path} is in the translation set {name}, but HEAD is detached here, so \
                 no branch's set takes translations."
            ),
        });
    }
    Ok(notices)
}

/// What Stop tells of translations.
#[derive(Debug, Default)]
pub struct Stopped {
    /// Why the turn should go on, for the model.
    pub reason: Option<String>,
    /// The notices for the user that are also held for the next turn.
    pub held: Vec<String>,
    /// Those that are not.
    pub user: Vec<String>,
}

/// At Stop in the worktree at `top`: the [`Stopped`] of the documents the
/// session wrote. The turn goes on only for documents the session wrote,
/// through file tools or as this Stop finds them changed since the turn
/// began, still as its last write left them and with no matching
/// translation, each once per write, only when every translation could be
/// read, and only in a turn no Stop hook has continued yet. A document
/// still missing its translation after the turn went on for it is told to
/// the user only: the model has its path and command from the
/// continuation, and a notice held for the next turn can outweigh what that
/// turn asks. Antigravity's next turn is told instead when no Stop came after
/// the one that asked in its turn.
#[allow(clippy::too_many_arguments)]
pub fn at_stop(
    git: &Git,
    state: &mut State,
    top: &str,
    root: &str,
    store: &str,
    settings: &Translations,
    agent: Agent,
    payload: &Map<String, Value>,
) -> Result<Stopped> {
    let continued = agent.continued(payload);
    let mut written = written(state);
    // Without turn ids, the agent tells whether an earlier Stop came in the
    // turn.
    let same_turn = match agent.turn_id(payload) {
        Some(_) => Some(true),
        None => agent.later_stop(payload),
    };
    let now = agent.turn_id(payload).flatten().into();
    shell_writes(git, state, top, root, &mut written, &now, same_turn);
    let mut here: Vec<Doc> = written
        .iter()
        .filter(|(_, entry)| entry["worktree"] == root)
        .filter_map(|(real, _)| Some((below(real, root)?.to_owned(), real.clone())))
        .collect();
    let names = match here.is_empty() {
        true => Ok(Vec::new()),
        false => tr::listed(git, top),
    };
    if let Ok(names) = &names {
        // One Git ignores is no public document, whatever the check finds.
        here.retain(|(rel, real)| {
            let listed = names.contains(rel);
            if !listed {
                written.shift_remove(real);
            }
            listed
        });
    }
    // What this Stop found changed stays if the check fails.
    keep(state, written.clone());
    let mut stopped = Stopped::default();
    if here.is_empty() {
        session::fresh_notices(state, UNCHECKED, root, &[]);
        return Ok(stopped);
    }
    let wanted: Vec<String> = here.iter().map(|(rel, _)| rel.clone()).collect();
    let catalog =
        names.and_then(|names| tr::catalog(git, top, store, settings, &names, Some(&wanted)));
    let catalog = match catalog {
        Ok(catalog) => catalog,
        Err(Error::Git(e)) => return Err(e.into()),
        Err(Error::Unreadable(why)) => {
            stopped.held = session::fresh_notices(state, UNCHECKED, root, &[unchecked(&why)]);
            return Ok(stopped);
        }
    };
    // Asked of Git once, when needed.
    let mut unusable = None;
    let unread = catalog.unread();
    let mut waiting = None;
    let mut candidates = Vec::new();
    let changed = |shown: &str| {
        format!(
            "{PREFIX}{shown} changed after this session wrote it, and had no matching \
             translation when a turn was about to end; `{NAME} tr status` in the checkout tells \
             how it is now."
        )
    };
    for (rel, real) in &here {
        let shown = join(top, rel);
        let found = catalog.docs.iter().find(|doc| doc.source == *rel);
        let (Some(own), Some(found)) = (catalog.own.as_deref(), found) else {
            // On a detached HEAD, or gone.
            written.shift_remove(real);
            continue;
        };
        let entry = &written[real.as_str()];
        let sha = entry["sha"].clone();
        let stop = entry.get("stop").and_then(Value::as_str).map(str::to_owned);
        let (digest, status) = match &found.state {
            Read::Read {
                status: Status::Matching { .. } | Status::Excluded,
                ..
            } => {
                written.shift_remove(real);
                continue;
            }
            Read::Unreadable(why) => {
                stopped.held.push(format!(
                    "{PREFIX}{shown}, which this session wrote, could not be read to check its \
                     translation: {why}."
                ));
                written.shift_remove(real);
                continue;
            }
            Read::Read { digest, status, .. } => (digest, status),
        };
        if sha != digest.as_str() {
            stopped.held.push(changed(&shown));
            written.shift_remove(real);
            continue;
        }
        if unread.is_some() {
            // A translation that could not be read may match at the next
            // Stop.
            waiting = unread;
            continue;
        }
        // Every record was read, the own one too, so only the sidecar can be
        // in the way.
        let unusable = match &unusable {
            Some(why) => why,
            None => unusable.insert(tr::unusable(git, store)?),
        };
        if let Some(why) = unusable {
            stopped.held.push(format!(
                "{PREFIX}when a turn was about to end, {shown}, which this session wrote, had no \
                 matching translation, but {why}."
            ));
            written.shift_remove(real);
            continue;
        }
        if stop.as_deref() == Some(TOLD) && continued != Some(false) {
            continue;
        }
        let blocked = stop.as_deref() == Some(BLOCKED);
        // Antigravity's Stop asked in an earlier turn that had no Stop after
        // it, so the model may not have got the request, and what this Stop
        // tells the user reaches no one.
        let unheard = blocked && same_turn == Some(false);
        if unheard || !blocked && continued != Some(false) {
            // Without a path or command: the next turn may be on another branch.
            stopped.held.push(format!(
                "{PREFIX}when a turn was about to end, {shown}, which this session wrote, had no \
                 matching translation; `{NAME} tr status` in the checkout tells how it is now."
            ));
            if unheard {
                written.shift_remove(real);
                continue;
            }
            let entry = written[real.as_str()]
                .as_object_mut()
                .expect("listed above");
            entry.insert("stop".into(), TOLD.into());
            continue;
        }
        let target = tr::set_path(store, own, &translation_name(rel, &settings.suffix));
        let command = format!("`{}`", tr::record_command(digest, &shown));
        if !blocked {
            let step = tr::next_step(&catalog, store, &settings.suffix, rel, &command);
            let former = match status {
                Status::Stale { other } if *other != target => {
                    format!("one of another version, language or suffix is at {other}; ")
                }
                _ => String::new(),
            };
            let line = format!("- {shown}: {former}{step}");
            candidates.push((rel, real, shown, line));
            continue;
        }
        stopped.user.push(format!(
            "{PREFIX}{shown} still has no matching translation after the turn went on for it; its \
             translation goes in {target}, and {command} records one made for this version."
        ));
        written.shift_remove(real);
    }
    let mut blocking = Vec::new();
    for (rel, real, shown, line) in candidates {
        // Read again just before deciding: someone may have changed or
        // replaced it while the check ran.
        let now = fsx::read_settled(top, rel).map(|data| sha256(&data));
        let entry = written[real.as_str()]
            .as_object_mut()
            .expect("listed above");
        match now {
            Some(now) if entry["sha"] == now.as_str() => {
                entry.insert("stop".into(), BLOCKED.into());
                blocking.push(line);
            }
            // Kept as it is, for the next Stop to check again.
            None => stopped.held.push(format!(
                "{PREFIX}{shown} could not be read again to confirm its translation is missing; \
                 the next stop checks it again."
            )),
            Some(_) => {
                stopped.held.push(changed(&shown));
                written.shift_remove(real);
            }
        }
    }
    keep(state, written);
    let waiting: Vec<String> = waiting.map(unchecked).into_iter().collect();
    let fresh = session::fresh_notices(state, UNCHECKED, root, &waiting);
    stopped.held.extend(fresh);
    if !blocking.is_empty() {
        stopped.reason = Some(format!(
            "{PREFIX}before you finish, update the translations of these public documents this \
             session wrote, or say why you leave them as they are. The turn goes on for this only \
             once.\n{}",
            blocking.join("\n")
        ));
    }
    Ok(stopped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_changes_what_differs_from_its_start_or_from_head() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        // path, at the start (None: clean then, as at HEAD), now, and
        // whether the turn changed it.
        let rows = [
            ("edited.md", Some(json!(a)), json!(b), true),
            ("as_before.md", Some(json!(a)), json!(a), false),
            ("gone.md", Some(json!(a)), Value::Null, false),
            ("unread_then.md", Some(Value::Null), json!(a), true),
            ("new.md", None, json!(a), true),
            ("committed.md", None, json!(a), false),
            ("changed.md", None, json!(b), true),
            ("deleted.md", None, Value::Null, false),
        ];
        let before: Map<String, Value> = rows
            .iter()
            .filter_map(|(path, start, ..)| Some(((*path).into(), start.clone()?)))
            .collect();
        let now: Map<String, Value> = rows
            .iter()
            .map(|(path, _, now, _)| ((*path).into(), now.clone()))
            .collect();
        let asked = |paths: &[&str]| {
            assert_eq!(paths, ["new.md", "committed.md", "changed.md"]);
            Some(vec![None, Some(a.clone()), Some(a.clone())])
        };
        let changed = turn_changes(&before, &now, asked);
        let expected: Vec<&str> = rows.iter().filter(|row| row.3).map(|row| row.0).collect();
        assert_eq!(changed, expected);
        // What HEAD held unknown: only what the turn's start shows.
        let changed = turn_changes(&before, &now, |_| None);
        assert_eq!(changed, ["edited.md", "unread_then.md"]);
        assert!(turn_changes(&now, &now, |_| panic!("nothing unseen")).is_empty());
    }

    #[test]
    fn a_look_takes_at_most_what_the_call_can_spare() {
        let ms = Duration::from_millis;
        let start = |left| share(left, TURN_START_LIMIT, TURN_START_RESERVE);
        assert_eq!(start(None), Some(ms(1000)));
        assert_eq!(start(Some(ms(5000))), Some(ms(1000)));
        assert_eq!(start(Some(ms(1200))), Some(ms(700)));
        // No time for Git: no look, and so no base.
        assert_eq!(start(Some(ms(400))), None);
        let stop = |left| share(left, STOP_LIMIT, STOP_RESERVE);
        assert_eq!(stop(Some(ms(5000))), Some(ms(1500)));
        assert_eq!(stop(Some(ms(2500))), Some(ms(500)));
        let head = share(Some(ms(2500)), HEAD_LIMIT, STOP_RESERVE);
        assert_eq!(head, Some(ms(500)));
    }

    #[test]
    fn writes_are_sorted_into_documents_and_set_files() {
        let dir = crate::base::testdir::TestDir::new();
        let root = realpath(dir.path()).unwrap();
        let store = join(&root, "store");
        std::fs::create_dir_all(join(&store, "translations/main")).unwrap();
        let paths = [
            "w/README.md",
            "w/docs/guide.md",
            "w/notes.txt",
            "store/translations/main/README-ja.md",
            "store/translations/.record.json",
            "elsewhere/x.md",
        ];
        let paths: Vec<String> = paths.iter().map(|path| join(&root, path)).collect();
        let (docs, sets) = written_paths(&paths, &join(&root, "w"), &store).unwrap();
        let docs: Vec<_> = docs.iter().map(|(rel, _)| rel.as_str()).collect();
        assert_eq!(docs, ["README.md", "docs/guide.md"]);
        assert_eq!(sets, [(paths[3].clone(), "main".to_owned())]);
    }
}

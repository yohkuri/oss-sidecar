//! The translations module in hooks, Python's `translation_hooks`: the
//! record kept after a write to a public document, and Stop's one
//! continuation for a translation the session left out. Nothing is asked
//! of the model right after the write, since a request then outweighed a
//! user's request to change no other file; only what Stop cannot ask for is
//! told then.
//!
//! Only the documents the session wrote are checked: those file tools
//! wrote, and those Stop finds changed since the turn began, as a shell
//! command leaves them; a full scan belongs to `tr status` and `doctor`.
//! The session's state keeps the documents it wrote, with the digest each
//! write left, the documents told of in the current turn, and the changed
//! Markdown files as the turn began. See "translations" under Modules, and
//! "Event mapping", in docs/design.md.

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
    self as tr, Catalog, Error, State as Read, Status, is_source, translation_name,
};

/// Real path -> {"sha": the SHA-256 the session's last write left,
/// "worktree": the real root it was written in, "stop": [`BLOCKED`] or
/// [`TOLD`] once Stop has}.
const WRITTEN: &str = "written";
/// {"turn": the turn last seen, "docs": the real paths reminded of in it}.
const REMINDED: &str = "reminded";
/// The turns counted, for an agent that gives no turn id.
const TURN: &str = "turn";
/// Worktree root -> why Stop could not check its translations, as
/// [`session::fresh_notices`] keeps it.
const UNCHECKED: &str = "unchecked";
/// Stop asked the model to go on for the document.
const BLOCKED: &str = "blocked";
/// Stop told the document's missing translation without going on.
const TOLD: &str = "told";
/// {"turn": the turn it was taken in, "worktree": the real root, "head":
/// HEAD's object id or null before the first commit, "docs": {path from the
/// root: the SHA-256 of a changed or untracked Markdown file, or null when
/// it is gone or could not be read}, "stopped": whether a Stop has used
/// it}. Each Stop moves it on to what that Stop saw.
const TURN_BASE: &str = "turn_base";
/// Changed Markdown files past which no base is kept.
const MAX_BASE: usize = 200;
/// The time each look may take, and what it leaves of the call's.
const TURN_START_LIMIT: Duration = Duration::from_secs(1);
const TURN_START_RESERVE: Duration = Duration::from_millis(500);
const STOP_LIMIT: Duration = Duration::from_millis(1500);
const HEAD_LIMIT: Duration = Duration::from_secs(1);
/// Stop's time left for the check that follows its look.
const STOP_RESERVE: Duration = Duration::from_secs(2);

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

/// What tells this turn from others, as the state keeps it: the agent's
/// id for it, or the turns counted so far; null when neither is known.
pub fn turn(state: &State, agent: Agent, payload: &Map<String, Value>) -> Value {
    match agent.turn_id(payload) {
        None => turn_count(state).into(),
        Some(id) => id.map_or(Value::Null, Value::from),
    }
}

fn turn_count(state: &State) -> i64 {
    state.get(TURN).and_then(Value::as_i64).unwrap_or(0)
}

/// Counts a turn, for an agent that gives no turn id.
fn advance_turn(state: &mut State) {
    state.insert(TURN.into(), turn_count(state).saturating_add(1).into());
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

/// The real paths of the documents reminded of in the turn `now`, as
/// [`REMINDED`] holds them; none yet in another turn. A session without turn
/// ids has one turn.
fn reminded<'s>(state: &'s mut State, now: &Value) -> &'s mut Vec<Value> {
    let held = state.entry(REMINDED).or_insert(Value::Null);
    if held["turn"] != *now || !held["docs"].is_array() {
        *held = json!({"turn": now, "docs": []});
    }
    held["docs"].as_array_mut().expect("just checked")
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
/// of the call's.
fn time_for(git: &Git, limit: Duration, reserve: Duration) -> Duration {
    share(git.deadline().remaining(), limit, reserve)
}

/// [`time_for`], with `left` of the call's time, None when it has no end.
fn share(left: Option<Duration>, limit: Duration, reserve: Duration) -> Duration {
    left.map_or(limit, |left| left.saturating_sub(reserve).min(limit))
}

/// The [`Scan`] of the worktree at `top`, None on a detached HEAD, past
/// [`MAX_BASE`] files, or when Git fails or the whole takes longer than
/// `timeout`.
fn scan(git: &Git, top: &str, timeout: Duration) -> Option<Scan> {
    if timeout.is_zero() {
        return None;
    }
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
    scan(
        git,
        top,
        time_for(git, TURN_START_LIMIT, TURN_START_RESERVE),
    )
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

/// Notes a turn's start, from the `payload` of `agent`: counts it for an
/// agent that gives no turn id, and keeps `found`, the changed Markdown
/// files as the turn begins in the worktree at the real `root`, for Stop
/// to tell what the turn changed. A turn start within a turn already
/// noted, as a message sent while the turn runs might give, keeps the
/// earlier base; without turn ids each start counts a new turn, so that
/// never happens.
pub fn note_turn_start(
    state: &mut State,
    agent: Agent,
    payload: &Map<String, Value>,
    found: Option<Scan>,
    root: &str,
) {
    if agent.turn_id(payload).is_none() {
        advance_turn(state);
    }
    let now = &turn(state, agent, payload);
    if now.is_null() {
        state.remove(TURN_BASE);
        return;
    }
    if state
        .get(TURN_BASE)
        .is_some_and(|held| held["turn"] == *now)
    {
        return;
    }
    match found {
        Some(found) => set_base(state, now, root, false, found),
        // Stop must not compare with an older turn.
        None => {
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
    let Some(found) = scan(git, top, time_for(git, STOP_LIMIT, STOP_RESERVE)) else {
        state.remove(TURN_BASE);
        return;
    };
    let at_head = |paths: &[&str]| match &head {
        None => Some(vec![None; paths.len()]),
        Some(head) => {
            let timeout = time_for(git, HEAD_LIMIT, STOP_RESERVE);
            if timeout.is_zero() {
                return None;
            }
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

/// What a look at the translations found, or why it could not be had.
type Looked<T> = std::result::Result<T, String>;

/// `found`, with what Git failed at as the call's failure.
fn looked<T>(found: std::result::Result<T, Error>) -> Result<Looked<T>> {
    match found {
        Ok(found) => Ok(Ok(found)),
        Err(Error::Git(e)) => Err(e.into()),
        Err(Error::Unreadable(why)) => Ok(Err(why)),
    }
}

/// The catalog of the documents `docs` of the worktree at `top`.
fn catalog_of(
    git: &Git,
    top: &str,
    store: &str,
    settings: &Translations,
    docs: &[Doc],
) -> Result<Looked<Catalog>> {
    let wanted: Vec<String> = docs.iter().map(|(rel, _)| rel.clone()).collect();
    let listed = tr::listed(git, top);
    looked(listed.and_then(|names| tr::catalog(git, top, store, settings, &names, Some(&wanted))))
}

/// The documents of a catalog, and what writing a translation to the own
/// set takes.
struct Checked<'c> {
    git: &'c Git<'c>,
    catalog: &'c Catalog,
    store: &'c str,
    suffix: &'c str,
    /// Why the sidecar takes no translation, asked of Git once when needed.
    unusable: Option<Option<String>>,
}

/// How the catalog found the document `source`.
fn state_of<'c>(catalog: &'c Catalog, source: &str) -> Option<&'c Read> {
    let doc = catalog.docs.iter().find(|doc| doc.source == source);
    doc.map(|doc| &doc.state)
}

impl<'c> Checked<'c> {
    fn new(
        git: &'c Git<'c>,
        catalog: &'c Catalog,
        store: &'c str,
        settings: &'c Translations,
    ) -> Self {
        Checked {
            git,
            catalog,
            store,
            suffix: &settings.suffix,
            unusable: None,
        }
    }

    /// Where the own set `own` takes the translation of `source`.
    fn target(&self, own: &str, source: &str) -> String {
        tr::set_path(self.store, own, &translation_name(source, self.suffix))
    }

    /// Why no `tr record` can be given for a document, if so.
    fn no_command(&mut self) -> Result<Option<String>> {
        if self.catalog.own.is_some() && self.unusable.is_none() {
            self.unusable = Some(tr::unusable(self.git, self.store)?);
        }
        let unusable = self.unusable.as_ref().and_then(Option::as_deref);
        Ok(tr::record_problem(self.catalog, unusable))
    }
}

/// What a write tells: the context for the model and the notices for the
/// user.
pub type Told = (Vec<String>, Vec<String>);

/// After a write of the Markdown files `docs` of the worktree at `top`,
/// whose real root is `root`, and of the files `set_files` in translation
/// sets, in the turn `now`: what to tell, keeping the digest each write to
/// a public document left.
#[allow(clippy::too_many_arguments)]
pub fn after_write(
    git: &Git,
    state: &mut State,
    top: &str,
    store: &str,
    settings: &Translations,
    root: &str,
    docs: Vec<Doc>,
    set_files: &[SetFile],
    now: &Value,
) -> Result<Told> {
    let mut notices = Vec::new();
    let mut written = written(state);
    let mut found = None;
    if !docs.is_empty() {
        match catalog_of(git, top, store, settings, &docs)? {
            Ok(catalog) => found = Some(catalog),
            Err(why) => notices.push(unchecked(&why)),
        }
    }
    if !set_files.is_empty() {
        let (full_ref, own) = match &found {
            Some(catalog) => (catalog.full_ref.clone(), catalog.own.clone()),
            None => {
                let full_ref = handoff::current_branch(git, top)?;
                let own = full_ref.as_deref().map(handoff::note_name);
                (full_ref, own)
            }
        };
        let destination = full_ref
            .as_deref()
            .zip(own.as_deref())
            .map(|(full_ref, own)| {
                let branch = handoff::branch_name(full_ref);
                format!(
                    "translations for {branch} go into {}.",
                    tr::set_dir(store, own)
                )
            });
        for (path, name) in set_files {
            if own.as_ref() == Some(name) {
                continue;
            }
            let message = match &destination {
                None => format!(
                    "{PREFIX}{path} is in the translation set {name}, but HEAD is detached here, \
                     so no branch's set takes translations."
                ),
                Some(destination) => format!(
                    "{PREFIX}{path} is in the translation set of another branch, {name}; \
                     {destination}"
                ),
            };
            notices.push(message);
        }
    }
    // What the user hears, the model hears too.
    let mut context = notices.clone();
    let Some(catalog) = &found else {
        keep(state, written);
        return Ok((context, notices));
    };
    let mut checked = Checked::new(git, catalog, store, settings);
    let held = reminded(state, now);
    for (rel, real) in &docs {
        let Some(Read::Read { digest, status, .. }) = state_of(catalog, rel) else {
            // Deleted, no public document, or unread.
            written.shift_remove(real);
            continue;
        };
        // Kept also when a translation matches now: Stop checks again.
        note_write(&mut written, real, digest, root);
        if status.is_settled() || held.iter().any(|doc| doc == real) {
            continue;
        }
        let why = if catalog.own.is_none() {
            let why = "HEAD is detached here: translations are recorded per branch, so none is \
                       written for it here";
            Some(why.to_owned())
        } else {
            checked.no_command()?
        };
        let Some(why) = why else {
            // Stop asks for the translation once the turn is done.
            continue;
        };
        held.push(real.as_str().into());
        let shown = join(top, rel);
        context.push(format!(
            "{PREFIX}you changed the public document {shown}, but {why}."
        ));
    }
    keep(state, written);
    Ok((context, notices))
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
/// turn asks.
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
    let now = turn(state, agent, payload);
    shell_writes(git, state, top, root, &mut written, &now, same_turn);
    // What this Stop found changed stays if the check fails.
    keep(state, written.clone());
    let here: Vec<Doc> = written
        .iter()
        .filter(|(_, entry)| entry["worktree"] == root)
        .filter_map(|(real, _)| Some((below(real, root)?.to_owned(), real.clone())))
        .collect();
    let mut stopped = Stopped::default();
    if here.is_empty() {
        session::fresh_notices(state, UNCHECKED, root, &[]);
        return Ok(stopped);
    }
    let catalog = match catalog_of(git, top, store, settings, &here)? {
        Ok(catalog) => catalog,
        Err(why) => {
            stopped.held = session::fresh_notices(state, UNCHECKED, root, &[unchecked(&why)]);
            return Ok(stopped);
        }
    };
    let mut checked = Checked::new(git, &catalog, store, settings);
    let unread = catalog.unread();
    let mut waiting = None;
    let mut candidates = Vec::new();
    let changed = |shown: &str| {
        format!(
            "{PREFIX}{shown} changed after this session wrote it, and has no matching \
             translation; `{NAME} tr status` lists it."
        )
    };
    for (rel, real) in &here {
        let shown = join(top, rel);
        let found = state_of(&catalog, rel);
        let (Some(own), Some(found)) = (catalog.own.as_deref(), found) else {
            written.shift_remove(real);
            continue;
        };
        let entry = &written[real.as_str()];
        let sha = entry["sha"].clone();
        let stop = entry.get("stop").and_then(Value::as_str).map(str::to_owned);
        let digest = match found {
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
            Read::Read { digest, .. } => digest,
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
        if let Some(why) = checked.no_command()? {
            stopped.held.push(format!(
                "{PREFIX}{shown}, which this session wrote, has no matching translation, but \
                 {why}."
            ));
            written.shift_remove(real);
            continue;
        }
        if stop.as_deref() == Some(TOLD) && continued != Some(false) {
            continue;
        }
        let target = checked.target(own, rel);
        let command = format!("`{}`", tr::record_command(digest, &shown));
        if stop.as_deref() != Some(BLOCKED) && continued == Some(false) {
            let line = format!("- {shown}: write {target}, then run {command}");
            candidates.push((rel, real, shown, line));
            continue;
        }
        let fact = format!(
            "its translation goes in {target}, and {command} records one made for this version"
        );
        if stop.as_deref() == Some(BLOCKED) {
            stopped.user.push(format!(
                "{PREFIX}{shown} still has no matching translation after the turn went on for \
                 it; {fact}."
            ));
            written.shift_remove(real);
        } else {
            stopped.held.push(format!(
                "{PREFIX}{shown}, which this session wrote, has no matching translation; {fact}."
            ));
            let entry = written[real.as_str()]
                .as_object_mut()
                .expect("listed above");
            entry.insert("stop".into(), TOLD.into());
        }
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
        assert_eq!(start(None), ms(1000));
        assert_eq!(start(Some(ms(5000))), ms(1000));
        assert_eq!(start(Some(ms(1200))), ms(700));
        // No time for Git: no look, and so no base.
        assert_eq!(start(Some(ms(400))), Duration::ZERO);
        let stop = |left| share(left, STOP_LIMIT, STOP_RESERVE);
        assert_eq!(stop(Some(ms(5000))), ms(1500));
        assert_eq!(stop(Some(ms(2500))), ms(500));
        assert_eq!(share(Some(ms(2500)), HEAD_LIMIT, STOP_RESERVE), ms(500));
    }

    #[test]
    fn reminders_count_for_their_turn() {
        let mut state = State::new();
        reminded(&mut state, &json!("p1")).push("/w/a.md".into());
        assert_eq!(*reminded(&mut state, &json!("p1")), ["/w/a.md"]);
        assert!(reminded(&mut state, &json!("p2")).is_empty());
        // Without turn ids, once per session.
        let mut state = State::new();
        reminded(&mut state, &Value::Null).push("/w/a.md".into());
        assert_eq!(*reminded(&mut state, &Value::Null), ["/w/a.md"]);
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

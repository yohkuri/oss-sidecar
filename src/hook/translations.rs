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
//! Markdown files as the turn began, in the shapes the Python version
//! reads and writes. See "translations" under Modules, and "Event mapping",
//! in docs/design.md.

use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::session::State;
use super::{PREFIX, Result};
use crate::NAME;
use crate::agents::Agent;
use crate::base::digest::{is_sha256, sha256};
use crate::base::posix_path::{below, isabs, join, realpath};
use crate::fsx;
use crate::git::{Git, is_object_id};
use crate::manifest::Translations;
use crate::modules::handoff;
use crate::modules::translations::{
    self as tr, Catalog, Error, State as Read, Status, is_source, translation_name,
};

/// Real path -> {"sha": the SHA-256 the session's last write left,
/// "worktree": the real root it was written in, "stop": [`BLOCKED`] or
/// [`TOLD`] once Stop has, "reason": why the model was last told it could
/// not record the translation}.
const WRITTEN: &str = "written";
/// {"turn": the turn last seen, "docs": the real paths reminded of in it,
/// "unnamed": those reminded of by calls that named no turn since}.
const REMINDED: &str = "reminded";
/// The turns counted, for an agent that gives no turn id.
const TURN: &str = "turn";
/// Worktree root -> why Stop could not check its translations, as last told.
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
/// Markdown files in
/// the worktree at the real `root`, and the files in the translation sets
/// of the sidecar `store`, each with its set's name.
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
        } else if real
            .as_bytes()
            .last_chunk::<3>()
            .is_some_and(|end| end.eq_ignore_ascii_case(b".md"))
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

/// Whether `value` can name a turn: null, a string or an integer.
fn turn_value(value: &Value) -> bool {
    value.is_null() || value.is_string() || value.is_i64() || value.is_u64()
}

/// The entries of [`WRITTEN`] in the shape this tool writes; the others
/// are dropped at the next save.
fn written(state: &State) -> Map<String, Value> {
    let Some(Value::Object(held)) = state.get(WRITTEN) else {
        return Map::new();
    };
    let valid = |path: &str, entry: &Value| {
        let Value::Object(entry) = entry else {
            return false;
        };
        isabs(path)
            && entry
                .get("sha")
                .and_then(Value::as_str)
                .is_some_and(is_sha256)
            && entry.get("worktree").is_some_and(Value::is_string)
            && entry
                .get("stop")
                .is_none_or(|stop| stop.is_null() || stop == BLOCKED || stop == TOLD)
            && entry.get("reason").is_none_or(Value::is_string)
    };
    let held = held.iter().filter(|(path, entry)| valid(path, entry));
    held.map(|(path, entry)| (path.clone(), entry.clone()))
        .collect()
}

fn keep(state: &mut State, written: Map<String, Value>) {
    if written.is_empty() {
        state.remove(WRITTEN);
    } else {
        state.insert(WRITTEN.into(), written.into());
    }
}

/// Records a write of `real` that left `digest`, keeping the reason the
/// model was last told it could not record the translation.
fn note_write<'w>(
    written: &'w mut Map<String, Value>,
    real: &str,
    digest: &str,
    root: &str,
) -> &'w mut Map<String, Value> {
    let reason = written
        .get(real)
        .and_then(|entry| entry.get("reason"))
        .cloned();
    let mut entry = Map::new();
    entry.insert("sha".into(), digest.into());
    entry.insert("worktree".into(), root.into());
    if let Some(reason) = reason {
        entry.insert("reason".into(), reason);
    }
    written.insert(real.to_owned(), entry.into());
    written[real].as_object_mut().expect("just inserted")
}

/// The record of the documents reminded of in the turn `now`, as
/// [`REMINDED`] holds it. A call naming no turn counts for the turn last
/// seen; when a new turn is named next, its reminders count for that turn
/// instead, since no change of turn was seen between them. So a session
/// without turn ids is reminded once per document.
fn reminded<'s>(state: &'s mut State, now: &Value) -> &'s mut Map<String, Value> {
    let mut held = match state.remove(REMINDED) {
        Some(Value::Object(held))
            if held.get("turn").is_none_or(turn_value)
                && held.get("docs").is_some_and(Value::is_array) =>
        {
            held
        }
        _ => Map::from_iter([("turn".into(), now.clone()), ("docs".into(), json!([]))]),
    };
    if held
        .get("unnamed")
        .is_some_and(|unnamed| !unnamed.is_array())
    {
        held.insert("unnamed".into(), json!([]));
    }
    let seen = held.get("turn").unwrap_or(&Value::Null);
    if !now.is_null() && seen.is_null() {
        held.insert("turn".into(), now.clone());
    } else if !now.is_null() && seen != now {
        let unnamed = held.remove("unnamed").unwrap_or_else(|| json!([]));
        held = Map::from_iter([("turn".into(), now.clone()), ("docs".into(), unnamed)]);
    }
    if now.is_null() {
        held.entry("unnamed").or_insert_with(|| json!([]));
    } else {
        held.remove("unnamed");
    }
    state.insert(REMINDED.into(), held.into());
    state[REMINDED].as_object_mut().expect("just inserted")
}

fn was_reminded(held: &Map<String, Value>, real: &str) -> bool {
    let docs = held.get("docs").and_then(Value::as_array);
    docs.is_some_and(|docs| docs.iter().any(|doc| doc == real))
}

fn remind(held: &mut Map<String, Value>, real: &str) {
    for key in ["docs", "unnamed"] {
        if let Some(Value::Array(docs)) = held.get_mut(key) {
            docs.push(real.into());
        }
    }
}

/// What a notice says when the translations of the documents the session
/// wrote could not be checked, for `why`.
fn unchecked(why: &str) -> String {
    format!(
        "{PREFIX}the translations of the documents this session wrote could not be checked \
         ({why}); run `{NAME} tr status`."
    )
}

/// The notice that the translations of the worktree at the real `root`
/// could not be checked, `message`, once until it changes; None forgets
/// the last one told.
fn tell_unchecked(state: &mut State, root: &str, message: Option<String>) -> Vec<String> {
    let mut told = match state.remove(UNCHECKED) {
        Some(Value::Object(told)) => told,
        _ => Map::new(),
    };
    let fresh = match message {
        Some(message) if told.get(root).and_then(Value::as_str) != Some(&message) => {
            told.insert(root.to_owned(), message.clone().into());
            vec![message]
        }
        Some(_) => Vec::new(),
        None => {
            told.remove(root);
            Vec::new()
        }
    };
    if !told.is_empty() {
        state.insert(UNCHECKED.into(), told.into());
    }
    fresh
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

/// The turn's base, when [`TURN_BASE`] holds one in the shape this tool
/// writes; else it is dropped.
fn turn_base(state: &mut State) -> Option<&Map<String, Value>> {
    let valid = |held: &Map<String, Value>| {
        let turn = held.get("turn").unwrap_or(&Value::Null);
        let head = held.get("head").unwrap_or(&Value::Null);
        // An object id only: it goes to Git.
        let head = head.is_null() || head.as_str().is_some_and(is_object_id);
        let digest = |value: &Value| value.is_null() || value.as_str().is_some_and(is_sha256);
        !turn.is_null()
            && turn_value(turn)
            && held.get("worktree").is_some_and(Value::is_string)
            && head
            && held
                .get("docs")
                .and_then(Value::as_object)
                .is_some_and(|docs| docs.values().all(digest))
            && held.get("stopped").is_some_and(Value::is_boolean)
    };
    if !state
        .get(TURN_BASE)
        .and_then(Value::as_object)
        .is_some_and(valid)
    {
        state.remove(TURN_BASE);
        return None;
    }
    state.get(TURN_BASE).and_then(Value::as_object)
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
    if turn_base(state).is_some_and(|held| held.get("turn") == Some(now)) {
        return;
    }
    match found {
        Some(found) if !now.is_null() && turn_value(now) => {
            set_base(state, now, root, false, found)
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
    let Some(held) = turn_base(state) else {
        return;
    };
    if held.get("worktree").and_then(Value::as_str) != Some(root) || held.get("turn") != Some(now) {
        return;
    }
    if held.get("stopped") == Some(&Value::Bool(true)) && same_turn != Some(true) {
        // A turn's first Stop with a base an earlier Stop used: the base is
        // from an earlier turn, whose successor's start was not noted.
        state.remove(TURN_BASE);
        return;
    }
    let head = held.get("head").and_then(Value::as_str).map(str::to_owned);
    let before = held
        .get("docs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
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

/// The catalog of the documents `docs` of the worktree at `top`, which
/// Git lists as `names`.
fn catalog_of(
    git: &Git,
    top: &str,
    store: &str,
    settings: &Translations,
    names: &[String],
    docs: &[Doc],
) -> Result<Looked<Catalog>> {
    let wanted: Vec<String> = docs.iter().map(|(rel, _)| rel.clone()).collect();
    looked(tr::catalog(git, top, store, settings, names, Some(&wanted)))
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

/// The documents `docs`, each as Git lists it in `names` where only case
/// or Unicode normalization tell the names apart, once each.
fn spelled_as_listed(top: &str, root: &str, docs: Vec<Doc>, names: &[String]) -> Vec<Doc> {
    let rels: Vec<&str> = docs.iter().map(|(rel, _)| rel.as_str()).collect();
    let spelled = tr::as_listed(top, &rels, names);
    let mut listed: Vec<Doc> = Vec::new();
    for ((rel, real), spelled) in docs.into_iter().zip(spelled) {
        let real = if spelled == rel {
            real
        } else {
            join(root, &spelled)
        };
        if !listed.iter().any(|(known, _)| *known == spelled) {
            listed.push((spelled, real));
        }
    }
    listed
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

    /// Why no `tr record` can be given for the document `source`, whose
    /// status is `status`, if so.
    fn no_command(&mut self, source: &str, status: &Status) -> Result<Option<String>> {
        if let Status::Unplaceable(why) = status {
            return Ok(Some(format!("its translation cannot be placed: {why}")));
        }
        if self.catalog.own.is_some() && self.unusable.is_none() {
            self.unusable = Some(tr::unusable(self.git, self.store)?);
        }
        let unusable = self.unusable.as_ref().and_then(Option::as_deref);
        Ok(tr::record_problem(
            self.catalog,
            self.store,
            self.suffix,
            source,
            unusable,
        ))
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
    mut docs: Vec<Doc>,
    set_files: &[SetFile],
    now: &Value,
) -> Result<Told> {
    let mut notices = Vec::new();
    let mut written = written(state);
    let mut found = None;
    if !docs.is_empty() {
        let names = looked(tr::listed(git, top))?;
        // The turn is seen whatever follows.
        reminded(state, now);
        let checked = match names {
            Err(why) => Err(why),
            Ok(names) => {
                docs = spelled_as_listed(top, root, docs, &names);
                if docs.iter().any(|(rel, _)| names.contains(rel)) {
                    catalog_of(git, top, store, settings, &names, &docs)?.map(Some)
                } else {
                    // No public document: nothing for Stop.
                    for (_, real) in docs.drain(..) {
                        written.shift_remove(&real);
                    }
                    Ok(None)
                }
            }
        };
        match checked {
            Ok(catalog) => found = catalog,
            Err(why) => {
                // Kept for Stop, which checks again; whether they are public
                // documents is for it to tell.
                for (rel, real) in &docs {
                    match digest_of(top, rel) {
                        Some(digest) => {
                            let entry = json!({"sha": digest, "worktree": root});
                            written.insert(real.clone(), entry);
                        }
                        // No digest of this write: an older one must not
                        // stand for it.
                        None => {
                            written.shift_remove(real);
                        }
                    }
                }
                notices.push(unchecked(&why));
            }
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
        let ignore_case = git.ignore_case(store)?;
        let key = |name: &str| tr::name_key(name, ignore_case);
        let own_key = own.as_deref().map(key);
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
            if Some(key(name)) == own_key {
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
        let entry = note_write(&mut written, real, digest, root);
        let had_reason = entry.contains_key("reason");
        if matches!(status, Status::Matching { .. } | Status::Excluded) {
            continue;
        }
        let told = was_reminded(held, real);
        if told && (catalog.own.is_none() || !had_reason) {
            // Only a saved obstruction can clear without a new notice.
            continue;
        }
        let (why, explanation) = if catalog.own.is_none() {
            let why = "HEAD is detached here: translations are recorded per branch, so none is \
                       written for it here";
            (None, Some(why.to_owned()))
        } else {
            let why = checked.no_command(rel, status)?;
            (why.clone(), why)
        };
        if told && explanation.is_some() {
            // Keep the reason the model heard so Stop can report a new one.
            continue;
        }
        match why {
            None => entry.remove("reason"),
            Some(why) => entry.insert("reason".into(), why.into()),
        };
        let Some(explanation) = explanation else {
            // Stop asks for the translation once the turn is done.
            continue;
        };
        remind(held, real);
        let shown = join(top, rel);
        context.push(format!(
            "{PREFIX}you changed the public document {shown}, but {explanation}."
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
        tell_unchecked(state, root, None);
        return Ok(stopped);
    }
    let catalog = match looked(tr::listed(git, top))? {
        Ok(names) => catalog_of(git, top, store, settings, &names, &here)?,
        Err(why) => Err(why),
    };
    let catalog = match catalog {
        Ok(catalog) => catalog,
        Err(why) => {
            stopped.held = tell_unchecked(state, root, Some(unchecked(&why)));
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
        let reason = entry
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let (digest, status) = match found {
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
        if let Some(why) = checked.no_command(rel, status)? {
            if Some(&why) != reason.as_ref() {
                stopped.held.push(format!(
                    "{PREFIX}{shown}, which this session wrote, has no matching translation, but \
                     {why}."
                ));
            }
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
    let waiting = waiting.map(unchecked);
    stopped.held.extend(tell_unchecked(state, root, waiting));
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

    fn map(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => panic!("{value}"),
        }
    }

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
    fn a_base_in_another_shape_is_dropped() {
        let base = |field: &str, value: Value| {
            let mut base = map(json!({
                "turn": "p1", "worktree": "/w", "head": null, "docs": {}, "stopped": false,
            }));
            base.insert(field.into(), value);
            map(json!({TURN_BASE: base, "other": 1}))
        };
        let good = [
            ("turn", json!(3)),
            ("head", json!("a".repeat(40))),
            ("docs", json!({"a.md": null, "b.md": "0".repeat(64)})),
        ];
        for (field, value) in good {
            let mut state = base(field, value.clone());
            assert!(turn_base(&mut state).is_some(), "{field}: {value}");
        }
        let bad = [
            ("turn", Value::Null),
            ("turn", json!(true)),
            ("turn", json!(1.5)),
            ("worktree", json!(1)),
            ("head", json!("--output=x")),
            ("docs", json!({"a.md": "x"})),
            ("docs", json!([])),
            ("stopped", json!(0)),
        ];
        for (field, value) in bad {
            let mut state = base(field, value.clone());
            assert!(turn_base(&mut state).is_none(), "{field}: {value}");
            assert_eq!(state, map(json!({"other": 1})), "{field}: {value}");
        }
    }

    #[test]
    fn hand_edited_entries_are_dropped() {
        let sha = "0".repeat(64);
        let state = map(json!({WRITTEN: {
            "/w/good.md": {"sha": sha, "worktree": "/w", "stop": "told", "x": 1},
            "/w/null.md": {"sha": sha, "worktree": "/w", "stop": null},
            "/w/a.md": {"sha": "x", "worktree": "/w"},
            "/w/b.md": {"sha": sha, "worktree": "/w", "stop": "odd"},
            "/w/c.md": {"sha": sha, "worktree": "/w", "reason": ["no"]},
            "/w/d.md": {"sha": sha},
            "/w/e.md": [],
            "": {"sha": sha, "worktree": "/w"},
            "w/f.md": {"sha": sha, "worktree": "/w"},
        }}));
        let kept: Vec<_> = written(&state).keys().cloned().collect();
        assert_eq!(kept, ["/w/good.md", "/w/null.md"]);
    }

    #[test]
    fn reminders_count_for_the_turn_named_next() {
        let mut state = State::new();
        let docs = |state: &mut State, now: Value| {
            let held = reminded(state, &now);
            serde_json::to_value(&*held).unwrap()
        };
        assert_eq!(
            docs(&mut state, json!("p1")),
            json!({"turn": "p1", "docs": []})
        );
        remind(reminded(&mut state, &json!("p1")), "/w/a.md");
        // A call naming no turn counts for p1, and its reminders also for the next.
        remind(reminded(&mut state, &Value::Null), "/w/b.md");
        let held = json!({"turn": "p1", "docs": ["/w/a.md", "/w/b.md"], "unnamed": ["/w/b.md"]});
        assert_eq!(state[REMINDED], held);
        assert_eq!(
            docs(&mut state, json!("p2")),
            json!({"turn": "p2", "docs": ["/w/b.md"]})
        );
        assert_eq!(
            docs(&mut state, json!("p2")),
            json!({"turn": "p2", "docs": ["/w/b.md"]})
        );
        // Older or odd shapes.
        let shapes = [
            (
                json!({"turn": "p1", "docs": ["/w/a.md"]}),
                json!("p1"),
                json!(["/w/a.md"]),
            ),
            (
                json!({"docs": ["/w/a.md"]}),
                json!("p1"),
                json!(["/w/a.md"]),
            ),
            (
                json!({"turn": "p1", "docs": ["/w/a.md"], "unnamed": {}}),
                json!("p2"),
                json!([]),
            ),
            (
                json!({"turn": true, "docs": ["/w/a.md"]}),
                json!(1),
                json!([]),
            ),
            (json!({"turn": "p1", "docs": {}}), json!("p1"), json!([])),
            (json!([]), Value::Null, json!([])),
        ];
        for (held, now, expected) in shapes {
            let mut state = map(json!({REMINDED: held.clone()}));
            assert_eq!(docs(&mut state, now)["docs"], expected, "{held}");
        }
    }

    #[test]
    fn what_could_not_be_checked_is_told_once_until_it_changes() {
        let mut state = map(json!({UNCHECKED: {"/w": "earlier", "/elsewhere": "other"}}));
        assert_eq!(
            tell_unchecked(&mut state, "/w", Some("earlier".into())),
            Vec::<String>::new()
        );
        assert_eq!(
            tell_unchecked(&mut state, "/w", Some("new".into())),
            ["new"]
        );
        assert!(tell_unchecked(&mut state, "/w", None).is_empty());
        assert_eq!(state, map(json!({UNCHECKED: {"/elsewhere": "other"}})));
        tell_unchecked(&mut state, "/elsewhere", None);
        assert!(state.is_empty());
        let mut odd = map(json!({UNCHECKED: []}));
        assert_eq!(tell_unchecked(&mut odd, "/w", Some("m".into())), ["m"]);
        assert_eq!(odd, map(json!({UNCHECKED: {"/w": "m"}})));
    }

    #[test]
    fn writes_are_sorted_into_documents_and_set_files() {
        let dir = crate::base::testdir::TestDir::new();
        let root = realpath(dir.path()).unwrap();
        let store = join(&root, "store");
        std::fs::create_dir_all(join(&store, "translations/main")).unwrap();
        let paths = [
            "w/README.md",
            "w/docs/Guide.MD",
            "w/notes.txt",
            "store/translations/main/README-ja.md",
            "store/translations/.record.json",
            "elsewhere/x.md",
        ];
        let paths: Vec<String> = paths.iter().map(|path| join(&root, path)).collect();
        let (docs, sets) = written_paths(&paths, &join(&root, "w"), &store).unwrap();
        let docs: Vec<_> = docs.iter().map(|(rel, _)| rel.as_str()).collect();
        assert_eq!(docs, ["README.md", "docs/Guide.MD"]);
        assert_eq!(sets, [(paths[3].clone(), "main".to_owned())]);
    }
}

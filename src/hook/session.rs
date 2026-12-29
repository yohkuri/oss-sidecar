//! What hooks keep per session: `.state/sessions/<agent>-<session id>.json`
//! in the sidecar, Python's `session`.
//!
//! The caller checks that the sidecar ignores `.state/` first. Each update
//! takes an `flock` on the session's file and replaces it by one rename.
//! Neither `.state`, `sessions` nor the file may be a symlink, so nothing
//! lands outside the sidecar. A state that does not change is not written.
//! Each feature owns its keys; those this version does not know stay as they
//! are. See "Deadlines and failures" in docs/design.md.

use std::error::Error;
use std::fs::File;
use std::io::{self, Read};

use serde_json::{Map, Value};

use crate::agents::Agent;
use crate::base::json::loads_bytes;
use crate::base::posix_path;
use crate::connection::standing::{self, Standing, standing};
use crate::fsx::{self, Component, Dir, FileType, Mode, lock_exclusive};
use crate::git::{self, Git};
use crate::rt::Deadline;

/// The name of the sidecar's directory of what is private to this machine.
pub const STATE: &str = standing::STATE
    .item
    .split_at(standing::STATE.item.len() - 1)
    .0;
const SESSIONS: &str = "sessions";
const MAX_ID: usize = 128;
/// How often a name that a writer renames over is opened again.
const CREATE_TRIES: usize = 100;

/// What a session's file holds.
pub type State = Map<String, Value>;

/// The key of the notices held for the session's next call, which for
/// Antigravity may come within the turn.
pub const NEXT_CALL: &str = "soon";
/// The key of Stop's notices, held for the next turn.
pub const NEXT_TURN: &str = "pending";
/// How many notices each held list keeps, the newest.
const HELD_MAX: usize = 20;

/// Whether hooks may write in the `.state/` of the sidecar `store`: the
/// sidecar ignores it, does not track it, and has a directory there if
/// anything.
pub fn state_usable(git: &Git, store: &str) -> Result<bool, git::Error> {
    Ok(standing(git, store, standing::STATE)? == Standing::Ignored)
}

/// The name of the state file of `agent`'s session `session_id`, or None
/// for an id that is no plain name.
pub fn file_name(agent: Agent, session_id: Option<&Value>) -> Option<String> {
    let id = session_id?.as_str()?;
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let valid = !id.is_empty() && id.len() <= MAX_ID && id.bytes().all(plain);
    valid.then(|| format!("{}-{id}.json", agent.name()))
}

/// Keeps `messages` under `key` for a later call, the newest [`HELD_MAX`] of
/// those held. One that is held already moves to the end.
pub fn hold(state: &mut State, key: &str, messages: &[String]) {
    if messages.is_empty() {
        return;
    }
    let mut held = take(state, key);
    held.retain(|message| !messages.contains(message));
    held.extend_from_slice(messages);
    held.drain(..held.len().saturating_sub(HELD_MAX));
    state.insert(key.into(), held.into());
}

/// Takes the notices held under `key`.
pub fn take(state: &mut State, key: &str) -> Vec<String> {
    let held = state.remove(key).map(serde_json::from_value);
    held.and_then(|held| held.ok()).unwrap_or_default()
}

/// Remembers `notices` for the worktree under `key` and returns those that
/// were not there before.
pub fn fresh_notices(
    state: &mut State,
    key: &str,
    worktree: &str,
    notices: &[String],
) -> Vec<String> {
    let mut by_worktree = match state.remove(key) {
        Some(Value::Object(by_worktree)) => by_worktree,
        _ => Map::new(),
    };
    let previous = match by_worktree.get(worktree) {
        Some(Value::Array(told)) => told.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let fresh = notices
        .iter()
        .filter(|notice| !previous.contains(&notice.as_str()))
        .cloned()
        .collect();
    if notices.is_empty() {
        by_worktree.remove(worktree);
    } else {
        by_worktree.insert(worktree.to_owned(), notices.into());
    }
    if !by_worktree.is_empty() {
        state.insert(key.to_owned(), Value::Object(by_worktree));
    }
    fresh
}

/// Whether the state file `name` in the sidecar `store` remembers notices
/// under `key` for the worktree `worktree`, as [`fresh_notices`] keeps them.
pub fn remembered(store: &str, name: &str, key: &str, worktree: &str) -> bool {
    let state = peek(store, name);
    let told = state.as_ref().and_then(|state| state.get(key));
    told.and_then(Value::as_object)
        .is_some_and(|told| told.contains_key(worktree))
}

/// Changes the state file `name` in the sidecar `store` with `change`, and
/// saves it as the last step of the call, which the deadline does not cut
/// once begun ([`Deadline::commit`]). A file that is not a JSON object
/// starts over. Nothing is saved when `change` fails.
pub fn update<T>(
    deadline: &Deadline,
    store: &str,
    name: &str,
    change: impl FnOnce(&mut State) -> Result<T, Box<dyn Error>>,
) -> Result<T, Box<dyn Error>> {
    let name = Component::new(name).ok_or(io::Error::from(io::ErrorKind::InvalidFilename))?;
    let private = Some(Mode::from_raw_mode(0o700));
    let dir = Dir::open_under(
        store,
        &[Component::of(STATE), Component::of(SESSIONS)],
        private,
    )?;
    let file = lock(&dir, name)?;
    let before = read(&file)?;
    let mut state = before.clone();
    let result = change(&mut state)?;
    if state == before {
        deadline.commit(|| Ok(()))??;
        return Ok(result);
    }
    let data = serde_json::to_vec(&Value::Object(state))?;
    let prepared = dir.prepare(&data, Some(Mode::from_raw_mode(0o600)))?;
    deadline.commit(|| prepared.rename_to(name))??;
    drop(file);
    Ok(result)
}

/// The state file `name` in the sidecar `store`, read without a lock for a
/// quick look; None when there is none or it cannot be read.
pub fn peek(store: &str, name: &str) -> Option<State> {
    let name = Component::new(name)?;
    let parts = [Component::of(STATE), Component::of(SESSIONS)];
    let file = Dir::open_under(store, &parts, None)
        .ok()?
        .read_nofollow(name)
        .ok()?;
    if fsx::fstat(&file).ok()?.kind() != FileType::RegularFile {
        return None;
    }
    read(&file).ok()
}

/// Whether the sidecar that the link `linked` names holds notices for the
/// next call of the session whose file is `name`. Reads the state file
/// only, before anything is checked: Antigravity asks before every model
/// call.
pub fn held_for_next_call(linked: &str, name: &str) -> bool {
    if !posix_path::isabs(linked) {
        return false;
    }
    let Ok(store) = posix_path::realpath(linked) else {
        return false;
    };
    peek(&store, name)
        .as_ref()
        .and_then(|state| state.get(NEXT_CALL))
        .and_then(Value::as_array)
        .is_some_and(|held| !held.is_empty())
}

/// Opens and locks the file `name`. A writer may have replaced it while
/// this one waited, so the lock counts only while the name still leads to
/// it.
fn lock(dir: &Dir, name: Component) -> io::Result<File> {
    let mut tries = 0;
    loop {
        let file = match dir.open_lockable(name, Mode::from_raw_mode(0o600)) {
            // macOS: creating the name can fail while a writer renames over
            // it. A directory removed meanwhile fails every time.
            Err(e) if e.kind() == io::ErrorKind::NotFound && tries + 1 < CREATE_TRIES => {
                tries += 1;
                continue;
            }
            opened => opened?,
        };
        let held = fsx::fstat(&file)?;
        if held.kind() != FileType::RegularFile {
            let name = name.as_str();
            return Err(io::Error::other(format!("{name} is not a regular file")));
        }
        lock_exclusive(&file)?;
        match dir.stat_nofollow(name) {
            Ok(now) if now.same_file(&held) => return Ok(file),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
}

/// The state the open file holds, empty when it is no JSON object.
fn read(mut file: &File) -> io::Result<State> {
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    Ok(match loads_bytes(&data) {
        Ok(Value::Object(state)) => state,
        _ => State::new(),
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, symlink};

    use serde_json::json;

    use super::*;
    use crate::base::testdir::TestDir;

    struct Fx {
        _dir: TestDir,
        store: String,
    }

    impl Fx {
        fn new() -> Fx {
            let dir = TestDir::new();
            let store = fs::canonicalize(dir.path()).unwrap();
            let store = store.to_str().unwrap().to_owned();
            Fx { _dir: dir, store }
        }

        fn path(&self) -> String {
            format!("{}/.state/sessions/claude-s1.json", self.store)
        }

        fn sessions(&self) -> String {
            format!("{}/.state/sessions", self.store)
        }

        fn update(&self, change: impl FnOnce(&mut State)) -> Result<(), Box<dyn Error>> {
            update(
                &Deadline::unarmed(),
                &self.store,
                "claude-s1.json",
                |state| {
                    change(state);
                    Ok(())
                },
            )
        }

        fn peek(&self) -> Option<State> {
            peek(&self.store, "claude-s1.json")
        }

        fn names(&self) -> Vec<String> {
            crate::base::testdir::names(&self.sessions())
        }

        /// Saves `{"x": 1}`.
        fn save_x(&self) {
            self.update(|state| {
                state.insert("x".into(), 1.into());
            })
            .unwrap();
        }
    }

    fn object(value: Value) -> State {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn a_round_trip_and_the_names_of_files() {
        let fx = Fx::new();
        fx.update(|state| {
            state.insert("x".into(), 1.into());
        })
        .unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(fx.path()).unwrap()).unwrap();
        assert_eq!(saved, json!({"x": 1}));
        assert_eq!(fx.peek(), Some(object(json!({"x": 1}))));
        assert_eq!(peek(&fx.store, "claude-s2.json"), None);
        assert_eq!(fx.names(), ["claude-s1.json"]);
        assert_eq!(
            file_name(Agent::Claude, Some(&json!("s1"))).as_deref(),
            Some("claude-s1.json")
        );
        let long = "x".repeat(MAX_ID + 1);
        for bad in [
            json!("../x"),
            json!(""),
            json!("a b"),
            json!(null),
            json!(3),
            json!(long),
        ] {
            assert_eq!(file_name(Agent::Claude, Some(&bad)), None, "{bad}");
        }
        assert_eq!(file_name(Agent::Claude, None), None);
        let ok = "x".repeat(MAX_ID);
        assert!(file_name(Agent::Codex, Some(&json!(ok))).is_some());
    }

    #[test]
    fn an_unchanged_state_is_not_written() {
        let fx = Fx::new();
        fx.save_x();
        let before = fs::metadata(fx.path()).unwrap().ino();
        fx.update(|_| {}).unwrap();
        assert_eq!(fs::metadata(fx.path()).unwrap().ino(), before);
    }

    #[test]
    fn a_file_that_is_no_object_starts_over() {
        let fx = Fx::new();
        fs::create_dir_all(fx.sessions()).unwrap();
        for content in [&b"[1]"[..], b"not json"] {
            fs::write(fx.path(), content).unwrap();
            fx.update(|state| assert!(state.is_empty())).unwrap();
        }
    }

    #[test]
    fn a_failed_change_saves_nothing() {
        let fx = Fx::new();
        let failed = update(&Deadline::unarmed(), &fx.store, "claude-s1.json", |state| {
            state.insert("x".into(), 1.into());
            Err::<(), _>("boom".into())
        });
        assert_eq!(failed.unwrap_err().to_string(), "boom");
        assert_eq!(fx.peek(), Some(State::new()));
        assert_eq!(fx.names(), ["claude-s1.json"]);
    }

    #[test]
    fn a_passed_deadline_saves_nothing() {
        let fx = Fx::new();
        let failed = update(&Deadline::passed(), &fx.store, "claude-s1.json", |state| {
            state.insert("x".into(), 1.into());
            Ok(())
        });
        assert!(failed.unwrap_err().is::<crate::rt::Expired>());
        assert_eq!(fx.peek(), Some(State::new()));
        assert_eq!(fx.names(), ["claude-s1.json"]);
    }

    #[test]
    fn symlinks_are_not_followed() {
        let fx = Fx::new();
        let outside = format!("{}/outside.json", fx.store);
        fs::write(&outside, "{}").unwrap();
        fs::create_dir_all(fx.sessions()).unwrap();
        symlink(&outside, fx.path()).unwrap();
        assert!(fx.update(|_| {}).is_err());
        assert_eq!(fx.peek(), None);
        fs::remove_file(fx.path()).unwrap();
        fs::remove_dir(fx.sessions()).unwrap();
        symlink(&fx.store, fx.sessions()).unwrap();
        assert!(fx.update(|_| {}).is_err());
        assert_eq!(fs::read_to_string(outside).unwrap(), "{}");
    }

    #[test]
    fn concurrent_updates_lose_nothing() {
        let fx = Fx::new();
        std::thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    for _ in 0..20 {
                        fx.update(|state| {
                            let n = state.get("n").and_then(Value::as_u64).unwrap_or(0);
                            state.insert("n".into(), (n + 1).into());
                        })
                        .unwrap();
                    }
                });
            }
        });
        assert_eq!(fx.peek(), Some(object(json!({"n": 120}))));
    }

    #[test]
    fn a_removed_directory_fails_rather_than_spins() {
        let fx = Fx::new();
        fs::create_dir_all(fx.sessions()).unwrap();
        let dir = Dir::open(&fx.sessions()).unwrap();
        fs::remove_dir(fx.sessions()).unwrap();
        let failed = lock(&dir, Component::of("claude-s1.json")).unwrap_err();
        assert_eq!(failed.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn unknown_keys_stay() {
        let fx = Fx::new();
        fs::create_dir_all(fx.sessions()).unwrap();
        fs::write(fx.path(), r#"{"later": {"a": [1, 2]}, "x": 1}"#).unwrap();
        fx.update(|state| {
            state.insert("x".into(), 2.into());
        })
        .unwrap();
        assert_eq!(
            fx.peek(),
            Some(object(json!({"later": {"a": [1, 2]}, "x": 2})))
        );
    }

    #[test]
    fn fresh_notices_are_those_not_told_for_the_worktree() {
        let mut state = State::new();
        let told = |notices: &[&str]| notices.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(
            fresh_notices(&mut state, "k", "/w", &told(&["a", "b"])),
            told(&["a", "b"])
        );
        assert_eq!(
            fresh_notices(&mut state, "k", "/w", &told(&["b", "c"])),
            told(&["c"])
        );
        assert_eq!(
            fresh_notices(&mut state, "k", "/v", &told(&["b"])),
            told(&["b"])
        );
        assert_eq!(state["k"], json!({"/w": ["b", "c"], "/v": ["b"]}));
        assert!(fresh_notices(&mut state, "k", "/w", &[]).is_empty());
        assert!(fresh_notices(&mut state, "k", "/v", &[]).is_empty());
        assert!(!state.contains_key("k"));
        state.insert("k".into(), json!("not an object"));
        assert_eq!(
            fresh_notices(&mut state, "k", "/w", &told(&["a"])),
            told(&["a"])
        );
    }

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
        // One that is held already moves to the end, and pushes none out.
        hold(&mut state, NEXT_TURN, &["m10".to_owned()]);
        assert_eq!(state[NEXT_TURN][0], "m6");
        assert_eq!(state[NEXT_TURN][4], "m11");
        assert_eq!(state[NEXT_TURN][HELD_MAX - 1], "m10");
        assert_eq!(take(&mut state, NEXT_TURN).len(), HELD_MAX);
        assert!(state.is_empty());
    }
}

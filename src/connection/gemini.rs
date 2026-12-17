//! `GEMINI.md`, a symlink to the sidecar's `config.md` at the worktree's
//! root, through which Antigravity reads it. Here is only what is there and
//! whose it is.

use std::fs;
use std::io;

use super::standing::Standing;
use crate::base::posix_path::join;
use crate::fsx::{FileType, path_kind};
use crate::ownership::{Entry, is_pending};

/// Where the symlink is, in the worktree; the record lists it so too.
pub const PATH: &str = "GEMINI.md";

/// Where the symlink points: a file in the sidecar's root.
pub const CONFIG_MD: &str = "config.md";

/// What is at the path, in the order it is decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// The project's.
    Tracked,
    /// Git would show what the tool writes there.
    Shown,
    Absent,
    /// The tool's, and as it should be.
    Ours,
    /// The tool's, but pointing at `current`, as before the sidecar moved.
    Stale {
        current: String,
    },
    /// What the tool would write, but made by someone else.
    Used,
    Foreign,
}

/// Where the tool's symlink points for the sidecar at `store`.
pub fn target(store: &str) -> String {
    join(store, CONFIG_MD)
}

/// What is there in the worktree at `top`, for the sidecar at `store`.
/// `item` is what the worktree's record says of [`PATH`].
pub fn inspect(
    top: &str,
    standing: Standing,
    item: Option<&Entry>,
    store: &str,
) -> io::Result<State> {
    match standing {
        Standing::Tracked => return Ok(State::Tracked),
        Standing::Shown | Standing::Blocked => return Ok(State::Shown),
        Standing::Ignored => {}
    }
    let path = join(top, PATH);
    match path_kind(&path)? {
        None => return Ok(State::Absent),
        Some(FileType::Symlink) => {}
        Some(_) => return Ok(State::Foreign),
    }
    let current = fs::read_link(&path)?;
    let Some(current) = current.to_str() else {
        return Ok(State::Foreign);
    };
    let want = target(store);
    let ours = item.is_some_and(|item| owns(item, current));
    Ok(match (current == want, ours) {
        (true, true) => State::Ours,
        (true, false) => State::Used,
        (false, true) => State::Stale {
            current: current.to_owned(),
        },
        (false, false) => State::Foreign,
    })
}

/// Whether a symlink to `current` is the one `item` records. A record that a
/// `link` left pending, cut off before it was done, also takes what it was
/// about to replace.
fn owns(item: &Entry, current: &str) -> bool {
    let names = |key: &str| item.get(key).and_then(|value| value.as_str()) == Some(current);
    names("target") || is_pending(item) && names("previous")
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::base::testdir::TestDir;

    const STORE: &str = "/s";
    const WANT: &str = "/s/config.md";

    fn item(state: &str, target: &str) -> Entry {
        let item = serde_json::json!({"path": PATH, "state": state, "target": target});
        item.as_object().unwrap().clone()
    }

    /// The state with a symlink to `current` there, if any.
    fn found(current: Option<&str>, item: Option<Entry>) -> State {
        let dir = TestDir::new();
        if let Some(current) = current {
            symlink(current, dir.at(PATH)).unwrap();
        }
        inspect(dir.path(), Standing::Ignored, item.as_ref(), STORE).unwrap()
    }

    #[test]
    fn nothing_is_looked_at_where_the_tool_may_not_write() {
        let dir = TestDir::new();
        symlink(WANT, dir.at(PATH)).unwrap();
        for (standing, state) in [
            (Standing::Tracked, State::Tracked),
            (Standing::Shown, State::Shown),
        ] {
            let item = item("done", WANT);
            let found = inspect(dir.path(), standing, Some(&item), STORE);
            assert_eq!(found.unwrap(), state);
        }
    }

    #[test]
    fn a_symlink_is_the_tools_when_the_record_names_its_target() {
        let stale = State::Stale {
            current: "/old".to_owned(),
        };
        assert_eq!(found(Some(WANT), Some(item("done", WANT))), State::Ours);
        assert_eq!(found(Some("/old"), Some(item("done", "/old"))), stale);
        assert_eq!(found(Some(WANT), None), State::Used);
        assert_eq!(found(Some(WANT), Some(item("done", "/old"))), State::Used);
        assert_eq!(found(Some("/mine"), None), State::Foreign);
        assert_eq!(
            found(Some("/mine"), Some(item("done", WANT))),
            State::Foreign
        );
        assert_eq!(found(None, Some(item("done", WANT))), State::Absent);
    }

    #[test]
    fn a_pending_record_takes_what_the_cut_off_call_may_have_left() {
        let mut replacing = item("pending", "/new");
        replacing.insert("previous".to_owned(), "/old".into());
        let left = |current| found(Some(current), Some(replacing.clone()));
        // The record names no such target, so the user made it.
        assert_eq!(left(WANT), State::Used);
        for current in ["/new", "/old"] {
            let current_ = current.to_owned();
            assert_eq!(left(current), State::Stale { current: current_ });
        }
        assert_eq!(left("/mine"), State::Foreign);
        assert_eq!(found(Some(WANT), Some(item("pending", WANT))), State::Ours);
        // Once it is done, what it replaced is no longer the tool's.
        replacing.insert("state".to_owned(), "done".into());
        assert_eq!(found(Some("/old"), Some(replacing)), State::Foreign);
    }

    #[test]
    fn a_file_is_never_the_tools() {
        let dir = TestDir::new();
        fs::write(dir.at(PATH), "mine\n").unwrap();
        let item = item("pending", WANT);
        let found = inspect(dir.path(), Standing::Ignored, Some(&item), STORE);
        assert_eq!(found.unwrap(), State::Foreign);
    }
}

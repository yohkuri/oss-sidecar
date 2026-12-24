//! `GEMINI.md`, a symlink to the sidecar's `config.md` at the worktree's
//! root, through which Antigravity reads it.

use std::fs;
use std::io;
use std::os::unix::fs::symlink;

use super::{Error, not_made};
use crate::base::posix_path::join;
use crate::fsx::{FileType, path_kind};
use crate::ownership::{Entry, Records, entry, is_pending, text};

/// Where the symlink is, in the worktree; the record lists it so too.
pub const PATH: &str = "GEMINI.md";

/// Where the symlink points: a file in the sidecar's root.
pub const CONFIG_MD: &str = "config.md";

/// The most of a rule file that Antigravity reads (docs bundled with
/// Antigravity 1.5.18).
pub const RULE_LIMIT: u64 = 24_000;

/// What is at the path, whatever Git makes of it: whether the tool may write
/// there is its [`Standing`](super::standing::Standing).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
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

impl State {
    /// Whether a symlink into the sidecar is there, as the tool makes it.
    pub fn leads_to_sidecar(&self) -> bool {
        matches!(self, State::Ours | State::Stale { .. } | State::Used)
    }

    /// Where the tool's symlink points, for the sidecar at `store`; None
    /// when what is there is not the tool's.
    pub fn ours(self, store: &str) -> Option<String> {
        match self {
            State::Ours => Some(target(store)),
            State::Stale { current } => Some(current),
            State::Absent | State::Used | State::Foreign => None,
        }
    }
}

/// Where the tool's symlink points for the sidecar at `store`.
pub fn target(store: &str) -> String {
    join(store, CONFIG_MD)
}

/// What is wrong with a `config.md` of `size` bytes, which messages call
/// `shown`, or None.
pub fn size_problem(shown: &str, size: u64) -> Option<String> {
    (size > RULE_LIMIT).then(|| {
        format!(
            "{shown}: {size} bytes; Antigravity reads a rule file only up to {RULE_LIMIT} bytes"
        )
    })
}

/// What is there in the worktree at `top`, for the sidecar at `store`.
/// `item` is what the worktree's record says of [`PATH`].
pub fn inspect(top: &str, item: Option<&Entry>, store: &str) -> io::Result<State> {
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
    let names = |key: &str| text(item, key) == Some(current);
    names("target") || is_pending(item) && names("previous")
}

/// What the record says of the tool's symlink for the sidecar at `store`.
pub fn done(store: &str) -> Entry {
    recorded(store, "done")
}

fn recorded(store: &str, state: &str) -> Entry {
    entry([
        ("kind", "symlink".into()),
        ("target", target(store).into()),
        ("state", state.into()),
    ])
}

/// Makes the symlink in the worktree at `top`, with the Git directory
/// `git_dir`, where [`inspect`] found nothing or, with `stale`, the tool's
/// symlink to that. The caller has asked Git about the path just before.
///
/// The record says what is about to be done first, so that a call cut off
/// midway leaves nothing that is not known as the tool's.
pub fn write(
    top: &str,
    git_dir: &str,
    store: &str,
    stale: Option<&str>,
    records: &mut Records,
) -> Result<(), Error> {
    let path = join(top, PATH);
    let before = records.worktree(git_dir).item(PATH).cloned();
    let mut pending = recorded(store, "pending");
    if let Some(stale) = stale {
        pending.insert("previous".to_owned(), stale.into());
    }
    records.change_worktree(git_dir, |record| record.put_item(PATH, pending))?;
    let made = match stale {
        Some(stale) => remove(&path, stale),
        None => Ok(()),
    };
    let made = made.and_then(|()| symlink(target(store), &path).map_err(not_made));
    let after = match made {
        Ok(()) => Some(done(store)),
        // Unless it is still there, the record lets go of the old one.
        Err(_) => before.filter(|item| {
            let left = inspect(top, Some(item), store);
            !matches!(left, Ok(State::Absent | State::Used | State::Foreign))
        }),
    };
    records.change_worktree(git_dir, |record| match after {
        Some(item) => record.put_item(PATH, item),
        None => record.drop_item(PATH),
    })?;
    Ok(made?)
}

/// Removes the symlink at `path` if it still leads to `current`.
pub fn remove(path: &str, current: &str) -> io::Result<()> {
    match fs::read_link(path) {
        Ok(target) if target.to_str() == Some(current) => fs::remove_file(path),
        // No symlink at all.
        Err(e) if e.kind() != io::ErrorKind::InvalidInput => Err(e),
        Ok(_) | Err(_) => Err(io::Error::other(
            "changed just now; left alone, so try again",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::testdir::{TestDir, names};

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
        inspect(dir.path(), item.as_ref(), STORE).unwrap()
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

    /// A worktree that is its own Git directory, for a record with `item`.
    fn worktree(item: Option<Entry>) -> (TestDir, Records) {
        let dir = TestDir::new();
        let mut records = Records::load(dir.path(), [dir.path()]).unwrap();
        if let Some(item) = item {
            let put = |record: &mut crate::ownership::Record| record.put_item(PATH, item);
            records.change_common(put).unwrap();
        }
        (dir, records)
    }

    fn link(dir: &TestDir) -> String {
        let target = fs::read_link(dir.at(PATH)).unwrap();
        target.to_str().unwrap().to_owned()
    }

    #[test]
    fn the_symlink_is_made_or_replaced_and_recorded() {
        let (dir, mut records) = worktree(None);
        write(dir.path(), dir.path(), "/old", None, &mut records).unwrap();
        assert_eq!(link(&dir), "/old/config.md");
        let stale = Some("/old/config.md");
        write(dir.path(), dir.path(), STORE, stale, &mut records).unwrap();
        assert_eq!(link(&dir), WANT);
        assert_eq!(names(dir.path()), [PATH, "oss-sidecar"]);
        let item = records.common().item(PATH);
        assert_eq!(item, Some(&item_done(WANT)));
        let found = inspect(dir.path(), item, STORE);
        assert_eq!(found.unwrap(), State::Ours);
    }

    fn item_done(target: &str) -> Entry {
        let mut item = item("done", target);
        item.insert("kind".to_owned(), "symlink".into());
        item
    }

    #[test]
    fn what_someone_made_meanwhile_stays_and_is_not_recorded() {
        for old in [None, Some(item_done("/old"))] {
            let (dir, mut records) = worktree(old);
            fs::write(dir.at(PATH), "mine").unwrap();
            let failed = write(dir.path(), dir.path(), STORE, None, &mut records);
            let Err(Error::Item(e)) = failed else {
                panic!("{failed:?}");
            };
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read(dir.at(PATH)).unwrap(), b"mine");
            assert_eq!(records.common().item(PATH), None);
        }
    }

    #[test]
    fn a_symlink_pointed_elsewhere_meanwhile_stays() {
        let (dir, mut records) = worktree(Some(item_done("/old")));
        symlink("/mine", dir.at(PATH)).unwrap();
        let stale = Some("/old");
        assert!(write(dir.path(), dir.path(), STORE, stale, &mut records).is_err());
        assert_eq!(link(&dir), "/mine");
        assert_eq!(records.common().item(PATH), None);
    }

    #[test]
    fn a_file_is_never_the_tools() {
        let dir = TestDir::new();
        fs::write(dir.at(PATH), "mine\n").unwrap();
        let item = item("pending", WANT);
        let found = inspect(dir.path(), Some(&item), STORE);
        assert_eq!(found.unwrap(), State::Foreign);
    }
}

//! `.codex/` at the worktree's root, which holds only the `config.toml` that
//! lets Codex write to the sidecar. Codex loads everything in that
//! directory, so the tool owns it whole or not at all. See "Keeping
//! `.codex/` the tool's own" in docs/design.md.

use std::fs;
use std::io;
use std::path::Path;

use super::aside::Aside;
use super::{Error, changed_just_now, not_made};
use crate::base::digest::sha256;
use crate::base::json::Value;
use crate::base::posix_path::join;
use crate::fsx::{Component, Dir, FileType, Found, path_kind, read_regular};
use crate::git::Git;
use crate::ownership::{Codex, Fingerprint, Records};

/// The directory in the worktree, as Git is asked about it.
pub const PATH: &str = ".codex/";
/// The directory's name.
pub const NAME: &str = ".codex";
pub const CONFIG: Component = Component::of("config.toml");
/// The file in the worktree, as Git is asked about it.
pub const CONFIG_PATH: &str = ".codex/config.toml";

/// What is at the path, whatever Git makes of it: whether the tool may write
/// there is its [`Standing`](super::standing::Standing).
#[derive(Debug)]
pub enum State {
    Absent,
    /// The directory that the tool made, or one in its place with the
    /// `config.toml` that it wrote.
    Ours(Ours),
    /// Exactly what the tool would make, but made by someone else.
    Used,
    Foreign,
}

/// What the tool's `config.toml` is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Config {
    /// As the tool writes it now.
    Current,
    Missing,
    /// As the tool wrote it before, such as for a sidecar that moved.
    Stale,
    /// What someone else wrote, or no regular file.
    Changed,
}

impl Config {
    /// Whether the file is there as the tool wrote it, now or before.
    pub fn is_written(self) -> bool {
        matches!(self, Config::Current | Config::Stale)
    }
}

/// The tool's `.codex/`, held open: what is asked of it stays about the
/// directory that was found to be the tool's, whatever the path leads to by
/// then. Each call looks again.
#[derive(Debug)]
pub struct Ours {
    dir: Dir,
    want: String,
    /// The digest of what the tool wrote before.
    recorded: Option<String>,
}

impl Ours {
    /// The names in the directory other than that of `config.toml`, in
    /// order.
    pub fn extra(&self) -> io::Result<Vec<String>> {
        let mut names = self.dir.names()?;
        names.retain(|name| name != CONFIG.as_str());
        Ok(names)
    }

    pub fn config(&self) -> io::Result<Config> {
        Ok(match self.dir.read(CONFIG)? {
            Found::Missing => Config::Missing,
            Found::File(data) if data == self.want.as_bytes() => Config::Current,
            Found::File(data) if self.recorded == Some(sha256(&data)) => Config::Stale,
            Found::File(_) | Found::Other => Config::Changed,
        })
    }

    /// Whether the directory is a Git repository of its own by now, which would
    /// come apart without what is in it, and which may track the file.
    fn apart(&self) -> io::Result<bool> {
        // By its name, which may be in another case.
        self.dir.has(Component::of(".git"))
    }

    fn still_whole(&self) -> io::Result<()> {
        match self.apart()? {
            true => Err(io::Error::other("became a Git repository of its own")),
            false => Ok(()),
        }
    }

    /// Moves `name` out of the directory, into the sidecar at `store`, and
    /// returns its new path.
    pub fn move_aside(&self, git: &Git, store: &str, name: &str) -> io::Result<String> {
        let name = Component::new(name).ok_or(io::ErrorKind::InvalidFilename)?;
        let aside = Aside::open(git, store)?;
        // Last, since that asks Git.
        self.still_whole()?;
        aside.take(&self.dir, name)
    }

    /// Removes `config.toml`, if it is still as the tool wrote it.
    pub fn remove_config(&self) -> io::Result<()> {
        self.still_whole()?;
        match self.config()?.is_written() {
            true => self.dir.unlink(CONFIG),
            false => Err(changed_just_now()),
        }
    }

    /// Writes `config.toml` where there is none, or one that the tool wrote
    /// before. Any other stays, also one made just now.
    pub fn write(&self) -> io::Result<()> {
        self.still_whole()?;
        match self.config()? {
            Config::Current => return Ok(()),
            Config::Missing => {}
            Config::Stale => self.dir.unlink(CONFIG)?,
            Config::Changed => return Err(not_made(io::ErrorKind::AlreadyExists.into())),
        }
        self.dir
            .create(CONFIG, self.want.as_bytes())
            .map_err(not_made)
    }

    /// Records the directory as the tool's, with the `config.toml` that it
    /// writes there now, in the record of the worktree with `git_dir`.
    pub fn record_done(&self, git_dir: &str, records: &mut Records) -> Result<(), Error> {
        let done = Codex {
            directory: Some(Fingerprint::of(&self.dir)?),
            sha256: Some(sha256(self.want.as_bytes())),
        };
        records.change_worktree(git_dir, |record| record.codex = Some(done))?;
        Ok(())
    }
}

/// Makes the directory with its `config.toml` in the worktree at `top`, with
/// the Git directory `git_dir`, where [`inspect`] found nothing. The caller
/// has asked Git about the path just before.
///
/// The record says what is about to be made first, and which directory it is
/// as soon as it is there, so that a call cut off midway leaves nothing that
/// is not known as the tool's, a part of the file included. It has no digest
/// until the file is there, so that a hook completes it only where Claude
/// Code may not edit it (see "Worktree self-repair" in docs/design.md).
pub fn create(top: &str, git_dir: &str, store: &str, records: &mut Records) -> Result<(), Error> {
    let path = join(top, NAME);
    records.change_worktree(git_dir, |record| record.codex = Some(Codex::default()))?;
    if let Err(e) = fs::create_dir(&path) {
        records.change_worktree(git_dir, |record| record.codex = None)?;
        return Err(not_made(e).into());
    }
    let made = Ours {
        dir: Dir::open(&path)?,
        want: config(store),
        recorded: None,
    };
    let found = Codex {
        directory: Some(Fingerprint::of(&made.dir)?),
        sha256: None,
    };
    records.change_worktree(git_dir, |record| record.codex = Some(found))?;
    made.write()?;
    made.record_done(git_dir, records)
}

/// The tool's `config.toml` for the sidecar at `store`. [`is_config`] compares
/// a file with it byte for byte.
pub fn config(store: &str) -> String {
    // A JSON string is a valid TOML basic string.
    let root = Value::from(store);
    format!("[sandbox_workspace_write]\nwritable_roots = [{root}]\n")
}

/// Whether the `config.toml` in the worktree at `top` is what the tool writes
/// for the sidecar at `store`, whoever made it.
pub fn is_config(top: &str, store: &str) -> io::Result<bool> {
    let found = read_regular(top, CONFIG_PATH)?;
    Ok(matches!(found, Found::File(data) if data == config(store).as_bytes()))
}

/// What is there in the worktree at `top`, for the sidecar at `store`.
/// `item` is what the worktree's record says of it.
///
/// A directory that cannot be read is an error, which says nothing about
/// whose it is.
pub fn inspect(top: &str, item: Option<&Codex>, store: &str) -> io::Result<State> {
    let path = join(top, NAME);
    match path_kind(&path)? {
        None => return Ok(State::Absent),
        Some(FileType::Directory) => {}
        Some(_) => return Ok(State::Foreign),
    }
    let found = Ours {
        dir: Dir::open(&path)?,
        want: config(store),
        recorded: item.and_then(|item| item.sha256.clone()),
    };
    if found.apart()? {
        if item.is_some() {
            // Its record goes with this, so not while the file may still hold
            // the sidecar's path unseen.
            found.config()?;
        }
        return Ok(State::Foreign);
    }
    let names = found.dir.names()?;
    let Some(item) = item else {
        // Of a directory that no record lists, only one with nothing else
        // counts.
        let used = names == [CONFIG.as_str()] && found.config()? == Config::Current;
        return Ok(if used { State::Used } else { State::Foreign });
    };
    let ours = match (found.config()?.is_written(), &item.directory) {
        // Also in another directory, as where the checkout was copied.
        (true, _) => true,
        // Cut off before it recorded which directory it is, and so before it
        // wrote anything there.
        (false, None) => names.is_empty(),
        (false, Some(directory)) => Fingerprint::of(&found.dir)? == *directory,
    };
    Ok(if ours {
        State::Ours(found)
    } else {
        State::Foreign
    })
}

/// What in the worktree at `top` may lead to the sidecar: the `config.toml`, or
/// `.codex` itself where that is a symlink.
pub fn place(top: &str) -> &'static str {
    match Path::new(&join(top, NAME)).is_symlink() {
        true => NAME,
        false => CONFIG_PATH,
    }
}

/// Whether the `.codex/` in the worktree at `top` holds a `config.toml`,
/// whoever made it, or may: also where it cannot be looked at.
pub fn has_config(top: &str) -> bool {
    !matches!(path_kind(&join(top, CONFIG_PATH)), Ok(None))
}

/// Whether the tool's `.codex/` in the worktree at `top`, which `item`
/// records, holds anything but what the tool last wrote there, or, given the
/// sidecar `store` that the link names, what it would write for that one.
/// Starts no Git, so that it can be asked after every tool call.
pub fn drifted(top: &str, item: &Codex, store: Option<&str>) -> bool {
    let (Some(directory), Some(recorded)) = (&item.directory, &item.sha256) else {
        return true; // cut off before it was done
    };
    if store.is_some_and(|store| *recorded != sha256(config(store).as_bytes())) {
        return true; // written for another sidecar, as by a relink cut off
    }
    let held = || -> io::Result<bool> {
        let dir = Dir::open(&join(top, NAME))?;
        if Fingerprint::of(&dir)? != *directory || dir.names()? != [CONFIG.as_str()] {
            return Ok(false);
        }
        let found = dir.read(CONFIG)?;
        Ok(matches!(found, Found::File(data) if sha256(&data) == *recorded))
    };
    !held().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::base::testdir::{TestDir, names};

    const STORE: &str = "/s";
    const OLD: &str = "/old";

    /// A worktree whose `.codex/config.toml` is `content`, if any.
    fn holding(content: Option<&str>) -> TestDir {
        let dir = TestDir::new();
        fs::create_dir(dir.at(NAME)).unwrap();
        if let Some(content) = content {
            fs::write(dir.at(".codex/config.toml"), content).unwrap();
        }
        dir
    }

    /// What the record says of the `.codex/` that is there now, once its
    /// file was written as `content`.
    fn recorded(dir: &TestDir, content: Option<&str>) -> Codex {
        let there = Dir::open(&dir.at(NAME)).unwrap();
        Codex {
            directory: Some(Fingerprint::of(&there).unwrap()),
            sha256: content.map(|content| sha256(content.as_bytes())),
        }
    }

    /// As recorded before anything is made.
    const PLANNED: Codex = Codex {
        directory: None,
        sha256: None,
    };

    fn look(dir: &TestDir, item: Option<&Codex>) -> State {
        inspect(dir.path(), item, STORE).unwrap()
    }

    fn ours(dir: &TestDir, item: &Codex) -> Ours {
        match look(dir, Some(item)) {
            State::Ours(ours) => ours,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_config_names_the_sidecar_as_toml() {
        for store in ["/s", "/a \"b\"\\c", "/d\u{e9}\t"] {
            let table = crate::base::toml::parse(&config(store)).unwrap();
            let roots = &table["sandbox_workspace_write"]["writable_roots"];
            assert_eq!(roots.as_array().unwrap()[0].as_str(), Some(store));
        }
        // The bytes in the clones that are linked already.
        assert_eq!(
            config("/a \"b\"/d\u{e9}"),
            "[sandbox_workspace_write]\nwritable_roots = [\"/a \\\"b\\\"/d\u{e9}\"]\n"
        );
    }

    #[test]
    fn what_is_no_directory_is_not_gone_through() {
        let dir = TestDir::new();
        let elsewhere = holding(None);
        assert!(matches!(look(&dir, Some(&PLANNED)), State::Absent));
        symlink(elsewhere.at(NAME), dir.at(NAME)).unwrap();
        assert!(matches!(look(&dir, Some(&PLANNED)), State::Foreign));
        fs::remove_file(dir.at(NAME)).unwrap();
        fs::write(dir.at(NAME), "").unwrap();
        assert!(matches!(look(&dir, None), State::Foreign));
    }

    #[test]
    fn without_a_record_it_is_not_the_tools() {
        let dir = holding(Some(&config(STORE)));
        assert!(matches!(look(&dir, None), State::Used));
        fs::write(dir.at(".codex/extra"), "").unwrap();
        assert!(matches!(look(&dir, None), State::Foreign));
        for content in [None, Some("model = 'x'\n"), Some(&config(OLD))] {
            let dir = holding(content);
            assert!(matches!(look(&dir, None), State::Foreign));
        }
    }

    #[test]
    fn a_directory_in_place_of_the_recorded_one_is_the_tools_by_its_file_alone() {
        let dir = holding(Some(&config(STORE)));
        let mut item = recorded(&dir, Some(&config(STORE)));
        fs::rename(dir.at(NAME), dir.at("aside")).unwrap();
        fs::create_dir(dir.at(NAME)).unwrap();
        assert!(matches!(look(&dir, Some(&item)), State::Foreign));
        // As where the checkout was copied, also before the sidecar moved.
        for content in [config(STORE), config(OLD)] {
            fs::write(dir.at(CONFIG_PATH), &content).unwrap();
            item.sha256 = Some(sha256(content.as_bytes()));
            ours(&dir, &item);
        }
        fs::write(dir.at(".codex/extra"), "").unwrap();
        assert_eq!(ours(&dir, &item).extra().unwrap(), ["extra"]);
    }

    #[test]
    fn a_directory_that_cannot_be_read_is_an_error() {
        if rustix::process::getuid().is_root() {
            return; // Root reads it all the same.
        }
        let dir = holding(Some(&config(STORE)));
        let item = recorded(&dir, Some(&config(STORE)));
        fs::set_permissions(dir.at(NAME), fs::Permissions::from_mode(0o000)).unwrap();
        let found = inspect(dir.path(), Some(&item), STORE);
        fs::set_permissions(dir.at(NAME), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(found.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn the_recorded_directory_tells_what_became_of_its_files() {
        let now = config(STORE);
        let dir = holding(Some(&now));
        let item = recorded(&dir, Some(&now));
        let path = dir.at(".codex/config.toml");
        let found = ours(&dir, &item);
        assert_eq!(found.config().unwrap(), Config::Current);
        assert!(found.extra().unwrap().is_empty());

        fs::write(&path, config(OLD)).unwrap();
        assert_eq!(found.config().unwrap(), Config::Changed);
        let before = ours(&dir, &recorded(&dir, Some(&config(OLD))));
        assert_eq!(before.config().unwrap(), Config::Stale);

        fs::write(&path, now.clone() + "x").unwrap();
        assert_eq!(found.config().unwrap(), Config::Changed);
        fs::remove_file(&path).unwrap();
        assert_eq!(found.config().unwrap(), Config::Missing);
        // With the right content elsewhere, still not the tool's file.
        fs::write(dir.at("real"), &now).unwrap();
        symlink(dir.at("real"), &path).unwrap();
        assert_eq!(found.config().unwrap(), Config::Changed);

        fs::create_dir(dir.at(".codex/rules")).unwrap();
        fs::write(dir.at(".codex/a.toml"), "").unwrap();
        assert_eq!(found.extra().unwrap(), ["a.toml", "rules"]);
    }

    #[test]
    fn the_directory_is_made_with_its_file_and_recorded() {
        let dir = TestDir::new();
        let mut records = Records::load(dir.path(), [dir.path()]).unwrap();
        create(dir.path(), dir.path(), STORE, &mut records).unwrap();
        assert_eq!(names(&dir.at(NAME)), [CONFIG.as_str()]);
        let item = records.common().codex.clone().unwrap();
        assert_eq!(item, recorded(&dir, Some(&config(STORE))));
        assert_eq!(ours(&dir, &item).config().unwrap(), Config::Current);
    }

    #[test]
    fn a_directory_someone_made_meanwhile_stays_and_is_not_recorded() {
        let dir = holding(None);
        let mut records = Records::load(dir.path(), [dir.path()]).unwrap();
        let failed = create(dir.path(), dir.path(), STORE, &mut records);
        assert!(matches!(failed, Err(Error::Item(_))), "{failed:?}");
        assert!(names(&dir.at(NAME)).is_empty());
        assert_eq!(records.common().codex, None);
    }

    #[test]
    fn only_what_the_tool_wrote_is_written_over() {
        let dir = holding(Some(&config(OLD)));
        let path = dir.at(CONFIG_PATH);
        let item = recorded(&dir, Some(&config(OLD)));
        let found = ours(&dir, &item);
        found.write().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), config(STORE));
        fs::write(&path, "mine").unwrap();
        assert!(found.write().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"mine");
        fs::remove_file(&path).unwrap();
        symlink(dir.at("elsewhere"), &path).unwrap();
        assert!(found.write().is_err());
        assert_eq!(names(dir.path()), [NAME]);
        // What the path leads to by now is not written to either.
        fs::remove_file(&path).unwrap();
        fs::rename(dir.at(NAME), dir.at("aside")).unwrap();
        fs::create_dir(dir.at(NAME)).unwrap();
        found.write().unwrap();
        assert!(names(&dir.at(NAME)).is_empty());
        assert_eq!(names(&dir.at("aside")), [CONFIG.as_str()]);
    }

    #[test]
    fn a_planned_one_takes_only_what_the_cut_off_call_may_have_left() {
        let empty = holding(None);
        let before = ours(&empty, &PLANNED);
        assert_eq!(before.config().unwrap(), Config::Missing);
        fs::write(empty.at(".codex/mine"), "").unwrap();
        let found = look(&empty, Some(&PLANNED));
        assert!(matches!(found, State::Foreign));
    }

    #[test]
    fn a_recorded_directory_may_hold_a_file_written_in_part() {
        let part = holding(Some("[sandbox_wo"));
        assert!(matches!(look(&part, Some(&PLANNED)), State::Foreign));
        let item = recorded(&part, None);
        let found = ours(&part, &item);
        assert_eq!(found.config().unwrap(), Config::Changed);
        // Another directory in its place is not the tool's.
        assert!(matches!(look(&holding(None), Some(&item)), State::Foreign));
    }
}

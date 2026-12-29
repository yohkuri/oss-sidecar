//! Replacing a file by one rename, so that a reader, or a call cut off
//! midway, sees all of the old content or all of the new.

use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::IntoRawFd;

use rustix::fs::{Gid, fchmod, fchown};

use super::{Component, Dir, FileType, Found, Mode, Stat, fstat, path_kind};
use crate::base::posix_path::{basename, dirname, join, utf8};

/// How often [`Dir::edit`] starts over for a file that keeps changing.
const EDITS: usize = 5;

/// What to do with a file that was read.
pub enum Edit {
    /// Leave it as it is, also when there is none.
    Keep,
    /// Nothing is written when this is what it holds.
    Write(Vec<u8>),
    Delete,
}

impl Dir {
    /// Edits the file `name` that other programs write too. `change` gets
    /// what it holds, None when there is none, and says what to do with it.
    /// That is done only if the file still holds the same; otherwise
    /// `change` is asked again with the new content. Returns what `change`
    /// gave the last time, which is about the content that was edited.
    ///
    /// A change made between that check and the rename that follows it is
    /// lost. Anything but a regular file at `name`, a symlink included, is an
    /// error.
    pub fn edit<T>(
        &self,
        name: Component,
        change: impl FnMut(Option<&[u8]>) -> (Edit, T),
    ) -> io::Result<T> {
        self.edit_from(self, name, change)
    }

    /// Edits the file `name` as [`Dir::edit`] does, but writes the new
    /// content in `staging` first, which has to be on the same file system:
    /// what a call that is cut off leaves is there, not beside the file.
    pub fn edit_from<T>(
        &self,
        staging: &Dir,
        name: Component,
        mut change: impl FnMut(Option<&[u8]>) -> (Edit, T),
    ) -> io::Result<T> {
        for _ in 0..EDITS {
            let old = self.content_of(name)?;
            let (edit, result) = change(old.as_deref());
            if matches!(edit, Edit::Keep) {
                return Ok(result);
            }
            let before = self.stat_of(name)?;
            // Before the check, so that little time is left after it.
            let prepared = match &edit {
                Edit::Write(content) if old.as_ref() != Some(content) => {
                    Some(staging.prepare_like(content, before.as_ref())?)
                }
                _ => None,
            };
            if !self.is_still(name, old.as_deref(), before.as_ref())? {
                continue;
            }
            if let Some(prepared) = prepared {
                prepared.rename_into(self, name)?;
            } else if matches!(edit, Edit::Delete) && old.is_some() {
                self.unlink(name)?;
            }
            return Ok(result);
        }
        Err(io::Error::other(
            "kept changing while the tool edited it; nothing was written, so try again",
        ))
    }

    /// Makes the file `name` of `content`, with the permissions the umask
    /// leaves. Anything already there, a symlink included, is an error.
    pub fn create(&self, name: Component, content: &[u8]) -> io::Result<()> {
        let file = self.create_excl(name, Mode::from_raw_mode(0o666))?;
        let written = write(file, content, None, None);
        if written.is_err() {
            let _ = self.unlink(name);
        }
        written
    }

    /// Replaces the file `name` with one of `content`, keeping its group and
    /// permissions, or makes it with those the umask leaves. Anything but a
    /// regular file at `name`, a symlink included, is an error.
    ///
    /// Nothing changes when this fails. It is not flushed to the disk, so a
    /// power failure may still lose the content.
    pub fn replace(&self, name: Component, content: &[u8]) -> io::Result<()> {
        let old = self.stat_of(name)?;
        self.prepare_like(content, old.as_ref())?.rename_to(name)
    }

    /// Whether the file `name` holds what it did when `old` was read, and is
    /// what it was when `before` was looked at after that; None is no file.
    fn is_still(
        &self,
        name: Component,
        old: Option<&[u8]>,
        before: Option<&Stat>,
    ) -> io::Result<bool> {
        if old.is_some() != before.is_some() || self.content_of(name)?.as_deref() != old {
            return Ok(false);
        }
        // Last, so that it also tells of a change since that was read.
        Ok(match (before, self.stat_of(name)?) {
            (Some(before), Some(now)) => before.unchanged(&now),
            (before, now) => before.is_none() && now.is_none(),
        })
    }

    /// What the regular file `name` holds, None when there is none.
    fn content_of(&self, name: Component) -> io::Result<Option<Vec<u8>>> {
        match self.read(name)? {
            Found::File(data) => Ok(Some(data)),
            Found::Missing => Ok(None),
            Found::Other => Err(not_regular()),
        }
    }

    /// What the regular file `name` is, None when there is none.
    fn stat_of(&self, name: Component) -> io::Result<Option<Stat>> {
        match self.stat_nofollow(name) {
            Ok(stat) if stat.kind() == FileType::RegularFile => Ok(Some(stat)),
            Ok(_) => Err(not_regular()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Writes `content` to a new file in this directory, with `mode`, or the
    /// permissions the umask leaves, for [`Prepared::rename_to`] or
    /// [`Prepared::link_to`] to put in place. The new file goes when that is not done.
    pub fn prepare(&self, content: &[u8], mode: Option<Mode>) -> io::Result<Prepared<'_>> {
        self.prepare_with(content, mode, None)
    }

    /// [`Dir::prepare`] with the group and the permissions of `old`, which the
    /// file is to replace, if there is one.
    fn prepare_like(&self, content: &[u8], old: Option<&Stat>) -> io::Result<Prepared<'_>> {
        self.prepare_with(content, old.map(Stat::mode), old.map(Stat::group))
    }

    fn prepare_with(
        &self,
        content: &[u8],
        mode: Option<Mode>,
        group: Option<Gid>,
    ) -> io::Result<Prepared<'_>> {
        // Closed to others until it has its permissions.
        let first = Mode::from_raw_mode(if mode.is_some() { 0o600 } else { 0o666 });
        let (name, file) = self.temporary(first)?;
        let prepared = Prepared {
            dir: self,
            name,
            placed: false,
        };
        write(file, content, mode, group)?;
        Ok(prepared)
    }

    /// A new file with no name, which goes when nobody has it open.
    pub fn unnamed(&self) -> io::Result<File> {
        let (name, file) = self.temporary(Mode::from_raw_mode(0o600))?;
        self.unlink(Component::of(&name))?;
        Ok(file)
    }

    /// Makes a new file for content on its way to another name. A name that
    /// is taken is left alone: another process may be writing it.
    fn temporary(&self, mode: Mode) -> io::Result<(String, File)> {
        let mut n = 0;
        loop {
            let name = format!(".{}-{}-{n}.tmp", crate::NAME, std::process::id());
            match self.create_excl(Component::of(&name), mode) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
                made => return Ok((name, made?)),
            }
        }
    }
}

/// A new file on its way to another name in its directory.
#[derive(Debug)]
pub struct Prepared<'d> {
    dir: &'d Dir,
    name: String,
    placed: bool,
}

impl Prepared<'_> {
    /// Puts the file in place of `name` by one rename.
    pub fn rename_to(self, name: Component) -> io::Result<()> {
        let dir = self.dir;
        self.rename_into(dir, name)
    }

    /// Puts the file in place of `name` in `dir`, on the same file system, by
    /// one rename.
    pub fn rename_into(mut self, dir: &Dir, name: Component) -> io::Result<()> {
        self.dir.rename_into(Component::of(&self.name), dir, name)?;
        self.placed = true;
        Ok(())
    }

    /// Puts the file at `name`, where nothing may be: anything there, a
    /// symlink included, is an error and stays.
    pub fn link_to(self, name: Component) -> io::Result<()> {
        // The temporary name goes when this is dropped.
        self.dir.link(Component::of(&self.name), self.dir, name)
    }
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        if !self.placed {
            let _ = self.dir.unlink(Component::of(&self.name));
        }
    }
}

fn not_regular() -> io::Error {
    io::Error::other("not a regular file")
}

/// Writes `content` to the new `file` and closes it. Some file systems, NFS
/// among them, report a write that failed only when the file is closed, which
/// dropping a [`File`] ignores. What `mode` lets a group do is for `group`
/// alone: where the file cannot get that one, no group may.
fn write(mut file: File, content: &[u8], mode: Option<Mode>, group: Option<Gid>) -> io::Result<()> {
    file.write_all(content)?;
    if let Some(mut mode) = mode {
        if group.is_some_and(|group| !given(&file, group)) {
            mode.remove(Mode::RWXG);
        }
        fchmod(&file, mode)?;
    }
    // SAFETY: the descriptor is open, and into_raw_fd leaves no other owner.
    Ok(unsafe { rustix::io::try_close(file.into_raw_fd()) }?)
}

/// Whether `file` is of `group`, by a change if need be: it starts with that
/// of its directory on macOS, and on Linux below a set-group-ID one.
fn given(file: &File, group: Gid) -> bool {
    fstat(file).is_ok_and(|stat| stat.group() == group) || fchown(file, None, Some(group)).is_ok()
}

/// What the file at `path` holds, None when nothing is there. A symlink to a
/// file that does not exist is an error: what it should lead to may only be
/// out of reach for now.
pub fn read_file(path: &str) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) => nothing_at(path, e).map(|()| None),
    }
}

/// Replaces the file at `path` as [`Dir::replace`] does, except that a
/// symlink there stays and the file it leads to is replaced, the one that
/// [`read_file`] reads. The file's directory has to exist.
pub fn replace_file(path: &str, content: &[u8]) -> io::Result<()> {
    let (dir, name) = resolve_file(path)?;
    dir.replace(Component::of(&name), content)
}

/// Edits the file at `path` as [`Dir::edit`] does, reached as
/// [`replace_file`] reaches it, but only once: a symlink that is pointed
/// elsewhere meanwhile does not get another file written than was read.
pub fn edit_file<T>(path: &str, change: impl FnMut(Option<&[u8]>) -> (Edit, T)) -> io::Result<T> {
    let (dir, name) = resolve_file(path)?;
    dir.edit(Component::of(&name), change)
}

/// The open directory and the name in it of the file that `path` leads to,
/// through any symlink, or of the one to make there when nothing is at
/// `path`.
fn resolve_file(path: &str) -> io::Result<(Dir, String)> {
    let resolve = |path: &str| utf8(fs::canonicalize(path)?.into_os_string());
    let real = match resolve(path) {
        Ok(real) => real,
        Err(e) => {
            nothing_at(path, e)?;
            let parent = dirname(path);
            let named = |e: io::Error| io::Error::new(e.kind(), format!("{parent}: {e}"));
            join(&resolve(parent).map_err(named)?, basename(path))
        }
    };
    let name = Component::new(basename(&real)).ok_or(io::ErrorKind::IsADirectory)?;
    Ok((Dir::open(dirname(&real))?, name.as_str().to_owned()))
}

/// Whether `error`, met at `path`, only says that nothing is there; an error
/// otherwise.
fn nothing_at(path: &str, error: io::Error) -> io::Result<()> {
    if error.kind() != io::ErrorKind::NotFound {
        return Err(error);
    }
    match path_kind(path)? {
        None => Ok(()),
        Some(_) => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "a symlink to a file that does not exist",
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::io::{Read, Seek};
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    use super::*;
    use crate::base::testdir::{TestDir, mode, names};

    #[test]
    fn a_file_gets_the_content_and_keeps_its_permissions() {
        let dir = TestDir::new();
        let path = dir.at("file");
        for bits in [0o640, 0o600, 0o755] {
            fs::write(&path, "old content").unwrap();
            fs::set_permissions(&path, Permissions::from_mode(bits)).unwrap();
            replace_file(&path, b"new").unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"new");
            assert_eq!(mode(&path), bits);
        }
        assert_eq!(names(dir.path()), ["file"]);
    }

    #[test]
    fn a_new_file_has_the_permissions_any_other_gets() {
        let dir = TestDir::new();
        fs::write(dir.at("other"), "").unwrap();
        replace_file(&dir.at("new"), b"new").unwrap();
        assert_eq!(mode(&dir.at("new")), mode(&dir.at("other")));
    }

    #[test]
    fn an_edit_is_staged_elsewhere_and_sees_what_was_written_meanwhile() {
        let dir = TestDir::new();
        fs::create_dir(dir.at("staging")).unwrap();
        fs::create_dir(dir.at("files")).unwrap();
        let path = dir.at("files/file");
        fs::write(&path, "GOOD").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
        let [staging, files] = ["staging", "files"].map(|name| Dir::open(&dir.at(name)).unwrap());
        let edit = |meanwhile: Option<&str>| {
            let mut meanwhile = meanwhile;
            files.edit_from(&staging, Component::of("file"), |old| {
                if let Some(text) = meanwhile.take() {
                    fs::write(&path, text).unwrap();
                }
                (Edit::Write(old.unwrap().to_ascii_uppercase()), ())
            })
        };
        // The first answer changes nothing, but is about the old content.
        edit(Some("newer")).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"NEWER");
        assert_eq!(mode(&path), 0o640);
        assert!(names(&dir.at("staging")).is_empty());
        fs::write(&path, "text").unwrap();
        // Where nothing can be staged, nothing is written beside the file.
        fs::remove_dir(dir.at("staging")).unwrap();
        assert!(edit(None).is_err());
        assert_eq!(names(&dir.at("files")), ["file"]);
        assert_eq!(fs::read(&path).unwrap(), b"text");
    }

    #[test]
    fn an_edited_file_keeps_its_group_wherever_it_was_staged() {
        let dir = TestDir::new();
        let [staging, files] = ["staging", "files"].map(|name| dir.at(name));
        let of = |path: &str| fs::metadata(path).unwrap().gid();
        for path in [&staging, &files] {
            fs::create_dir(path).unwrap();
        }
        let path = dir.at("files/file");
        fs::write(&path, "a").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
        // One of the user's other groups, if there is one.
        let group = of(&path);
        let mut others = rustix::process::getgroups().unwrap().into_iter();
        let Some(other) = others.find(|other| other.as_raw() != group) else {
            return;
        };
        std::os::unix::fs::chown(&staging, None, Some(other.as_raw())).unwrap();
        fs::set_permissions(&staging, Permissions::from_mode(0o2700)).unwrap();
        let [staging, files] = [staging, files].map(|path| Dir::open(&path).unwrap());
        let edit = |_: Option<&[u8]>| (Edit::Write(b"b".to_vec()), ());
        files
            .edit_from(&staging, Component::of("file"), edit)
            .unwrap();
        assert_eq!(
            (fs::read(&path).unwrap(), mode(&path)),
            (b"b".to_vec(), 0o640)
        );
        assert_eq!(of(&path), group);
    }

    #[test]
    fn what_cannot_be_put_in_place_does_not_stay_behind() {
        let dir = TestDir::new();
        fs::create_dir(dir.at("staging")).unwrap();
        fs::create_dir_all(dir.at("files/taken")).unwrap();
        let [staging, files] = ["staging", "files"].map(|name| Dir::open(&dir.at(name)).unwrap());
        let prepared = staging.prepare(b"text", None).unwrap();
        assert_eq!(names(&dir.at("staging")).len(), 1);
        // A file is not renamed over a directory.
        let placed = prepared.rename_into(&files, Component::of("taken"));
        assert!(placed.is_err());
        assert!(names(&dir.at("staging")).is_empty());
        assert_eq!(names(&dir.at("files")), ["taken"]);
    }

    #[test]
    fn a_file_is_still_the_same_only_if_nothing_about_it_changed() {
        let dir = TestDir::new();
        let open = Dir::open(dir.path()).unwrap();
        let (name, path) = (Component::of("file"), dir.at("file"));
        // Whether it is, when it held `old` at first, then `before` became of
        // it, and `after` once it was looked at.
        let still = |old: Option<&str>, before: &dyn Fn(), after: &dyn Fn()| {
            let _ = fs::remove_file(&path);
            if let Some(text) = old {
                fs::write(&path, text).unwrap();
                fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
            }
            before();
            let stat = open.stat_of(name).unwrap();
            after();
            let old = old.map(str::as_bytes);
            open.is_still(name, old, stat.as_ref()).unwrap()
        };
        let nothing = || ();
        let write = |text: &str| fs::write(&path, text).unwrap();
        let remove = || fs::remove_file(&path).unwrap();
        let replace = || {
            fs::write(dir.at("new"), "text").unwrap();
            fs::rename(dir.at("new"), &path).unwrap();
        };
        let executable = || fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
        assert!(still(Some("text"), &nothing, &nothing));
        assert!(still(None, &nothing, &nothing));
        // The permissions that it has by then are kept.
        assert!(still(Some("text"), &executable, &nothing));

        assert!(!still(Some("text"), &nothing, &|| write("TEXT")));
        assert!(!still(Some("text"), &nothing, &replace));
        assert!(!still(Some("text"), &nothing, &executable));
        assert!(!still(Some("text"), &nothing, &remove));
        assert!(!still(None, &nothing, &|| write("text")));
        // It came or went between the two looks.
        assert!(!still(Some("text"), &|| write("TEXT"), &nothing));
        assert!(!still(Some("text"), &remove, &nothing));
        assert!(!still(Some("text"), &remove, &|| write("text")));
        assert!(!still(None, &|| write("text"), &nothing));
        assert!(!still(None, &|| write("text"), &remove));
    }

    #[test]
    fn an_unnamed_file_is_read_and_written_but_not_listed() {
        let dir = TestDir::new();
        let mut file = Dir::open(dir.path()).unwrap().unnamed().unwrap();
        assert!(names(dir.path()).is_empty());
        file.write_all(b"text").unwrap();
        file.rewind().unwrap();
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        assert_eq!(text, "text");
    }

    #[test]
    fn a_prepared_file_is_linked_only_where_nothing_is() {
        let dir = TestDir::new();
        let open = Dir::open(dir.path()).unwrap();
        let permissions = Mode::from_raw_mode(0o640);
        open.prepare(b"new", Some(permissions))
            .unwrap()
            .link_to(Component::of("new"))
            .unwrap();
        assert_eq!(fs::read(dir.at("new")).unwrap(), b"new");
        assert_eq!(mode(&dir.at("new")), 0o640);
        symlink("new", dir.at("link")).unwrap();
        for taken in ["new", "link"] {
            let prepared = open.prepare(b"other", None).unwrap();
            let e = prepared.link_to(Component::of(taken)).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        }
        assert_eq!(fs::read(dir.at("new")).unwrap(), b"new");
        assert_eq!(names(dir.path()), ["link", "new"]);
    }

    #[test]
    fn a_file_is_made_only_where_nothing_is() {
        let dir = TestDir::new();
        let open = Dir::open(dir.path()).unwrap();
        open.create(Component::of("new"), b"new").unwrap();
        assert_eq!(fs::read(dir.at("new")).unwrap(), b"new");
        symlink("gone", dir.at("link")).unwrap();
        for name in ["new", "link"] {
            let taken = open.create(Component::of(name), b"x").unwrap_err();
            assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        }
        assert_eq!(fs::read(dir.at("new")).unwrap(), b"new");
        assert_eq!(names(dir.path()), ["link", "new"]);
    }

    #[test]
    fn a_symlink_stays_and_what_it_leads_to_is_replaced() {
        let dir = TestDir::new();
        fs::create_dir(dir.at("real")).unwrap();
        fs::write(dir.at("real/file"), "old").unwrap();
        symlink("real/file", dir.at("link")).unwrap();
        replace_file(&dir.at("link"), b"new").unwrap();
        assert!(fs::symlink_metadata(dir.at("link")).unwrap().is_symlink());
        assert_eq!(fs::read(dir.at("real/file")).unwrap(), b"new");
        assert_eq!(names(&dir.at("real")), ["file"]);
    }

    #[test]
    fn only_a_regular_file_in_an_open_directory_is_replaced() {
        let dir = TestDir::new();
        fs::write(dir.at("file"), "old").unwrap();
        symlink("file", dir.at("link")).unwrap();
        fs::create_dir(dir.at("sub")).unwrap();
        let open = Dir::open(dir.path()).unwrap();
        for name in ["link", "sub"] {
            let error = open.replace(Component::of(name), b"new").unwrap_err();
            assert_eq!(error.to_string(), "not a regular file");
        }
        assert!(fs::symlink_metadata(dir.at("link")).unwrap().is_symlink());
        assert_eq!(fs::read(dir.at("file")).unwrap(), b"old");
        assert_eq!(names(dir.path()), ["file", "link", "sub"]);
    }

    /// What `edit` did with the file `name`, when `change` is run before
    /// each answer to write what was read and `+`.
    fn appended(dir: &TestDir, change: impl Fn(usize)) -> io::Result<usize> {
        let open = Dir::open(dir.path()).unwrap();
        let mut asked = 0;
        open.edit(Component::of("file"), |data| {
            asked += 1;
            change(asked);
            (Edit::Write([data.unwrap_or(b"none"), b"+"].concat()), asked)
        })
    }

    #[test]
    fn an_edit_starts_over_when_the_file_changed_meanwhile() {
        let dir = TestDir::new();
        let path = dir.at("file");
        assert_eq!(appended(&dir, |_| {}).unwrap(), 1);
        assert_eq!(fs::read(&path).unwrap(), b"none+");
        let theirs = |until| {
            let path = &path;
            move |n: usize| {
                if n <= until {
                    fs::write(path, format!("theirs {n}")).unwrap();
                }
            }
        };
        assert_eq!(appended(&dir, theirs(4)).unwrap(), 5);
        assert_eq!(fs::read(&path).unwrap(), b"theirs 4+");
        let error = appended(&dir, theirs(5)).unwrap_err();
        assert!(error.to_string().contains("kept changing"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"theirs 5");
        // Deleted, it is made again from nothing.
        let delete = |n| {
            if n == 1 {
                fs::remove_file(&path).unwrap();
            }
        };
        assert_eq!(appended(&dir, delete).unwrap(), 2);
        assert_eq!(fs::read(&path).unwrap(), b"none+");
        assert_eq!(names(dir.path()), ["file"]);
    }

    #[test]
    fn a_file_that_changed_meanwhile_is_not_deleted() {
        let dir = TestDir::new();
        let path = dir.at("file");
        let open = Dir::open(dir.path()).unwrap();
        fs::write(&path, "ours").unwrap();
        let delete = |theirs: Option<&str>| {
            open.edit(Component::of("file"), |data| {
                if let Some(theirs) = theirs {
                    fs::write(&path, theirs).unwrap();
                }
                let ours = data == Some(b"ours");
                (if ours { Edit::Delete } else { Edit::Keep }, ours)
            })
        };
        assert!(!delete(Some("theirs")).unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"theirs");
        fs::write(&path, "ours").unwrap();
        assert!(delete(None).unwrap());
        assert!(!delete(None).unwrap());
        assert!(names(dir.path()).is_empty());
    }

    #[test]
    fn a_file_swapped_for_a_symlink_after_it_was_read_is_not_written() {
        let dir = TestDir::new();
        fs::write(dir.at("file"), "old").unwrap();
        fs::write(dir.at("other"), "old").unwrap();
        let swap = |_| {
            fs::remove_file(dir.at("file")).unwrap();
            symlink("other", dir.at("file")).unwrap();
        };
        let error = appended(&dir, swap).unwrap_err();
        assert_eq!(error.to_string(), "not a regular file");
        assert_eq!(fs::read(dir.at("other")).unwrap(), b"old");
        assert_eq!(names(dir.path()), ["file", "other"]);
    }

    #[test]
    fn a_symlink_pointed_elsewhere_meanwhile_is_not_followed_again() {
        let dir = TestDir::new();
        for name in ["one", "other"] {
            fs::create_dir(dir.at(name)).unwrap();
            fs::write(dir.at(&format!("{name}/file")), "old").unwrap();
        }
        symlink("one/file", dir.at("link")).unwrap();
        let edited = edit_file(&dir.at("link"), |_| {
            fs::remove_file(dir.at("link")).unwrap();
            symlink("other/file", dir.at("link")).unwrap();
            (Edit::Write(b"new".into()), ())
        });
        edited.unwrap();
        assert_eq!(fs::read(dir.at("one/file")).unwrap(), b"new");
        assert_eq!(fs::read(dir.at("other/file")).unwrap(), b"old");
    }

    #[test]
    fn a_dangling_symlink_is_neither_read_nor_written_through() {
        let dir = TestDir::new();
        fs::write(dir.at("file"), "theirs").unwrap();
        // The system does not find the second, though `gone/..` cancels out.
        for target in ["gone/file", "gone/../file", "missing"] {
            let link = dir.at("link");
            symlink(target, &link).unwrap();
            let read = read_file(&link).unwrap_err();
            let replaced = replace_file(&link, b"new").unwrap_err();
            for error in [read, replaced] {
                assert!(error.to_string().contains("a symlink to"), "{error}");
            }
            fs::remove_file(&link).unwrap();
        }
        assert_eq!(fs::read(dir.at("file")).unwrap(), b"theirs");
        assert_eq!(names(dir.path()), ["file"]);
    }

    #[test]
    fn a_missing_file_holds_nothing_and_a_missing_directory_is_named() {
        let dir = TestDir::new();
        assert_eq!(read_file(&dir.at("gone/file")).unwrap(), None);
        let error = replace_file(&dir.at("gone/file"), b"new").unwrap_err();
        assert!(error.to_string().contains("/gone: "), "{error}");
    }

    #[test]
    fn a_temporary_file_of_another_process_is_left_alone() {
        let dir = TestDir::new();
        let taken = format!(".oss-sidecar-{}-0.tmp", std::process::id());
        fs::write(dir.at(&taken), "theirs").unwrap();
        replace_file(&dir.at("file"), b"new").unwrap();
        assert_eq!(fs::read(dir.at(&taken)).unwrap(), b"theirs");
        assert_eq!(names(dir.path()), [taken.as_str(), "file"]);
    }

    /// The rename fails for a file that may not be changed, a flag that
    /// anyone can set only on macOS.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_replacement_changes_nothing() {
        let dir = TestDir::new();
        let path = dir.at("file");
        fs::write(&path, "old").unwrap();
        let flag = |flag: &str| {
            let mut chflags = std::process::Command::new("/usr/bin/chflags");
            assert!(chflags.args([flag, &path]).status().unwrap().success());
        };
        flag("uchg");
        let replaced = replace_file(&path, b"new");
        flag("nouchg");
        assert!(replaced.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(names(dir.path()), ["file"]);
    }
}

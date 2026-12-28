//! Open directories and the names in them.

use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::time::Duration;

use rustix::fs::{
    AtFlags, Mode, OFlags, linkat, mkdirat, open, openat, renameat, statat, unlinkat,
};
#[cfg(target_os = "linux")]
use rustix::fs::{StatxFlags, statx};
use rustix::io::{Errno, retry_on_intr};

use super::Stat;
use crate::base::posix_path::utf8;

/// One plain name in a directory: not empty, not `.` or `..`, and without a
/// slash or a NUL. Python's `state_paths.single_component`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Component<'a>(&'a str);

impl<'a> Component<'a> {
    /// The name, or None when it is not one plain name.
    pub const fn new(name: &'a str) -> Option<Self> {
        let bytes = name.as_bytes();
        if matches!(bytes, [] | [b'.'] | [b'.', b'.']) {
            return None;
        }
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'/' || bytes[i] == 0 {
                return None;
            }
            i += 1;
        }
        Some(Component(name))
    }

    /// A name the code itself spells, checked when it is compiled if used in
    /// a const, and otherwise a panic when it is not one plain name: names
    /// from outside go through [`Component::new`].
    pub const fn of(name: &'a str) -> Self {
        match Self::new(name) {
            Some(component) => component,
            None => panic!("not one plain name"),
        }
    }

    pub fn as_str(&self) -> &'a str {
        self.0
    }
}

/// How the tool opens a directory: without following a symlink at the end.
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// An open directory. Its names are reached through it, so that it stays
/// the directory the tool opened even when the path to it changes.
#[derive(Debug)]
pub struct Dir(OwnedFd);

impl Dir {
    /// Opens the directory at `path`. A symlink at the end of the path is an
    /// error (`ENOTDIR` on macOS and Linux), unless the path ends in a
    /// slash; one before the end is followed.
    pub fn open(path: &str) -> io::Result<Dir> {
        Ok(Dir(retry_on_intr(|| open(path, DIRECTORY, Mode::empty()))?))
    }

    /// `base/parts...`, following no symlink below `base`. Python's
    /// `state_paths.open_dir`: with `create`, a missing part is made with
    /// that mode (before the umask), and one that another process made
    /// meanwhile is used; without it, a missing part is an error.
    pub fn open_under(base: &str, parts: &[Component], create: Option<Mode>) -> io::Result<Dir> {
        let mut dir = Dir::open(base)?;
        for part in parts {
            dir = dir.child(*part, create)?;
        }
        Ok(dir)
    }

    /// The directory `name` in this one, made with `create` when missing.
    pub fn child(&self, name: Component, create: Option<Mode>) -> io::Result<Dir> {
        let open_child = || retry_on_intr(|| openat(self, name.0, DIRECTORY, Mode::empty()));
        match (open_child(), create) {
            (Err(Errno::NOENT), Some(mode)) => {
                match mkdirat(self, name.0, mode) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(e) => return Err(e.into()),
                }
                Ok(Dir(open_child()?))
            }
            (opened, _) => Ok(Dir(opened?)),
        }
    }

    /// Makes the directory `name` in this one with `mode` and opens it.
    /// Anything already there is an error.
    pub fn make(&self, name: Component, mode: Mode) -> io::Result<Dir> {
        mkdirat(self, name.0, mode)?;
        self.child(name, None)
    }

    pub fn metadata(&self) -> io::Result<Metadata> {
        File::from(self.0.try_clone()?).metadata()
    }

    /// When the directory was made, since the epoch, or None where the file
    /// system does not keep it.
    #[cfg(target_os = "linux")]
    pub fn made(&self) -> Option<Duration> {
        // Not Metadata::created, which is always an error with musl.
        let found = statx(self, c"", AtFlags::EMPTY_PATH, StatxFlags::BTIME).ok()?;
        let kept = found.stx_mask & StatxFlags::BTIME.bits() != 0;
        let seconds = u64::try_from(found.stx_btime.tv_sec).ok()?;
        kept.then(|| Duration::new(seconds, found.stx_btime.tv_nsec))
    }

    /// When the directory was made, since the epoch, or None where the file
    /// system does not keep it.
    #[cfg(not(target_os = "linux"))]
    pub fn made(&self) -> Option<Duration> {
        let made = self.metadata().ok()?.created().ok()?;
        made.duration_since(std::time::UNIX_EPOCH).ok()
    }

    /// The names in this directory, in order. One that is not UTF-8 is an
    /// error.
    pub fn names(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in rustix::fs::Dir::read_from(self)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if !matches!(name, b"." | b"..") {
                names.push(utf8(OsStr::from_bytes(name).to_owned())?);
            }
        }
        names.sort_unstable();
        Ok(names)
    }

    /// Opens `name` for reading without following a symlink, and without
    /// waiting for a writer when it is a FIFO. It may be any type of entry,
    /// a directory included: the caller checks what it opened.
    pub fn read_nofollow(&self, name: Component) -> io::Result<File> {
        self.open_file(name, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty())
    }

    /// Opens `name` for reading and writing, made with `mode` when missing,
    /// without following a symlink: the file `session._lock` locks.
    pub fn open_lockable(&self, name: Component, mode: Mode) -> io::Result<File> {
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::NONBLOCK;
        self.open_file(name, flags, mode)
    }

    /// Opens `name` to append to it, made with `mode` when missing, without
    /// following a symlink, and without waiting for a reader when it is a
    /// FIFO.
    pub fn open_append(&self, name: Component, mode: Mode) -> io::Result<File> {
        let flags = OFlags::WRONLY | OFlags::APPEND | OFlags::CREATE | OFlags::NONBLOCK;
        self.open_file(name, flags, mode)
    }

    /// Makes `name` as a new file with `mode` and opens it for reading and
    /// writing. Any entry already there, a symlink included, is an error.
    pub fn create_excl(&self, name: Component, mode: Mode) -> io::Result<File> {
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL;
        self.open_file(name, flags, mode)
    }

    /// Opens the file `name` with `flags`, never following a symlink there
    /// and never inherited by a program the tool runs.
    fn open_file(&self, name: Component, flags: OFlags, mode: Mode) -> io::Result<File> {
        let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(File::from(retry_on_intr(|| {
            openat(self, name.0, flags, mode)
        })?))
    }

    /// What `name` is, without following a symlink.
    pub fn stat_nofollow(&self, name: Component) -> io::Result<Stat> {
        Ok(Stat(statat(self, name.0, AtFlags::SYMLINK_NOFOLLOW)?))
    }

    /// Renames `from` to `to` in this directory, replacing what `to` names.
    pub fn rename(&self, from: Component, to: Component) -> io::Result<()> {
        self.rename_to(from, self, to)
    }

    /// Renames `from` to `to_name` in `to`, replacing what that names. Both
    /// have to be on one file system.
    pub fn rename_to(&self, from: Component, to: &Dir, to_name: Component) -> io::Result<()> {
        Ok(renameat(self, from.0, to, to_name.0)?)
    }

    /// Moves `name`, whatever it is, into `to` under the same name. The
    /// caller knows that `to` has none: a file there would be replaced. Both
    /// have to be on one file system.
    pub fn rename_into(&self, name: Component, to: &Dir) -> io::Result<()> {
        self.rename_to(name, to, name)
    }

    /// Gives the file `name` the name `to_name` in `to` as well, without
    /// following a symlink. Anything already there, a symlink included, is
    /// an error: nothing is replaced. Both have to be on one file system.
    pub fn link(&self, name: Component, to: &Dir, to_name: Component) -> io::Result<()> {
        Ok(linkat(self, name.0, to, to_name.0, AtFlags::empty())?)
    }

    /// Removes the directory `name`, which is empty.
    pub fn remove_dir(&self, name: Component) -> io::Result<()> {
        Ok(unlinkat(self, name.0, AtFlags::REMOVEDIR)?)
    }

    /// Removes the name `name`, which is not a directory.
    pub fn unlink(&self, name: Component) -> io::Result<()> {
        Ok(unlinkat(self, name.0, AtFlags::empty())?)
    }
}

impl AsFd for Dir {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{Read, Write};
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use rustix::fs::{FlockOperation, fcntl_getfl, flock};
    use rustix::io::{FdFlags, fcntl_getfd};

    use super::*;
    use crate::base::posix_path::join;
    use crate::base::testdir::{TestDir, fifo, file, mode, names};
    use crate::fsx::{FileType, fstat, lock_exclusive};

    const PRIVATE: Mode = Mode::from_raw_mode(0o700);
    const PRIVATE_FILE: Mode = Mode::from_raw_mode(0o600);

    #[test]
    fn a_component_is_one_plain_name() {
        for name in ["a", ".state", "...", "a b", ".a.json", "é"] {
            assert_eq!(Component::new(name).map(|c| c.as_str()), Some(name));
        }
        for name in ["", ".", "..", "a/b", "/a", "a/", "a\0b"] {
            assert_eq!(Component::new(name), None, "{name:?}");
        }
        const STATE: Component = Component::of(".state");
        assert_eq!(STATE.as_str(), ".state");
    }

    #[test]
    fn every_descriptor_is_closed_on_exec() {
        let dir = TestDir::new();
        file(&join(dir.path(), "file"), 0o644);
        let base = Dir::open(dir.path()).unwrap();
        let child = base.child(Component::of("sub"), Some(PRIVATE)).unwrap();
        assert!(fcntl_getfd(&base).unwrap().contains(FdFlags::CLOEXEC));
        let fds: [OwnedFd; 4] = [
            child.0,
            base.read_nofollow(Component::of("file")).unwrap().into(),
            base.open_lockable(Component::of("lock"), PRIVATE_FILE)
                .unwrap()
                .into(),
            base.create_excl(Component::of("new"), PRIVATE_FILE)
                .unwrap()
                .into(),
        ];
        for fd in fds {
            assert!(fcntl_getfd(&fd).unwrap().contains(FdFlags::CLOEXEC));
        }
    }

    #[test]
    fn missing_parts_are_made_with_the_mode_or_not_at_all() {
        let dir = TestDir::new();
        let parts = [Component::of(".state"), Component::of("sessions")];
        let err = Dir::open_under(dir.path(), &parts, None).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(!fs::exists(join(dir.path(), ".state")).unwrap());

        let made = Dir::open_under(dir.path(), &parts, Some(PRIVATE)).unwrap();
        for path in [".state", ".state/sessions"] {
            assert_eq!(mode(&join(dir.path(), path)), 0o700, "{path}");
        }
        made.create_excl(Component::of("x"), PRIVATE_FILE).unwrap();
        assert!(fs::exists(join(dir.path(), ".state/sessions/x")).unwrap());
        // A part that is there already is opened, not made again.
        Dir::open_under(dir.path(), &parts, Some(PRIVATE)).unwrap();
    }

    #[test]
    fn a_directory_is_made_only_where_nothing_is() {
        let dir = TestDir::new();
        let open = Dir::open(dir.path()).unwrap();
        let name = Component::of("new");
        open.make(name, PRIVATE).unwrap();
        assert_eq!(mode(&dir.at("new")), 0o700);
        let taken = open.make(name, PRIVATE).unwrap_err();
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        open.remove_dir(name).unwrap();
        symlink("/", dir.at("new")).unwrap();
        let taken = open.make(name, PRIVATE).unwrap_err();
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn a_part_that_cannot_be_made_reports_why() {
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return; // root usually passes permission checks
        }
        let dir = TestDir::new();
        let locked = join(dir.path(), "locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
        let made = Dir::open_under(&locked, &[Component::of("new")], Some(PRIVATE));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(made.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn a_symlink_below_the_base_stops_the_walk() {
        let dir = TestDir::new();
        let target = join(dir.path(), "target");
        fs::create_dir(&target).unwrap();
        symlink("target", join(dir.path(), "link")).unwrap();
        for create in [None, Some(PRIVATE)] {
            let err = Dir::open_under(
                dir.path(),
                &[Component::of("link"), Component::of("x")],
                create,
            )
            .unwrap_err();
            assert!(
                matches!(
                    Errno::from_io_error(&err),
                    Some(Errno::LOOP | Errno::NOTDIR)
                ),
                "{err}"
            );
        }
        assert!(!fs::exists(join(&target, "x")).unwrap());
        // A symlink in the base path itself is followed.
        Dir::open_under(&join(dir.path(), "link/"), &[], None).unwrap();
    }

    #[test]
    fn a_held_directory_stays_the_one_opened() {
        let dir = TestDir::new();
        let at = |name: &str| join(dir.path(), name);
        fs::create_dir(at("sub")).unwrap();
        fs::create_dir(at("other")).unwrap();
        fs::write(at("sub/old"), "old").unwrap();
        let held = Dir::open(&at("sub")).unwrap();
        fs::rename(at("sub"), at("moved")).unwrap();
        symlink("other", at("sub")).unwrap();

        held.create_excl(Component::of("new"), PRIVATE_FILE)
            .unwrap()
            .write_all(b"new")
            .unwrap();
        held.rename(Component::of("new"), Component::of("renamed"))
            .unwrap();
        let mut text = String::new();
        held.read_nofollow(Component::of("old"))
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "old");
        held.unlink(Component::of("old")).unwrap();
        assert!(
            held.stat_nofollow(Component::of("renamed")).unwrap().kind() == FileType::RegularFile
        );

        assert_eq!(names(&at("moved")), ["renamed"]);
        assert!(names(&at("other")).is_empty());
    }

    #[test]
    fn files_open_with_their_access_and_keep_what_is_there() {
        let dir = TestDir::new();
        fs::write(join(dir.path(), "state"), "content").unwrap();
        let base = Dir::open(dir.path()).unwrap();
        let access = |file: &File| {
            let flags = fcntl_getfl(file).unwrap();
            (flags & OFlags::RWMODE, flags.contains(OFlags::NONBLOCK))
        };

        let mut lockable = base
            .open_lockable(Component::of("state"), PRIVATE_FILE)
            .unwrap();
        assert_eq!(access(&lockable), (OFlags::RDWR, true));
        assert_eq!(fstat(&lockable).unwrap().size(), 7);
        let mut text = String::new();
        lockable.read_to_string(&mut text).unwrap();
        assert_eq!(text, "content");
        let read = base.read_nofollow(Component::of("state")).unwrap();
        assert_eq!(access(&read), (OFlags::RDONLY, true));
        let created = base
            .create_excl(Component::of("new"), PRIVATE_FILE)
            .unwrap();
        assert_eq!(access(&created), (OFlags::RDWR, false));
        base.open_lockable(Component::of("lock"), PRIVATE_FILE)
            .unwrap();
        for name in ["new", "lock"] {
            assert_eq!(mode(&join(dir.path(), name)), 0o600, "{name}");
        }
    }

    #[test]
    fn a_file_replaced_under_its_name_is_another_file() {
        let dir = TestDir::new();
        let base = Dir::open(dir.path()).unwrap();
        let held = fstat(
            &base
                .open_lockable(Component::of("state"), PRIVATE_FILE)
                .unwrap(),
        )
        .unwrap();
        assert!(held.same_file(&base.stat_nofollow(Component::of("state")).unwrap()));
        base.create_excl(Component::of("tmp"), PRIVATE_FILE)
            .unwrap();
        base.rename(Component::of("tmp"), Component::of("state"))
            .unwrap();
        assert!(!held.same_file(&base.stat_nofollow(Component::of("state")).unwrap()));
    }

    #[test]
    fn the_same_inode_on_another_device_is_another_file() {
        let dir = TestDir::new();
        let base = Dir::open(dir.path()).unwrap();
        let a = fstat(&base).unwrap();
        let mut b = fstat(&base).unwrap();
        assert!(a.same_file(&b));
        b.0.st_dev ^= 1;
        assert!(!a.same_file(&b));
    }

    #[test]
    fn a_fifo_opens_without_a_writer() {
        let dir = TestDir::new();
        fifo(&join(dir.path(), "fifo"));
        let base = Dir::open(dir.path()).unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let kind = base
                .read_nofollow(Component::of("fifo"))
                .and_then(|f| fstat(&f))
                .map(|s| s.kind());
            tx.send(kind).unwrap();
        });
        let opened = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("open does not wait");
        assert!(opened.unwrap() == FileType::Fifo);
    }

    #[test]
    fn a_second_lock_waits_for_the_first() {
        let dir = TestDir::new();
        let base = Dir::open(dir.path()).unwrap();
        let first = base
            .open_lockable(Component::of("state"), PRIVATE_FILE)
            .unwrap();
        let second = base
            .open_lockable(Component::of("state"), PRIVATE_FILE)
            .unwrap();
        assert!(fstat(&first).unwrap().same_file(&fstat(&second).unwrap()));
        lock_exclusive(&first).unwrap();
        let held = flock(&second, FlockOperation::NonBlockingLockExclusive);
        assert_eq!(held, Err(Errno::WOULDBLOCK));

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            lock_exclusive(&second).unwrap();
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        drop(first);
        rx.recv_timeout(Duration::from_secs(10))
            .expect("the lock once released");
    }
}

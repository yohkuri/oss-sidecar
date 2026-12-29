//! File system access that follows no symlink below a directory it opened,
//! from Python's `state_paths` and the open calls of its callers.
//!
//! A [`Dir`] holds an open directory and works on names in it, each a
//! [`Component`] checked to be one plain name. It stays the directory that
//! was opened when the path to it changes, and its calls follow no symlink
//! they meet in it: a name swapped for a symlink fails to open as a file or
//! a directory, while `rename` and `unlink` act on the symlink itself. What
//! Python does through a path stays a path operation in its caller (§7.2 of
//! the port plan).
//!
//! These are the system calls only. Whether an absent name, a symlink or a
//! file that is not regular is an error, and which, stays with each caller,
//! as Python's callers each decide it differently.
//! [`read_regular`] sorts these cases out for those that only read a file.

mod dir;
mod lock;
mod regular;
mod replace;
mod same;

use std::io;

pub use dir::{Component, Dir};
pub use lock::{lock_exclusive, lock_exclusive_within};
pub use regular::{Found, open_regular, read_range, read_regular, read_settled, read_whole};
pub use replace::{Edit, Prepared, edit_file, read_file, replace_file};
use rustix::fs::Gid;
pub use rustix::fs::{FileType, Mode};
use rustix::io::Errno;
pub use same::{contains, holds_just, same_path, stat};

/// What `fstat` or `fstatat` returned about an entry.
pub struct Stat(rustix::fs::Stat);

impl Stat {
    /// The entry's type.
    pub fn kind(&self) -> FileType {
        FileType::from_raw_mode(self.0.st_mode)
    }

    /// The size in bytes.
    pub fn size(&self) -> u64 {
        u64::try_from(self.0.st_size).unwrap_or(0)
    }

    /// The entry's group.
    fn group(&self) -> Gid {
        Gid::from_raw(self.0.st_gid)
    }

    /// The permission bits, with the set-id and sticky ones.
    pub fn mode(&self) -> Mode {
        Mode::from_raw_mode(self.0.st_mode)
    }

    /// Python's `os.path.samestat`: the same device and inode.
    pub fn same_file(&self, other: &Stat) -> bool {
        self.0.st_dev == other.0.st_dev && self.0.st_ino == other.0.st_ino
    }

    /// Whether it is the same file, and nothing was written to it and its
    /// permissions stayed between the two, as far as size and times tell.
    pub fn unchanged(&self, other: &Stat) -> bool {
        let seen = |s: &Stat| {
            let s = &s.0;
            let times = [(s.st_mtime, s.st_mtime_nsec), (s.st_ctime, s.st_ctime_nsec)];
            (s.st_mode, s.st_size, times)
        };
        self.same_file(other) && seen(self) == seen(other)
    }
}

/// What an open file is, from `fstat`, which starts again when a signal
/// interrupts it, as Python's `os.fstat` does.
pub fn fstat(file: &impl std::os::fd::AsFd) -> io::Result<Stat> {
    Ok(Stat(rustix::io::retry_on_intr(|| rustix::fs::fstat(file))?))
}

/// The type of the entry at `path`, without following a symlink there;
/// None when nothing is there. Python's `state_paths.path_mode`, which gives
/// 0 for that: only a missing entry is absent, and any other failure is an
/// error.
pub fn path_kind(path: &str) -> io::Result<Option<FileType>> {
    match rustix::fs::lstat(path) {
        Ok(stat) => Ok(Some(Stat(stat).kind())),
        Err(Errno::NOENT) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Makes the directory `path` unless something is there. Its parent has to
/// exist.
pub fn make_dir(path: &str) -> io::Result<()> {
    match std::fs::create_dir(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        made => made,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::testdir::TestDir;

    #[test]
    fn only_a_missing_entry_has_no_kind() {
        let dir = TestDir::new();
        std::fs::write(dir.at("file"), "").unwrap();
        std::os::unix::fs::symlink("missing", dir.at("link")).unwrap();
        let kind = |name: &str| path_kind(&dir.at(name));
        assert_eq!(kind("file").unwrap(), Some(FileType::RegularFile));
        assert_eq!(kind("link").unwrap(), Some(FileType::Symlink));
        assert_eq!(kind("missing").unwrap(), None);
        assert_eq!(kind("missing/x").unwrap(), None);
        assert!(kind("file/x").is_err());
    }

    #[test]
    fn a_directory_that_is_there_already_is_no_error() {
        let dir = TestDir::new();
        make_dir(&dir.at("new")).unwrap();
        assert!(std::fs::metadata(dir.at("new")).unwrap().is_dir());
        make_dir(&dir.at("new")).unwrap();
        assert!(make_dir(&dir.at("gone/new")).is_err());
    }
}

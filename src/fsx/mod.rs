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
mod same;

use std::ffi::CString;
use std::io;

pub use dir::{Component, Dir};
pub use lock::lock_exclusive;
pub use regular::{Found, read_regular};
pub use rustix::fs::{FileType, Mode};
use rustix::io::Errno;
pub use same::{contains, same_path};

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

    /// Python's `os.path.samestat`: the same device and inode.
    pub fn same_file(&self, other: &Stat) -> bool {
        self.0.st_dev == other.0.st_dev && self.0.st_ino == other.0.st_ino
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

/// The longest name, in bytes, that the file system at `path` takes: 255, as
/// nearly all do, when it does not say.
pub fn name_max(path: &str) -> usize {
    let Ok(path) = CString::new(path) else {
        return 255;
    };
    // SAFETY: the string is null-terminated and outlives the call.
    let limit = unsafe { libc::pathconf(path.as_ptr(), libc::_PC_NAME_MAX) };
    usize::try_from(limit).unwrap_or(255)
}

#[cfg(test)]
mod tests {
    use super::name_max;
    use crate::base::testdir::TestDir;

    #[test]
    fn a_name_is_at_most_255_bytes_here() {
        let dir = TestDir::new();
        assert_eq!(name_max(dir.path()), 255);
        assert_eq!(name_max(&dir.at("missing")), 255);
    }
}

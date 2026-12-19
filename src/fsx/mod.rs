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

use std::ffi::CString;
use std::io;

pub use dir::{Component, Dir};
pub use lock::{lock_exclusive, try_lock_exclusive};
pub use regular::{Found, is_regular, read_regular, read_settled};
pub use replace::{Edit, Prepared, edit_file, read_file, replace_file};
pub use rustix::fs::{FileType, Mode};
use rustix::io::Errno;
pub use same::{contains, same_path, stat};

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

    /// The permission bits, with the set-id and sticky ones.
    pub fn mode(&self) -> Mode {
        Mode::from_raw_mode(self.0.st_mode)
    }

    /// The device the entry is on.
    pub fn dev(&self) -> i64 {
        // Its type differs between the systems; no device is beyond i64.
        self.0.st_dev as i64
    }

    /// The inode.
    pub fn ino(&self) -> u64 {
        self.0.st_ino
    }

    /// When the entry was made, in seconds, as Python's `st_birthtime` gives
    /// it; None on Linux, where Python has none.
    #[cfg(target_os = "macos")]
    pub fn birth(&self) -> Option<f64> {
        Some(self.0.st_birthtime as f64 + 1e-9 * self.0.st_birthtime_nsec as f64)
    }

    /// When the entry was made, in seconds, as Python's `st_birthtime` gives
    /// it; None on Linux, where Python has none.
    #[cfg(not(target_os = "macos"))]
    pub fn birth(&self) -> Option<f64> {
        None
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

/// Makes the directory `path` unless something is there, and returns whether
/// it did. Its parent has to exist.
pub fn make_dir(path: &str) -> io::Result<bool> {
    match std::fs::create_dir(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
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
    use std::time::UNIX_EPOCH;

    use super::*;
    use crate::base::testdir::TestDir;

    #[test]
    fn the_birth_time_is_in_seconds_where_python_has_one() {
        let dir = TestDir::new();
        let birth = fstat(&Dir::open(dir.path()).unwrap()).unwrap().birth();
        assert_eq!(birth.is_some(), cfg!(target_os = "macos"));
        if let Some(birth) = birth {
            let created = std::fs::metadata(dir.path()).unwrap().created().unwrap();
            let want = created.duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
            assert!((birth - want).abs() < 1e-6, "{birth} {want}");
        }
    }

    #[test]
    fn only_the_one_that_made_a_directory_is_told_so() {
        let dir = TestDir::new();
        assert!(make_dir(&dir.at("new")).unwrap());
        assert!(!make_dir(&dir.at("new")).unwrap());
        assert!(make_dir(&dir.at("gone/new")).is_err());
    }

    #[test]
    fn a_name_is_at_most_255_bytes_here() {
        let dir = TestDir::new();
        assert_eq!(name_max(dir.path()), 255);
        assert_eq!(name_max(&dir.at("missing")), 255);
    }
}

//! Whether two paths lead to the same place, by device and inode where they
//! exist, so that neither symlinks nor the case of a name on a file system
//! that ignores it matter; and whether one holds given data.

use std::fs::{self, File, Metadata};
use std::io::{
    self,
    ErrorKind::{NotADirectory, NotFound},
    Read,
};
use std::os::unix::fs::OpenOptionsExt;

use rustix::io::Errno;

use super::Stat;
use crate::base::posix_path::{dirname, realpath};

/// What `path` leads to, or None when it cannot be told.
pub fn stat(path: &str) -> Option<Stat> {
    rustix::fs::stat(path).ok().map(Stat)
}

/// Whether both paths lead to the same file or directory; when either does
/// not exist, whether they would, as far as their symlinks tell.
pub fn same_path(a: &str, b: &str) -> io::Result<bool> {
    match (stat(a), stat(b)) {
        (Some(a), Some(b)) => Ok(a.same_file(&b)),
        _ => Ok(realpath(a)? == realpath(b)?),
    }
}

/// Whether `child` is the directory `parent` or below it. A child that does
/// not exist is judged by its nearest existing ancestor.
///
/// A parent that cannot be looked up contains nothing: a child below it
/// could not be reached through it either.
pub fn contains(parent: &str, child: &str) -> io::Result<bool> {
    let Some(target) = stat(parent) else {
        return Ok(false);
    };
    let child = realpath(child)?;
    let mut path = child.as_str();
    loop {
        if stat(path).is_some_and(|entry| entry.same_file(&target)) {
            return Ok(true);
        }
        let up = dirname(path);
        if up == path {
            return Ok(false);
        }
        path = up;
    }
}

/// Whether there is a regular file at `path`, or where a symlink there leads,
/// that holds `data` and no more. It waits for no writer of a FIFO, and an
/// error is one that leaves the answer unknown.
pub fn holds_just(path: &str, data: &[u8]) -> io::Result<bool> {
    let alike = |found: Metadata| found.is_file() && found.len() == data.len() as u64;
    match fs::metadata(path) {
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => return Ok(false),
        // A symlink that leads back to itself.
        Err(e) if Errno::from_io_error(&e) == Some(Errno::LOOP) => return Ok(false),
        found => {
            if !alike(found?) {
                return Ok(false);
            }
        }
    }
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !alike(file.metadata()?) {
        return Ok(false);
    }
    let mut held = Vec::with_capacity(data.len() + 1);
    file.take(data.len() as u64 + 1).read_to_end(&mut held)?;
    Ok(held == data)
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::base::testdir::TestDir;

    #[test]
    fn a_directory_contains_itself_and_what_is_below_it() {
        let dir = TestDir::new();
        let a = format!("{}/a", dir.path());
        let b = format!("{a}/b");
        fs::create_dir_all(&b).unwrap();
        assert!(contains(&a, &a).unwrap());
        assert!(contains(&a, &b).unwrap());
        assert!(contains(&a, &format!("{b}/missing/c")).unwrap());
        assert!(contains("/", &a).unwrap());
        assert!(!contains(&b, &a).unwrap());
        // A name that only starts the same is another directory.
        assert!(!contains(&a, &format!("{a}x")).unwrap());
        assert!(!contains(&format!("{a}/missing"), &a).unwrap());
    }

    #[test]
    fn symlinks_are_resolved_before_comparing() {
        let dir = TestDir::new();
        fs::create_dir_all(dir.at("a/b")).unwrap();
        fs::create_dir(dir.at("c")).unwrap();
        symlink(dir.at("a/b"), dir.at("c/link")).unwrap();
        assert!(contains(&dir.at("a"), &dir.at("c/link")).unwrap());
        assert!(contains(&dir.at("c/link"), &dir.at("a/b/missing")).unwrap());
        // The parent of what the link leads to, not of the link.
        assert!(contains(&dir.at("a"), &dir.at("c/link/..")).unwrap());
        assert!(!contains(&dir.at("c"), &dir.at("c/link")).unwrap());
        assert!(same_path(&dir.at("c/link"), &dir.at("a/b")).unwrap());
        assert!(same_path(&dir.at("c/link/x"), &dir.at("a/b/x")).unwrap());
        assert!(!same_path(&dir.at("c/link/x"), &dir.at("c/x")).unwrap());
        assert!(!same_path(&dir.at("a"), &dir.at("a/b")).unwrap());
    }

    #[test]
    fn a_path_that_cannot_be_looked_up() {
        let dir = TestDir::new();
        let inner = dir.at("a/closed/b");
        fs::create_dir_all(&inner).unwrap();
        fs::set_permissions(dir.at("a/closed"), Permissions::from_mode(0o0)).unwrap();
        // Root looks it up all the same.
        let seen = stat(&inner).is_some();
        let below = contains(&dir.at("a"), &inner);
        let itself = contains(&inner, &inner);
        fs::set_permissions(dir.at("a/closed"), Permissions::from_mode(0o755)).unwrap();
        assert!(below.unwrap());
        assert_eq!(itself.unwrap(), seen);
    }

    #[test]
    fn case_matters_only_where_the_file_system_tells_it_apart() {
        let dir = TestDir::new();
        let lower = format!("{}/a", dir.path());
        let upper = format!("{}/A", dir.path());
        fs::create_dir_all(format!("{lower}/b")).unwrap();
        let ignored = fs::exists(&upper).unwrap();
        assert_eq!(contains(&upper, &format!("{lower}/b")).unwrap(), ignored);
        assert_eq!(same_path(&upper, &lower).unwrap(), ignored);
    }
}

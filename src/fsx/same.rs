//! Whether two paths lead to the same place, by device and inode where they
//! exist, so that neither symlinks nor the case of a name on a file system
//! that ignores it matter.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;

use crate::base::posix_path::{dirname, realpath};

/// The device and inode that `path` leads to, or None when it cannot be
/// told.
fn identity(path: &str) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

/// Whether both paths lead to the same file or directory; when either does
/// not exist, whether they would, as far as their symlinks tell.
pub fn same_path(a: &str, b: &str) -> io::Result<bool> {
    match (identity(a), identity(b)) {
        (Some(a), Some(b)) => Ok(a == b),
        _ => Ok(realpath(a)? == realpath(b)?),
    }
}

/// Whether `child` is the directory `parent` or below it. A child that does
/// not exist is judged by its nearest existing ancestor.
///
/// A parent that cannot be looked up contains nothing: a child below it
/// could not be reached through it either.
pub fn contains(parent: &str, child: &str) -> io::Result<bool> {
    let Some(target) = identity(parent) else {
        return Ok(false);
    };
    let child = realpath(child)?;
    let mut path = child.as_str();
    loop {
        if identity(path) == Some(target) {
            return Ok(true);
        }
        let up = dirname(path);
        if up == path {
            return Ok(false);
        }
        path = up;
    }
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
        let at = |name: &str| format!("{}/{name}", dir.path());
        fs::create_dir_all(at("a/b")).unwrap();
        fs::create_dir(at("c")).unwrap();
        symlink(at("a/b"), at("c/link")).unwrap();
        assert!(contains(&at("a"), &at("c/link")).unwrap());
        assert!(contains(&at("c/link"), &at("a/b/missing")).unwrap());
        // The parent of what the link leads to, not of the link.
        assert!(contains(&at("a"), &at("c/link/..")).unwrap());
        assert!(!contains(&at("c"), &at("c/link")).unwrap());
        assert!(same_path(&at("c/link"), &at("a/b")).unwrap());
        assert!(same_path(&at("c/link/x"), &at("a/b/x")).unwrap());
        assert!(!same_path(&at("c/link/x"), &at("c/x")).unwrap());
        assert!(!same_path(&at("a"), &at("a/b")).unwrap());
    }

    #[test]
    fn a_path_that_cannot_be_looked_up() {
        let dir = TestDir::new();
        let at = |name: &str| format!("{}/{name}", dir.path());
        let inner = at("a/closed/b");
        fs::create_dir_all(&inner).unwrap();
        fs::set_permissions(at("a/closed"), Permissions::from_mode(0o0)).unwrap();
        // Root looks it up all the same.
        let seen = identity(&inner).is_some();
        let below = contains(&at("a"), &inner);
        let itself = contains(&inner, &inner);
        fs::set_permissions(at("a/closed"), Permissions::from_mode(0o755)).unwrap();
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

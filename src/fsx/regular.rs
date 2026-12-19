//! Regular files below a directory, reached through no symlink.

use std::fs::File;
use std::io::{self, Read};

use rustix::io::Errno;

use super::{Component, Dir, FileType, Stat, fstat};

/// What is at a path below a directory: the regular file there, read
/// unless said otherwise, or what is there instead.
#[derive(Debug)]
pub enum Found<T = Vec<u8>> {
    File(T),
    Missing,
    /// No regular file, or a symlink or a file is where the path needs a
    /// directory.
    Other,
}

/// Reads the regular file at `path`, written with slashes, below the
/// directory `root`. An error is one that leaves what is there unknown, such
/// as a directory that cannot be searched, or a file that cannot be read.
pub fn read_regular(root: &str, path: &str) -> io::Result<Found> {
    contents(found(open(root, path))?)
}

/// Whether [`read_regular`] would find a regular file at `path`, without
/// reading it.
pub fn is_regular(root: &str, path: &str) -> io::Result<bool> {
    Ok(matches!(found(open(root, path))?, Found::File(_)))
}

/// Reads the regular file at `path` below `root`, as [`read_regular`]
/// finds it, only when it did not change while it was read and `path` still
/// names it after; None when that cannot be told.
pub fn read_settled(root: &str, path: &str) -> Option<Vec<u8>> {
    let parts = parts(path)?;
    let (name, parents) = parts.split_last()?;
    let parent = || Dir::open_under(root, parents, None);
    let opened = parent().and_then(|dir| dir.read_nofollow(*name));
    let Found::File(mut file) = found(Some(opened)).ok()? else {
        return None;
    };
    let before = fstat(&file).ok()?;
    let mut data = Vec::new();
    file.read_to_end(&mut data).ok()?;
    let after = fstat(&file).ok()?;
    // From the root again: a directory on the way may have been replaced.
    let now = parent().and_then(|dir| dir.stat_nofollow(*name)).ok()?;
    let times = |s: &Stat| {
        let s = &s.0;
        (
            s.st_size,
            s.st_mtime,
            s.st_mtime_nsec,
            s.st_ctime,
            s.st_ctime_nsec,
        )
    };
    (times(&before) == times(&after) && now.same_file(&after)).then_some(data)
}

/// The file at `path` below `root`, opened through no symlink; None when
/// the path names no file.
fn open(root: &str, path: &str) -> Option<io::Result<File>> {
    let parts = parts(path)?;
    let (name, parents) = parts.split_last()?;
    Some(Dir::open_under(root, parents, None).and_then(|dir| dir.read_nofollow(*name)))
}

/// The names in `path`, written with slashes; None when one is no plain
/// name.
fn parts(path: &str) -> Option<Vec<Component<'_>>> {
    path.split('/').map(Component::new).collect()
}

impl Dir {
    /// Reads the regular file `name` in this directory, as [`read_regular`]
    /// does.
    pub fn read(&self, name: Component) -> io::Result<Found> {
        contents(found(Some(self.read_nofollow(name)))?)
    }
}

/// What was opened: the regular file, or what is there instead.
fn found(opened: Option<io::Result<File>>) -> io::Result<Found<File>> {
    let Some(opened) = opened else {
        return Ok(Found::Other);
    };
    let file = match opened {
        Ok(file) => file,
        Err(e) => {
            return match Errno::from_io_error(&e) {
                Some(Errno::NOENT) => Ok(Found::Missing),
                Some(Errno::LOOP | Errno::NOTDIR) => Ok(Found::Other),
                _ => Err(e),
            };
        }
    };
    if fstat(&file)?.kind() != FileType::RegularFile {
        return Ok(Found::Other);
    }
    Ok(Found::File(file))
}

/// What the regular file found holds.
fn contents(found: Found<File>) -> io::Result<Found> {
    Ok(match found {
        Found::File(mut file) => {
            let mut data = Vec::new();
            file.read_to_end(&mut data)?;
            Found::File(data)
        }
        Found::Missing => Found::Missing,
        Found::Other => Found::Other,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::base::testdir::{TestDir, fifo};

    #[test]
    fn only_a_regular_file_through_no_symlink_is_read() {
        let dir = TestDir::new();
        fs::create_dir(dir.at("sub")).unwrap();
        fs::write(dir.at("sub/file"), "text").unwrap();
        symlink("sub", dir.at("linked")).unwrap();
        symlink("file", dir.at("sub/link")).unwrap();
        fifo(&dir.at("fifo"));
        let read = |path: &str| read_regular(dir.path(), path).unwrap();
        assert!(matches!(read("sub/file"), Found::File(data) if data == b"text"));
        for path in ["missing", "missing/file", "sub/missing"] {
            assert!(matches!(read(path), Found::Missing), "{path}");
        }
        let others = [
            "sub",
            "sub/",
            "sub/../sub/file",
            "sub/file/x",
            "sub/link",
            "linked/file",
            "fifo",
        ];
        for path in others {
            assert!(matches!(read(path), Found::Other), "{path}");
        }
        let regular = |path: &str| is_regular(dir.path(), path).unwrap();
        assert!(regular("sub/file"));
        assert!(!regular("missing") && !regular("sub/link") && !regular("fifo"));
        let settled = |path: &str| read_settled(dir.path(), path);
        assert_eq!(settled("sub/file").as_deref(), Some(&b"text"[..]));
        for path in [
            "missing",
            "sub/link",
            "linked/file",
            "fifo",
            "sub/../sub/file",
        ] {
            assert_eq!(settled(path), None, "{path}");
        }
    }
}

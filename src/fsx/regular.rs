//! Regular files below a directory, reached through no symlink.

use std::ffi::CString;
use std::fs::File;
use std::io;

use rustix::io::Errno;

use super::{Component, Dir, FileType, fstat};

/// What is at a path below a directory.
#[derive(Debug)]
pub enum Found {
    File(File),
    Missing,
    /// No regular file, or a symlink or a file is where the path needs a
    /// directory.
    Other,
}

/// Opens the regular file at `path`, written with slashes, below the
/// directory `root`. An error is one that leaves what is there unknown, such
/// as a directory that cannot be searched, or a file that cannot be read.
pub fn open_regular(root: &str, path: &str) -> io::Result<Found> {
    let parts: Option<Vec<_>> = path.split('/').map(Component::new).collect();
    let Some((name, parents)) = parts.as_deref().and_then(<[_]>::split_last) else {
        return Ok(Found::Other);
    };
    let opened = Dir::open_under(root, parents, None).and_then(|dir| dir.read_nofollow(*name));
    match opened {
        Ok(file) if fstat(&file)?.kind() == FileType::RegularFile => Ok(Found::File(file)),
        Ok(_) => Ok(Found::Other),
        Err(e) => match Errno::from_io_error(&e) {
            Some(Errno::NOENT) => Ok(Found::Missing),
            Some(Errno::LOOP | Errno::NOTDIR) => Ok(Found::Other),
            _ => Err(e),
        },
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
    usize::try_from(limit)
        .ok()
        .filter(|limit| *limit > 0)
        .unwrap_or(255)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Read;
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::base::testdir::{TestDir, fifo};

    #[test]
    fn only_a_regular_file_through_no_symlink_opens() {
        let dir = TestDir::new();
        fs::create_dir(dir.at("sub")).unwrap();
        fs::write(dir.at("sub/file"), "text").unwrap();
        symlink("sub", dir.at("linked")).unwrap();
        symlink("file", dir.at("sub/link")).unwrap();
        fifo(&dir.at("fifo"));
        let open = |path: &str| open_regular(dir.path(), path).unwrap();
        let Found::File(mut file) = open("sub/file") else {
            panic!("not found");
        };
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        assert_eq!(text, "text");
        for path in ["missing", "missing/file", "sub/missing"] {
            assert!(matches!(open(path), Found::Missing), "{path}");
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
            assert!(matches!(open(path), Found::Other), "{path}");
        }
    }

    #[test]
    fn a_name_is_at_most_255_bytes_here() {
        let dir = TestDir::new();
        assert_eq!(name_max(dir.path()), 255);
        assert_eq!(name_max(&dir.at("missing")), 255);
    }
}

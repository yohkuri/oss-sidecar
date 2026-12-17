//! Regular files below a directory, reached through no symlink.

use std::fs::File;
use std::io::{self, Read};

use rustix::io::Errno;

use super::{Component, Dir, FileType, fstat};

/// What is at a path below a directory.
#[derive(Debug)]
pub enum Found {
    /// A regular file, with what it holds.
    File(Vec<u8>),
    Missing,
    /// No regular file, or a symlink or a file is where the path needs a
    /// directory.
    Other,
}

/// Reads the regular file at `path`, written with slashes, below the
/// directory `root`. An error is one that leaves what is there unknown, such
/// as a directory that cannot be searched, or a file that cannot be read.
pub fn read_regular(root: &str, path: &str) -> io::Result<Found> {
    let parts: Option<Vec<_>> = path.split('/').map(Component::new).collect();
    let Some((name, parents)) = parts.as_deref().and_then(<[_]>::split_last) else {
        return Ok(Found::Other);
    };
    found(Dir::open_under(root, parents, None).and_then(|dir| dir.read_nofollow(*name)))
}

impl Dir {
    /// Reads the regular file `name` in this directory, as [`read_regular`]
    /// does.
    pub fn read(&self, name: Component) -> io::Result<Found> {
        found(self.read_nofollow(name))
    }
}

fn found(opened: io::Result<File>) -> io::Result<Found> {
    let mut file = match opened {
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
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    Ok(Found::File(data))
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
    }
}

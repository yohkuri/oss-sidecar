//! Regular files below a directory, reached through no symlink.

use std::fs::File;
use std::io::{self, Read};
use std::ops::Range;
use std::os::unix::fs::FileExt;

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
/// directory `root`, which may be a symlink to one. An error is one that
/// leaves what is there unknown, such as a directory that cannot be
/// searched, or a file that cannot be read.
pub fn read_regular(root: &str, path: &str) -> io::Result<Found> {
    contents(open_regular(root, path)?)
}

/// Opens the regular file at `path` below `root`, as [`read_regular`] finds
/// it.
pub fn open_regular(root: &str, path: &str) -> io::Result<Found<File>> {
    found(open(root, path))
}

/// Reads the regular file at `path` below `root`, as [`read_regular`]
/// finds it, only when it did not change while it was read and `path` still
/// names it after; None when that cannot be told.
pub fn read_settled(root: &str, path: &str) -> Option<Vec<u8>> {
    let parts = parts(path)?;
    let (name, parents) = parts.split_last()?;
    let parent = || Dir::open_under(root, parents, None);
    // From the root again: a directory on the way may have been replaced.
    let now = || parent().and_then(|dir| dir.stat_nofollow(*name));
    settled(parent().ok()?.read_nofollow(*name), now)
}

/// What the regular file `opened` holds, as [`read_settled`] reads it, where
/// `now` is what its path names then.
fn settled(opened: io::Result<File>, now: impl Fn() -> io::Result<Stat>) -> Option<Vec<u8>> {
    let Found::File(mut file) = found(Some(opened)).ok()? else {
        return None;
    };
    let before = fstat(&file).ok()?;
    let mut data = Vec::new();
    file.read_to_end(&mut data).ok()?;
    let now = now().ok()?;
    now.unchanged(&before).then_some(data)
}

/// What `file` holds of the bytes in `range`, up to its end. Its offset is
/// neither used nor moved, since a process that inherited it may still be
/// writing there.
pub fn read_range(file: &File, range: Range<u64>) -> io::Result<Vec<u8>> {
    struct At<'f>(&'f File, u64);
    impl Read for At<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let read = self.0.read_at(buffer, self.1)?;
            self.1 += read as u64;
            Ok(read)
        }
    }
    let mut data = Vec::new();
    let from = At(file, range.start);
    from.take(range.end - range.start).read_to_end(&mut data)?;
    Ok(data)
}

/// All that `file` holds by now, as [`read_range`] reads it. It is an error when
/// the file was made shorter meanwhile.
pub fn read_whole(file: &File) -> io::Result<Vec<u8>> {
    read_until(file, file.metadata()?.len())
}

fn read_until(file: &File, end: u64) -> io::Result<Vec<u8>> {
    let data = read_range(file, 0..end)?;
    match data.len() as u64 == end {
        true => Ok(data),
        false => Err(io::ErrorKind::UnexpectedEof.into()),
    }
}

/// The file at `path` below `root`, opened through no symlink; None when
/// the path names no file.
fn open(root: &str, path: &str) -> Option<io::Result<File>> {
    let parts = parts(path)?;
    let (name, parents) = parts.split_last()?;
    // With the slash, a symlink at the root itself is followed.
    let root = format!("{root}/");
    Some(Dir::open_under(&root, parents, None).and_then(|dir| dir.read_nofollow(*name)))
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
        // As where a worktree was moved and its old place leads to it.
        let through = read_regular(&dir.at("linked"), "file").unwrap();
        assert!(matches!(through, Found::File(data) if data == b"text"));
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

    #[test]
    fn a_range_ends_where_it_says_or_where_the_file_does() {
        let dir = TestDir::new();
        fs::write(dir.at("file"), "0123456789").unwrap();
        let file = File::open(dir.at("file")).unwrap();
        let read = |range| String::from_utf8(read_range(&file, range).unwrap()).unwrap();
        assert_eq!(read(2..5), "234");
        // As once a process that is left behind made it shorter.
        assert_eq!((read(8..12).as_str(), read(11..12).as_str()), ("89", ""));
        assert_eq!(read_whole(&file).unwrap(), b"0123456789");
        let short = read_until(&file, 12).unwrap_err();
        assert_eq!(short.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn a_file_that_changes_after_it_was_read_is_not_settled() {
        let dir = TestDir::new();
        let open = Dir::open(dir.path()).unwrap();
        let (name, path) = (Component::of("file"), dir.at("file"));
        let read = |meanwhile: &dyn Fn()| {
            fs::write(&path, "text").unwrap();
            settled(open.read_nofollow(name), || {
                meanwhile();
                open.stat_nofollow(name)
            })
        };
        assert_eq!(read(&|| ()).as_deref(), Some(&b"text"[..]));
        assert_eq!(read(&|| fs::write(&path, "newer").unwrap()), None);
        let replace = || {
            fs::write(dir.at("new"), "text").unwrap();
            fs::rename(dir.at("new"), &path).unwrap();
        };
        assert_eq!(read(&replace), None);
        assert_eq!(read(&|| fs::remove_file(&path).unwrap()), None);
    }
}

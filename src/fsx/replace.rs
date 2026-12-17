//! Replacing a file by one rename, so that a reader, or a call cut off
//! midway, sees all of the old content or all of the new.

use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::IntoRawFd;

use rustix::fs::fchmod;

use super::{Component, Dir, FileType, Mode, path_kind};
use crate::base::posix_path::{basename, dirname, join};

impl Dir {
    /// Replaces the file `name` with one of `content`, keeping its
    /// permissions, or makes it with those the umask leaves. Anything but a
    /// regular file at `name`, a symlink included, is an error.
    ///
    /// Nothing changes when this fails. It is not flushed to the disk, so a
    /// power failure may still lose the content.
    pub fn replace(&self, name: Component, content: &[u8]) -> io::Result<()> {
        let mode = match self.stat_nofollow(name) {
            Ok(stat) if stat.kind() == FileType::RegularFile => Some(stat.mode()),
            Ok(_) => return Err(io::Error::other("not a regular file")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        // Closed to others until it has the permissions of the old file.
        let first = Mode::from_raw_mode(if mode.is_some() { 0o600 } else { 0o666 });
        let (temporary, file) = self.temporary(first)?;
        let temporary = Component::of(&temporary);
        let replaced = write(file, content, mode).and_then(|()| self.rename(temporary, name));
        if replaced.is_err() {
            let _ = self.unlink(temporary);
        }
        replaced
    }

    /// Makes a new file for content on its way to another name. A name that
    /// is taken is left alone: another process may be writing it.
    fn temporary(&self, mode: Mode) -> io::Result<(String, File)> {
        let mut n = 0;
        loop {
            let name = format!(".{}-{}-{n}.tmp", crate::NAME, std::process::id());
            match self.create_excl(Component::of(&name), mode) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
                made => return Ok((name, made?)),
            }
        }
    }
}

/// Writes `content` to the new `file` and closes it. Some file systems, NFS
/// among them, report a write that failed only when the file is closed, which
/// dropping a [`File`] ignores.
fn write(mut file: File, content: &[u8], mode: Option<Mode>) -> io::Result<()> {
    file.write_all(content)?;
    if let Some(mode) = mode {
        fchmod(&file, mode)?;
    }
    // SAFETY: the descriptor is open, and into_raw_fd leaves no other owner.
    Ok(unsafe { rustix::io::try_close(file.into_raw_fd()) }?)
}

/// What the file at `path` holds, None when nothing is there. A symlink to a
/// file that does not exist is an error: what it should lead to may only be
/// out of reach for now.
pub fn read_file(path: &str) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) => nothing_at(path, e).map(|()| None),
    }
}

/// Replaces the file at `path` as [`Dir::replace`] does, except that a
/// symlink there stays and the file it leads to is replaced, the one that
/// [`read_file`] reads. The file's directory has to exist.
pub fn replace_file(path: &str, content: &[u8]) -> io::Result<()> {
    let resolve = |path: &str| {
        let real = fs::canonicalize(path)?.into_os_string().into_string();
        real.map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "the path is not UTF-8"))
    };
    let real = match resolve(path) {
        Ok(real) => real,
        Err(e) => {
            nothing_at(path, e)?;
            let parent = dirname(path);
            let named = |e: io::Error| io::Error::new(e.kind(), format!("{parent}: {e}"));
            join(&resolve(parent).map_err(named)?, basename(path))
        }
    };
    let name = Component::new(basename(&real)).ok_or(io::ErrorKind::IsADirectory)?;
    Dir::open(dirname(&real))?.replace(name, content)
}

/// Whether `error`, met at `path`, only says that nothing is there; an error
/// otherwise.
fn nothing_at(path: &str, error: io::Error) -> io::Result<()> {
    if error.kind() != io::ErrorKind::NotFound {
        return Err(error);
    }
    match path_kind(path)? {
        None => Ok(()),
        Some(_) => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "a symlink to a file that does not exist",
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::base::testdir::TestDir;

    /// The names in `path`, in order.
    fn names(path: &str) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn mode(path: &str) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn a_file_gets_the_content_and_keeps_its_permissions() {
        let dir = TestDir::new();
        let path = dir.at("file");
        for bits in [0o640, 0o600, 0o755] {
            fs::write(&path, "old content").unwrap();
            fs::set_permissions(&path, Permissions::from_mode(bits)).unwrap();
            replace_file(&path, b"new").unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"new");
            assert_eq!(mode(&path), bits);
        }
        assert_eq!(names(dir.path()), ["file"]);
    }

    #[test]
    fn a_new_file_has_the_permissions_any_other_gets() {
        let dir = TestDir::new();
        fs::write(dir.at("other"), "").unwrap();
        replace_file(&dir.at("new"), b"new").unwrap();
        assert_eq!(mode(&dir.at("new")), mode(&dir.at("other")));
    }

    #[test]
    fn a_symlink_stays_and_what_it_leads_to_is_replaced() {
        let dir = TestDir::new();
        fs::create_dir(dir.at("real")).unwrap();
        fs::write(dir.at("real/file"), "old").unwrap();
        symlink("real/file", dir.at("link")).unwrap();
        replace_file(&dir.at("link"), b"new").unwrap();
        assert!(fs::symlink_metadata(dir.at("link")).unwrap().is_symlink());
        assert_eq!(fs::read(dir.at("real/file")).unwrap(), b"new");
        assert_eq!(names(&dir.at("real")), ["file"]);
    }

    #[test]
    fn only_a_regular_file_in_an_open_directory_is_replaced() {
        let dir = TestDir::new();
        fs::write(dir.at("file"), "old").unwrap();
        symlink("file", dir.at("link")).unwrap();
        fs::create_dir(dir.at("sub")).unwrap();
        let open = Dir::open(dir.path()).unwrap();
        for name in ["link", "sub"] {
            let error = open.replace(Component::of(name), b"new").unwrap_err();
            assert_eq!(error.to_string(), "not a regular file");
        }
        assert!(fs::symlink_metadata(dir.at("link")).unwrap().is_symlink());
        assert_eq!(fs::read(dir.at("file")).unwrap(), b"old");
        assert_eq!(names(dir.path()), ["file", "link", "sub"]);
    }

    #[test]
    fn a_dangling_symlink_is_neither_read_nor_written_through() {
        let dir = TestDir::new();
        fs::write(dir.at("file"), "theirs").unwrap();
        // The system does not find the second, though `gone/..` cancels out.
        for target in ["gone/file", "gone/../file", "missing"] {
            let link = dir.at("link");
            symlink(target, &link).unwrap();
            let read = read_file(&link).unwrap_err();
            let replaced = replace_file(&link, b"new").unwrap_err();
            for error in [read, replaced] {
                assert!(error.to_string().contains("a symlink to"), "{error}");
            }
            fs::remove_file(&link).unwrap();
        }
        assert_eq!(fs::read(dir.at("file")).unwrap(), b"theirs");
        assert_eq!(names(dir.path()), ["file"]);
    }

    #[test]
    fn a_missing_file_holds_nothing_and_a_missing_directory_is_named() {
        let dir = TestDir::new();
        assert_eq!(read_file(&dir.at("gone/file")).unwrap(), None);
        let error = replace_file(&dir.at("gone/file"), b"new").unwrap_err();
        assert!(error.to_string().contains("/gone: "), "{error}");
    }

    #[test]
    fn a_temporary_file_of_another_process_is_left_alone() {
        let dir = TestDir::new();
        let taken = format!(".oss-sidecar-{}-0.tmp", std::process::id());
        fs::write(dir.at(&taken), "theirs").unwrap();
        replace_file(&dir.at("file"), b"new").unwrap();
        assert_eq!(fs::read(dir.at(&taken)).unwrap(), b"theirs");
        assert_eq!(names(dir.path()), [taken.as_str(), "file"]);
    }

    /// The rename fails for a file that may not be changed, a flag that
    /// anyone can set only on macOS.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_replacement_changes_nothing() {
        let dir = TestDir::new();
        let path = dir.at("file");
        fs::write(&path, "old").unwrap();
        let flag = |flag: &str| {
            let mut chflags = std::process::Command::new("/usr/bin/chflags");
            assert!(chflags.args([flag, &path]).status().unwrap().success());
        };
        flag("uchg");
        let replaced = replace_file(&path, b"new");
        flag("nouchg");
        assert!(replaced.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(names(dir.path()), ["file"]);
    }
}

//! Replacing a file by one rename, so that a reader, or a call cut off
//! midway, sees all of the old content or all of the new.

use std::fs::File;
use std::io::{self, Write};
use std::os::fd::IntoRawFd;

use rustix::fs::fchmod;

use super::{Component, Dir, Mode};
use crate::base::posix_path::{basename, dirname, realpath};

impl Dir {
    /// Replaces the file `name` with one of `content`, keeping its
    /// permissions, or makes it with those the umask leaves. A symlink at
    /// `name` is replaced itself, not what it leads to.
    ///
    /// Nothing changes when this fails. It is not flushed to the disk, so a
    /// power failure may still lose the content.
    pub fn replace(&self, name: Component, content: &[u8]) -> io::Result<()> {
        let mode = match self.stat_nofollow(name) {
            Ok(stat) => Some(stat.mode()),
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

/// Replaces the file at `path` as [`Dir::replace`] does, except that a
/// symlink there stays and the file it leads to is replaced. The file's
/// directory has to exist.
pub fn replace_file(path: &str, content: &[u8]) -> io::Result<()> {
    let real = realpath(path)?;
    let name = Component::new(basename(&real)).ok_or(io::ErrorKind::IsADirectory)?;
    let parent = dirname(&real);
    let dir = Dir::open(parent).map_err(|e| io::Error::new(e.kind(), format!("{parent}: {e}")))?;
    dir.replace(name, content)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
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
        // In an open directory, the symlink itself goes.
        let open = Dir::open(dir.path()).unwrap();
        open.replace(Component::of("link"), b"newer").unwrap();
        assert!(fs::symlink_metadata(dir.at("link")).unwrap().is_file());
        assert_eq!(fs::read(dir.at("real/file")).unwrap(), b"new");
    }

    #[test]
    fn a_missing_directory_is_named() {
        let dir = TestDir::new();
        symlink(dir.at("gone/file"), dir.at("link")).unwrap();
        let error = replace_file(&dir.at("link"), b"new").unwrap_err();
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

    #[test]
    fn a_failed_replacement_changes_nothing() {
        let dir = TestDir::new();
        fs::create_dir_all(dir.at("name/full")).unwrap();
        assert!(replace_file(&dir.at("name"), b"new").is_err());
        assert_eq!(names(dir.path()), ["name"]);
        assert_eq!(names(&dir.at("name")), ["full"]);
    }
}

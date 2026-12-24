//! Finding a program as a shell does.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;

use rustix::fs::Access;

use super::posix_path;

/// The program `command`, which has no slash, in the first directory of
/// `path`, or of `PATH` when `path` is None, where it is a file that this
/// process may execute. The result is as it was joined, neither absolute nor
/// normalized, which the caller runs as it is. A directory that is not UTF-8
/// is skipped.
pub fn which(command: &str, path: Option<&OsStr>) -> Option<String> {
    let path = path.map(OsStr::to_owned).or_else(|| env::var_os("PATH"))?;
    path.as_bytes()
        .split(|&b| b == b':')
        .filter_map(|dir| str::from_utf8(dir).ok())
        .map(|dir| posix_path::join(dir, command))
        .find(|candidate| is_executable(candidate))
}

/// Whether the file exists through any symlinks, `access` grants its
/// execution, and it is not a directory.
fn is_executable(candidate: &str) -> bool {
    fs::metadata(candidate).is_ok_and(|m| !m.is_dir())
        && rustix::fs::access(candidate, Access::EXEC_OK).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::testdir::{TestDir, file};
    use std::os::unix::fs::symlink;

    fn os(text: &str) -> Option<&OsStr> {
        Some(OsStr::new(text))
    }

    #[test]
    fn the_first_executable_file_in_the_path_is_returned_as_joined() {
        let dir = TestDir::new();
        let at = |p: &str| posix_path::join(dir.path(), p);
        for d in ["plain", "exec", "subdir", "links"] {
            fs::create_dir(at(d)).unwrap();
        }
        file(&at("plain/tool"), 0o644);
        file(&at("exec/tool"), 0o755);
        fs::create_dir(at("subdir/tool")).unwrap();
        symlink("missing", at("links/tool")).unwrap();
        symlink("../exec/tool", at("links/linked")).unwrap();

        let path = [at("subdir"), at("links"), at("plain"), at("exec/")].join(":");
        assert_eq!(which("tool", os(&path)), Some(at("exec/tool")));
        assert_eq!(which("linked", os(&path)), Some(at("links/linked")));
        assert_eq!(which("tool", os(&at("plain"))), None);
        // A directory that is not UTF-8 is passed over.
        let mut path = b"/\xff:".to_vec();
        path.extend(at("exec").as_bytes());
        assert_eq!(
            which("tool", Some(OsStr::from_bytes(&path))),
            Some(at("exec/tool"))
        );
    }
}

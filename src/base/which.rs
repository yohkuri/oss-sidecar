//! Python's `shutil.which` on POSIX.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;

use rustix::fs::Access;

use super::posix_path;

/// `shutil.which(command, path=path)`. A command with a slash is looked up
/// where it names; any other is looked up in each directory of `path`, or
/// of `PATH` when `path` is None, or of the system's default when `PATH` is
/// unset as well. An empty search path finds nothing, while an empty entry
/// in one is the working directory. The first candidate that exists, is not
/// a directory and that `access` lets this process execute is returned as
/// it was joined, neither absolute nor normalized: `bin//codex` and
/// `codex` (from an empty entry) are results, which the caller runs as they
/// are.
///
/// An entry of the search path that is not UTF-8 is skipped, since what it
/// would find could not be returned.
pub fn which(command: &str, path: Option<&OsStr>) -> Option<String> {
    let (dir, name) = posix_path::split(command);
    let dirs = if !dir.is_empty() {
        vec![dir.to_owned()]
    } else {
        search_path(path)?
    };
    dirs.iter()
        .map(|dir| posix_path::join(dir, name))
        .find(|candidate| is_executable(candidate))
}

/// The directories to search, or None for an empty search path.
fn search_path(path: Option<&OsStr>) -> Option<Vec<String>> {
    match path {
        Some(path) => entries(path.as_bytes()),
        None => match env::var_os("PATH") {
            Some(path) => entries(path.as_bytes()),
            None => entries(&default_path()?),
        },
    }
}

/// The UTF-8 entries of a search path, or None when it is empty.
fn entries(path: &[u8]) -> Option<Vec<String>> {
    if path.is_empty() {
        return None;
    }
    let dirs = path
        .split(|&b| b == b':')
        .filter_map(|entry| std::str::from_utf8(entry).ok())
        .map(str::to_owned)
        .collect();
    Some(dirs)
}

/// `os.confstr("CS_PATH")`, the search path of the system's utilities.
fn default_path() -> Option<Vec<u8>> {
    // SAFETY: a null buffer of length 0 asks only for the size.
    let size = unsafe { libc::confstr(libc::_CS_PATH, std::ptr::null_mut(), 0) };
    if size == 0 {
        return None;
    }
    let mut value = vec![0u8; size];
    // SAFETY: the buffer holds `size` bytes, the value and its terminator.
    let written = unsafe { libc::confstr(libc::_CS_PATH, value.as_mut_ptr().cast(), size) };
    if written == 0 || written > size {
        return None;
    }
    value.truncate(written - 1);
    Some(value)
}

/// Python's `_access_check`: the file exists through any symlinks, `access`
/// grants execution, and it is not a directory.
fn is_executable(candidate: &str) -> bool {
    fs::metadata(candidate).is_ok_and(|m| !m.is_dir())
        && rustix::fs::access(candidate, Access::EXISTS | Access::EXEC_OK).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::testdir::TestDir;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;

    fn os(text: &str) -> Option<&OsStr> {
        Some(OsStr::new(text))
    }

    fn file(path: &str, mode: u32) {
        fs::write(path, "").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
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
        assert_eq!(which("tool", os("")), None);

        let double = format!("{}//", at("exec"));
        assert_eq!(which("tool", os(&double)), Some(format!("{double}tool")));
    }

    #[test]
    fn a_command_with_a_slash_is_looked_up_where_it_names() {
        let dir = TestDir::new();
        let at = |p: &str| posix_path::join(dir.path(), p);
        file(&at("tool"), 0o755);
        assert_eq!(which(&at("tool"), os("")), Some(at("tool")));
        assert_eq!(
            which(&format!("{}//tool", dir.path()), None),
            Some(at("tool"))
        );
        assert_eq!(which(&at("missing"), None), None);
        assert_eq!(which(dir.path(), None), None);
        assert_eq!(which("/", None), None);
    }

    #[test]
    fn entries_that_are_not_utf8_are_skipped() {
        assert_eq!(entries(b"/a:/\xff::b").unwrap(), ["/a", "", "b"]);
        assert_eq!(entries(b":").unwrap(), ["", ""]);
        assert_eq!(entries(b""), None);
    }

    /// The marker before the child's result on its standard output.
    const RESULT: &str = "which result: ";

    /// Run in a child of the test below, whose environment it reads: it
    /// prints `which` of the command in `OSS_SIDECAR_WHICH` with no explicit
    /// path. Without that variable, as in every ordinary run, it does
    /// nothing.
    #[test]
    fn child_prints_which_from_the_environment() {
        if let Some(command) = env::var_os("OSS_SIDECAR_WHICH") {
            println!("{RESULT}{:?}", which(command.to_str().unwrap(), None));
        }
    }

    /// `which` of `command` in a child whose `PATH` is `path`, or unset.
    fn which_in_child(command: &str, path: Option<&OsStr>) -> String {
        let mut child = Command::new(env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "base::which::tests::child_prints_which_from_the_environment",
            ])
            .args(["--nocapture", "--test-threads=1"])
            .env("OSS_SIDECAR_WHICH", command);
        match path {
            Some(path) => child.env("PATH", path),
            None => child.env_remove("PATH"),
        };
        let out = child.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        // libtest writes the test's name on the same line first.
        let line = stdout.lines().find_map(|l| Some(l.split_once(RESULT)?.1));
        line.unwrap_or_else(|| panic!("no result in {stdout}"))
            .to_owned()
    }

    #[test]
    fn without_a_path_the_environment_or_the_default_is_searched() {
        let dir = TestDir::new();
        let tool = posix_path::join(dir.path(), "tool");
        file(&tool, 0o755);
        let found = format!("{:?}", Some(&tool));
        assert_eq!(which_in_child("tool", os(dir.path())), found);
        assert_eq!(which_in_child("tool", os("")), "None");
        assert_eq!(which_in_child("sh", os("")), "None");
        let mut skipped = b"/\xff:".to_vec();
        skipped.extend(dir.path().as_bytes());
        assert_eq!(
            which_in_child("tool", Some(OsStr::from_bytes(&skipped))),
            found
        );

        let default = String::from_utf8(default_path().unwrap()).unwrap();
        let sh = default
            .split(':')
            .map(|d| posix_path::join(d, "sh"))
            .find(|sh| fs::metadata(sh).is_ok())
            .expect("sh in the default path");
        assert_eq!(which_in_child("sh", None), format!("{:?}", Some(sh)));
        assert_eq!(which_in_child("tool", None), "None");
    }

    #[test]
    fn the_default_path_is_the_systems() {
        let path = String::from_utf8(default_path().unwrap()).unwrap();
        assert!(
            path.split(':').any(|d| d == "/bin" || d == "/usr/bin"),
            "{path}"
        );
    }
}

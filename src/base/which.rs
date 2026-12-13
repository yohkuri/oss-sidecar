//! Python's `shutil.which` on POSIX.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};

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
    if !dir.is_empty() {
        let candidate = posix_path::join(dir, name);
        return is_executable(&candidate).then_some(candidate);
    }
    let from_env;
    let path = match path {
        Some(path) => path.as_bytes(),
        None => {
            from_env = match env::var_os("PATH") {
                Some(path) => path.into_vec(),
                None => default_path()?,
            };
            &from_env
        }
    };
    if path.is_empty() {
        return None;
    }
    candidates(path, name).find(|candidate| is_executable(candidate))
}

/// `name` in each entry of a search path that is not empty, in order,
/// leaving out the entries that are not UTF-8.
fn candidates<'a>(path: &'a [u8], name: &'a str) -> impl Iterator<Item = String> + 'a {
    path.split(|&b| b == b':')
        .filter_map(|entry| std::str::from_utf8(entry).ok())
        .map(move |dir| posix_path::join(dir, name))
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
    use crate::base::testdir::{TestDir, file};
    use std::os::unix::fs::symlink;
    use std::process::Command;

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
        let all = |path| candidates(path, "x").collect::<Vec<_>>();
        assert_eq!(all(b"/a:/\xff::b"), ["/a/x", "x", "b/x"]);
        assert_eq!(all(b":"), ["x", "x"]);
    }

    /// What the child prints once it has checked its case.
    const CHECKED: &str = "which checked in the child";

    /// Run in a child of the test below, whose environment it reads: it
    /// checks `which` of the command in `OSS_SIDECAR_WHICH`, with no
    /// explicit path, against `OSS_SIDECAR_WHICH_WANT`, unset for None.
    /// Ignored in ordinary runs, so that a variable left in the environment
    /// cannot fail them; without the first variable it does nothing.
    #[test]
    #[ignore = "run by the test below in a child"]
    fn child_checks_which_from_the_environment() {
        let Some(command) = env::var_os("OSS_SIDECAR_WHICH") else {
            return;
        };
        let want = env::var_os("OSS_SIDECAR_WHICH_WANT").map(|w| w.into_string().unwrap());
        assert_eq!(which(command.to_str().unwrap(), None), want);
        println!("{CHECKED}");
    }

    /// Checks in a child whose `PATH` is `path`, or unset, that `which`
    /// finds `want` for `command`.
    fn check_in_child(command: &str, path: Option<&OsStr>, want: Option<&str>) {
        let mut child = Command::new(env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "base::which::tests::child_checks_which_from_the_environment",
            ])
            .args(["--ignored", "--nocapture", "--test-threads=1"])
            .env("OSS_SIDECAR_WHICH", command)
            .env_remove("OSS_SIDECAR_WHICH_WANT");
        if let Some(want) = want {
            child.env("OSS_SIDECAR_WHICH_WANT", want);
        }
        match path {
            Some(path) => child.env("PATH", path),
            None => child.env_remove("PATH"),
        };
        let out = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && stdout.contains(CHECKED), "{out:?}");
    }

    #[test]
    fn without_a_path_the_environment_or_the_default_is_searched() {
        let dir = TestDir::new();
        let tool = posix_path::join(dir.path(), "tool");
        file(&tool, 0o755);
        check_in_child("tool", os(dir.path()), Some(&tool));
        check_in_child("tool", os(""), None);
        check_in_child("sh", os(""), None);
        let mut skipped = b"/\xff:".to_vec();
        skipped.extend(dir.path().as_bytes());
        check_in_child("tool", Some(OsStr::from_bytes(&skipped)), Some(&tool));

        let default = String::from_utf8(default_path().unwrap()).unwrap();
        let sh = default
            .split(':')
            .map(|d| posix_path::join(d, "sh"))
            .find(|sh| fs::metadata(sh).is_ok())
            .expect("sh in the default path");
        check_in_child("sh", None, Some(&sh));
        check_in_child("tool", None, None);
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

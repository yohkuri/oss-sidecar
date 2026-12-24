//! Paths as strings, which the tool builds and shows.
//!
//! What `std::path` does not give: `join` keeps a trailing slash, and
//! `realpath` resolves one component at a time, so that `link/..` is the
//! parent of the link's target, and returns a path whose end does not exist.
//! Functions that read the file system or the working directory fail on a
//! name that is not UTF-8 instead of returning a lossy one.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;

/// The most symlinks one path can lead through, as on Linux.
const MAX_LINKS: usize = 40;

/// Whether the path starts at the root.
pub fn isabs(path: &str) -> bool {
    path.starts_with('/')
}

/// `posixpath.join` of two parts. Python's form with more parts is this one
/// applied from the left.
pub fn join(path: &str, part: &str) -> String {
    if isabs(part) || path.is_empty() {
        part.to_owned()
    } else if path.ends_with('/') {
        format!("{path}{part}")
    } else {
        format!("{path}/{part}")
    }
}

/// `posixpath.split`: the head without its trailing slashes, unless it is
/// all slashes, and the part after the last slash.
pub fn split(path: &str) -> (&str, &str) {
    let i = path.rfind('/').map_or(0, |i| i + 1);
    let (head, tail) = path.split_at(i);
    let trimmed = head.trim_end_matches('/');
    (if trimmed.is_empty() { head } else { trimmed }, tail)
}

/// `posixpath.dirname`.
pub fn dirname(path: &str) -> &str {
    split(path).0
}

/// `posixpath.basename`.
pub fn basename(path: &str) -> &str {
    split(path).1
}

/// The path without empty parts, `.` and what `..` undoes. It reads nothing
/// from the file system: `a/..` goes even when `a` is a symlink.
pub fn normpath(path: &str) -> String {
    let root = if isabs(path) { "/" } else { "" };
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if root.is_empty() && parts.last().is_none_or(|p| *p == "..") => {
                parts.push(part);
            }
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    let normal = format!("{root}{}", parts.join("/"));
    if normal.is_empty() {
        ".".to_owned()
    } else {
        normal
    }
}

/// `posixpath.abspath`: from the working directory when relative, then
/// normalized.
pub fn abspath(path: &str) -> io::Result<String> {
    if isabs(path) {
        Ok(normpath(path))
    } else {
        Ok(normpath(&join(&getcwd()?, path)))
    }
}

/// The way from the directory `dir` to `path` when it is below it, as both
/// are written.
pub fn below<'p>(path: &'p str, dir: &str) -> Option<&'p str> {
    path.strip_prefix(dir)?.strip_prefix('/')
}

/// The path with each symlink replaced by its target as the walk reaches it,
/// so that `link/..` is the parent of the link's target. What does not exist
/// or cannot be read stays as written, and so does what is past
/// [`MAX_LINKS`]. The result is absolute, from the working directory when
/// `path` is relative.
pub fn realpath(path: &str) -> io::Result<String> {
    let mut rest: Vec<String> = path.rsplit('/').map(str::to_owned).collect();
    let mut resolved = if isabs(path) {
        "/".to_owned()
    } else {
        getcwd()?
    };
    let mut links = 0;
    while let Some(name) = rest.pop() {
        match name.as_str() {
            "" | "." => {}
            ".." => resolved = dirname(&resolved).to_owned(),
            _ => {
                let next = join(&resolved, &name);
                // Fails for what is no symlink, too.
                match fs::read_link(&next) {
                    Ok(target) if links < MAX_LINKS => {
                        links += 1;
                        let target = utf8(target.into_os_string())?;
                        if isabs(&target) {
                            resolved = "/".to_owned();
                        }
                        rest.extend(target.rsplit('/').map(str::to_owned));
                    }
                    _ => resolved = next,
                }
            }
        }
    }
    Ok(resolved)
}

/// `path` with a `~` alone or before its first slash replaced by the
/// [`home`] that the value `env` of `HOME` gives.
pub fn expanduser(path: &str, env: Option<&OsStr>) -> io::Result<String> {
    match path.strip_prefix('~') {
        Some("") => home(env),
        Some(tail) if tail.starts_with('/') => Ok(join(&home(env)?, tail.trim_start_matches('/'))),
        _ => Ok(path.to_owned()),
    }
}

/// The user's home directory, without slashes at its end: `env`, the value
/// of `HOME` in their environment, or the account's where it is empty or
/// unset.
pub fn home(env: Option<&OsStr>) -> io::Result<String> {
    let home = match env.filter(|home| !home.is_empty()) {
        Some(home) => Some(home.to_owned()),
        None => env::home_dir().map(OsString::from),
    };
    let home = home.filter(|home| !home.is_empty());
    let none = || io::Error::other("HOME is empty or unset, and the account has no home directory");
    let home = utf8(home.ok_or_else(none)?)?;
    Ok(match home.trim_end_matches('/') {
        "" => "/".to_owned(),
        home => home.to_owned(),
    })
}

/// The working directory, as `os.getcwd()` gives it.
fn getcwd() -> io::Result<String> {
    utf8(env::current_dir()?.into_os_string())
}

/// A name from the system, which must be UTF-8 here.
pub(crate) fn utf8(name: OsString) -> io::Result<String> {
    name.into_string().map_err(|name| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("not UTF-8: {}", name.display()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::testdir::TestDir;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    #[test]
    fn the_users_home_is_the_accounts_where_home_says_nothing() {
        for (value, shown) in [("/h", "/h"), ("/h//", "/h"), ("/", "/")] {
            assert_eq!(home(Some(OsStr::new(value))).unwrap(), shown);
        }
        let account = home(None).unwrap();
        assert!(isabs(&account), "{account}");
        assert_eq!(home(Some(OsStr::new(""))).unwrap(), account);
        assert!(home(Some(OsStr::from_bytes(b"/\xff"))).is_err());
    }

    #[test]
    fn join_keeps_what_python_keeps() {
        assert_eq!(join("a", "b"), "a/b");
        assert_eq!(join("a/", "b"), "a/b");
        assert_eq!(join("a", ""), "a/");
        assert_eq!(join("", "b"), "b");
        assert_eq!(join("a", "/b"), "/b");
        assert_eq!(join("a//", "b"), "a//b");
        assert_eq!(join(&join("/a", "b"), "/c"), "/c");
    }

    #[test]
    fn split_trims_the_head_unless_it_is_all_slashes() {
        assert_eq!(split("a/b"), ("a", "b"));
        assert_eq!(split("a//b"), ("a", "b"));
        assert_eq!(split("a/b/"), ("a/b", ""));
        assert_eq!(split("//b"), ("//", "b"));
        assert_eq!(split("b"), ("", "b"));
        assert_eq!(split(""), ("", ""));
        assert_eq!(dirname("/a/b"), "/a");
        assert_eq!(basename("/a/b"), "b");
    }

    #[test]
    fn normpath_reads_no_symlink() {
        for (path, normal) in [
            ("", "."),
            (".", "."),
            ("/", "/"),
            ("//a", "/a"),
            ("a/./b/", "a/b"),
            ("a/../..", ".."),
            ("../a/../../b", "../../b"),
            ("/../a", "/a"),
            ("a/b/../../..", ".."),
        ] {
            assert_eq!(normpath(path), normal, "{path}");
        }
    }

    #[test]
    fn relative_paths_start_from_the_working_directory() {
        let cwd = getcwd().unwrap();
        assert_eq!(abspath("a/../b").unwrap(), join(&cwd, "b"));
    }

    #[test]
    fn realpath_follows_each_symlink_where_the_walk_meets_it() {
        let dir = TestDir::new();
        let root = realpath(dir.path()).unwrap();
        let at = |p: &str| join(&root, p);
        fs::create_dir_all(at("dir/sub")).unwrap();
        fs::write(at("dir/file"), "").unwrap();
        symlink("dir/sub", at("a")).unwrap();
        symlink(at("dir"), at("abs")).unwrap();
        symlink("a/..", at("up")).unwrap();
        symlink("self", at("self")).unwrap();
        symlink("missing/x", at("broken")).unwrap();
        symlink("/", at("root")).unwrap();
        for (path, real) in [
            ("a/../file", at("dir/file")),
            ("a", at("dir/sub")),
            ("abs/sub/..", at("dir")),
            ("up/file", at("dir/file")),
            ("self", at("self")),
            ("broken/..", at("missing")),
            ("dir/file/x/..", at("dir/file")),
            ("root/..", "/".to_owned()),
            ("nothing/../dir", at("dir")),
        ] {
            assert_eq!(realpath(&at(path)).unwrap(), real, "{path}");
        }
        assert_eq!(realpath("/").unwrap(), "/");
        assert_eq!(realpath("").unwrap(), getcwd().unwrap());
    }

    #[test]
    fn realpath_rejects_a_target_that_is_not_utf8() {
        let dir = TestDir::new();
        let link = join(dir.path(), "link");
        symlink(OsStr::from_bytes(b"\xff"), &link).unwrap();
        let error = realpath(&link).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn expanduser_replaces_a_tilde_that_stands_for_home() {
        let home = Some(OsStr::new("/home/me/"));
        for (path, expanded) in [
            ("~", "/home/me"),
            ("~/a", "/home/me/a"),
            ("a/~", "a/~"),
            ("~other/a", "~other/a"),
        ] {
            assert_eq!(expanduser(path, home).unwrap(), expanded, "{path}");
        }
        assert_eq!(expanduser("~/a", Some(OsStr::new("/"))).unwrap(), "/a");
        assert_eq!(expanduser("~", Some(OsStr::new("/"))).unwrap(), "/");
    }
}

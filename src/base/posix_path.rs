//! Python's `posixpath` for the paths the tool builds and shows.
//!
//! The results are Python's strings, which `std::path` does not give: `join`
//! keeps a trailing slash, `normpath` keeps a root of exactly two slashes,
//! and `realpath` resolves one component at a time, so that `link/..` is the
//! parent of the link's target, and returns a path whose end does not exist.
//! Functions that read the file system or the working directory fail on a
//! name that is not UTF-8 instead of returning a lossy one.

use std::collections::HashMap;
use std::env;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;

/// `posixpath.isabs`.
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

/// `posixpath.normpath`, which reads nothing from the file system: `a/..`
/// goes even when `a` is a symlink. POSIX leaves a root of exactly two
/// slashes to the implementation, so it stays two.
pub fn normpath(path: &str) -> String {
    let root = if path.starts_with("//") && !path.starts_with("///") {
        "//"
    } else if isabs(path) {
        "/"
    } else {
        ""
    };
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

/// `posixpath.relpath`: the way from `start` to `path` after making both
/// absolute, without reading symlinks. An empty `path` is an error, as in
/// Python; an empty `start` is the working directory.
pub fn relpath(path: &str, start: &str) -> io::Result<String> {
    if path.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no path specified",
        ));
    }
    let path = abspath(path)?;
    let start = abspath(start)?;
    fn parts(p: &str) -> Vec<&str> {
        p.split('/').filter(|s| !s.is_empty()).collect()
    }
    let (path, start) = (parts(&path), parts(&start));
    let common = path.iter().zip(&start).take_while(|(a, b)| a == b).count();
    let mut way = vec![".."; start.len() - common];
    way.extend_from_slice(&path[common..]);
    Ok(if way.is_empty() {
        ".".to_owned()
    } else {
        way.join("/")
    })
}

/// A part of the path that `realpath` has still to read.
enum Step {
    Name(String),
    /// The symlink at this path is resolved to what is resolved by now.
    Resolved(String),
}

/// `posixpath.realpath` with `strict=False`: each symlink is replaced by its
/// target as the walk reaches it, and a component that cannot be read, a
/// loop included, stays as written. The result is absolute, from the working
/// directory when `path` is relative.
pub fn realpath(path: &str) -> io::Result<String> {
    if path.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "embedded null byte",
        ));
    }
    fn steps(p: &str) -> impl Iterator<Item = Step> + '_ {
        p.rsplit('/').map(|s| Step::Name(s.to_owned()))
    }
    let mut rest: Vec<Step> = steps(path).collect();
    let mut resolved = if isabs(path) {
        "/".to_owned()
    } else {
        getcwd()?
    };
    // A symlink's resolved path, or None while it is being resolved, which
    // makes meeting it again a loop.
    let mut seen: HashMap<String, Option<String>> = HashMap::new();
    while let Some(step) = rest.pop() {
        let name = match step {
            Step::Name(name) => name,
            Step::Resolved(link) => {
                seen.insert(link, Some(resolved.clone()));
                continue;
            }
        };
        match name.as_str() {
            "" | "." => continue,
            ".." => {
                let parent = resolved.rfind('/').expect("an absolute path");
                resolved.truncate(parent.max(1));
                continue;
            }
            _ => {}
        }
        let next = join(&resolved, &name);
        let is_link = fs::symlink_metadata(&next).is_ok_and(|m| m.file_type().is_symlink());
        if !is_link {
            resolved = next;
            continue;
        }
        // Resolved before, or a loop back to a link being resolved.
        if let Some(done) = seen.get(&next) {
            resolved = done.clone().unwrap_or(next);
            continue;
        }
        let Ok(target) = fs::read_link(&next) else {
            resolved = next;
            continue;
        };
        let target = utf8(target.into_os_string())?;
        if isabs(&target) {
            resolved = "/".to_owned();
        }
        seen.insert(next.clone(), None);
        rest.push(Step::Resolved(next));
        rest.extend(steps(&target));
    }
    Ok(resolved)
}

/// `posixpath.expanduser`, with `home` the value of `HOME` in the
/// environment the path comes from, or None where it is unset. `~` and a
/// leading `~/` take `home`, even when it is empty, and else the account's
/// home directory; `~user` takes that user's. A tilde that names no one, and
/// any other path, is returned as it is.
pub fn expanduser(path: &str, home: Option<&OsStr>) -> io::Result<String> {
    let Some(rest) = path.strip_prefix('~') else {
        return Ok(path.to_owned());
    };
    let (user, tail) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let found = if user.is_empty() {
        match home {
            Some(home) => Some(home.to_owned()),
            None => account_home(None)?,
        }
    } else {
        let name =
            CString::new(user).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        account_home(Some(&name))?
    };
    let Some(found) = found else {
        return Ok(path.to_owned());
    };
    let found = utf8(found)?;
    let expanded = format!("{}{tail}", found.trim_end_matches('/'));
    Ok(if expanded.is_empty() {
        "/".to_owned()
    } else {
        expanded
    })
}

/// The user's home directory, with `home` the value of `HOME` in their
/// environment: that value, or the account's where it is empty or unset.
/// None when the account has none either.
pub fn user_home(home: Option<&OsStr>) -> io::Result<Option<String>> {
    let home = match home.filter(|home| !home.is_empty()) {
        Some(home) => Some(home.to_owned()),
        None => account_home(None)?.filter(|home| !home.is_empty()),
    };
    home.map(utf8).transpose()
}

/// The home directory of the named user, or of the real user ID, from the
/// password database. None when there is no entry or it cannot be read, as
/// Python's `pwd` raises `KeyError` for both. The buffer grows for as long
/// as the entry does not fit, and running out of memory is an error, as
/// Python's `MemoryError` is.
fn account_home(name: Option<&CStr>) -> io::Result<Option<OsString>> {
    let mut buffer = vec![0u8; 1024];
    loop {
        // SAFETY: an all-zero passwd is a valid value of its plain C fields.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let buf = buffer.as_mut_ptr().cast::<libc::c_char>();
        // SAFETY: the reentrant calls write the entry's strings into
        // `buffer`, whose length is given, and set `result` to `entry` or
        // null; `name` is a C string.
        let status = unsafe {
            match name {
                Some(name) => {
                    libc::getpwnam_r(name.as_ptr(), &mut entry, buf, buffer.len(), &mut result)
                }
                None => {
                    libc::getpwuid_r(libc::getuid(), &mut entry, buf, buffer.len(), &mut result)
                }
            }
        };
        if status == libc::ERANGE {
            let more = buffer.len();
            if buffer.try_reserve_exact(more).is_err() {
                return Err(io::ErrorKind::OutOfMemory.into());
            }
            buffer.resize(buffer.len() + more, 0);
            continue;
        }
        if status != 0 || result.is_null() || entry.pw_dir.is_null() {
            return Ok(None);
        }
        // SAFETY: pw_dir points to a C string in `buffer`, which is alive.
        let dir = unsafe { CStr::from_ptr(entry.pw_dir) };
        return Ok(Some(OsStr::from_bytes(dir.to_bytes()).to_owned()));
    }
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
    use std::os::unix::fs::symlink;

    #[test]
    fn the_users_home_is_the_accounts_where_home_says_nothing() {
        let home = |value: &str| user_home(Some(OsStr::new(value))).unwrap();
        assert_eq!(home("/h").as_deref(), Some("/h"));
        let account = account_home(None).unwrap();
        let account = account.filter(|home| !home.is_empty()).map(utf8);
        let account = account.transpose().unwrap();
        assert_eq!(home(""), account);
        assert_eq!(user_home(None).unwrap(), account);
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
    fn normpath_keeps_two_leading_slashes_only() {
        for (path, normal) in [
            ("", "."),
            (".", "."),
            ("/", "/"),
            ("//", "//"),
            ("///", "/"),
            ("//a/../..", "//"),
            ("///a", "/a"),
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
        assert_eq!(abspath("//a/./b").unwrap(), "//a/b");
        assert_eq!(relpath("a", "").unwrap(), "a");
        assert_eq!(relpath(&cwd, "a/b").unwrap(), "../..");
    }

    #[test]
    fn relpath_climbs_to_the_common_parent() {
        assert_eq!(relpath("/a/b", "/a/c").unwrap(), "../b");
        assert_eq!(relpath("/a", "/a").unwrap(), ".");
        assert_eq!(relpath("/", "/a/b").unwrap(), "../..");
        assert_eq!(relpath("//a", "/a").unwrap(), ".");
        assert_eq!(relpath("/ab", "/a").unwrap(), "../ab");
        assert_eq!(
            relpath("", "/a").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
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
        symlink("b", at("loop")).unwrap();
        symlink("loop", at("b")).unwrap();
        symlink("self", at("self")).unwrap();
        symlink("missing/x", at("broken")).unwrap();
        symlink("/", at("root")).unwrap();
        for (path, real) in [
            ("a/../file", at("dir/file")),
            ("a", at("dir/sub")),
            ("abs/sub/..", at("dir")),
            ("up/file", at("dir/file")),
            // `a` again after `..` leaves its target: the resolved path is
            // reused.
            ("a/../../a/../file", at("dir/file")),
            ("loop/x", at("loop/x")),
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
        assert!(realpath("a\0b").is_err());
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
    fn expanduser_takes_home_even_when_it_is_empty() {
        let home = Some(OsStr::new("/home/me/"));
        for (path, expanded) in [
            ("~", "/home/me"),
            ("~/", "/home/me/"),
            ("~/a", "/home/me/a"),
            ("a/~", "a/~"),
            ("", ""),
            (
                "~no-such-user-for-the-test/a",
                "~no-such-user-for-the-test/a",
            ),
        ] {
            assert_eq!(expanduser(path, home).unwrap(), expanded, "{path}");
        }
        assert_eq!(expanduser("~", Some(OsStr::new(""))).unwrap(), "/");
        assert_eq!(expanduser("~/a", Some(OsStr::new("/"))).unwrap(), "/a");
        assert!(expanduser("~", Some(OsStr::from_bytes(b"/\xff"))).is_err());
        assert!(expanduser("~a\0b", home).is_err());
    }

    /// What the shell's tilde expansion gives for `~user/a`, an
    /// implementation of its own.
    fn shell_home(user: &str) -> String {
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("printf %s ~{user}/a"))
            .output()
            .expect("/bin/sh");
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    fn expanduser_without_home_reads_the_password_database() {
        assert_eq!(expanduser("~root/a", None).unwrap(), shell_home("root"));
        let id = std::process::Command::new("id")
            .arg("-un")
            .output()
            .unwrap();
        if id.status.success() {
            let user = String::from_utf8(id.stdout).unwrap();
            let home = shell_home(user.trim_end());
            assert_eq!(expanduser("~/a", None).unwrap(), home);
        } else {
            // No entry for this user ID, as in some containers.
            assert_eq!(expanduser("~/a", None).unwrap(), "~/a");
        }
    }
}

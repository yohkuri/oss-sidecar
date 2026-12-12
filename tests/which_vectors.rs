//! The `which` cases of tests/vectors/paths.json. They run from a directory
//! made for each, so this binary changes its working directory, which no
//! other test may share.

mod support;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

use oss_sidecar::base::json::Value;
use oss_sidecar::base::{posix_path, which};
use support::{TestDir, check, file, str_arg};

/// The working directory, changed for as long as this lives.
struct WorkingDir(PathBuf);

impl WorkingDir {
    fn enter(dir: &str) -> Self {
        let previous = std::env::current_dir().expect("a working directory");
        std::env::set_current_dir(dir).expect("a directory to enter");
        WorkingDir(previous)
    }
}

impl Drop for WorkingDir {
    fn drop(&mut self) {
        std::env::set_current_dir(&self.0).expect("the previous working directory");
    }
}

/// `which` run from a directory made from the fixture's files: `exec` and
/// `file` with and without execute permission, `dir`, and symlinks.
fn which_among(command: &str, path: &str, files: &Value) -> Value {
    let dir = TestDir::new();
    for (name, kind) in files.as_object().expect("files") {
        let target = posix_path::join(dir.path(), name);
        fs::create_dir_all(posix_path::dirname(&target)).expect("a parent");
        match kind {
            Value::Object(link) => {
                symlink(link["link"].as_str().expect("a link target"), &target)
                    .expect("a new link");
            }
            Value::String(kind) if kind == "dir" => fs::create_dir(&target).expect("a new dir"),
            Value::String(kind) => file(&target, if kind == "exec" { 0o755 } else { 0o644 }),
            other => panic!("unknown file kind {other}"),
        }
    }
    let _cwd = WorkingDir::enter(dir.path());
    Value::from(which::which(command, Some(OsStr::new(path))))
}

#[test]
fn which_cases_match_python() {
    check("paths.json", |operation, row| {
        (operation == "which").then(|| {
            Ok(which_among(
                str_arg(row, 0),
                str_arg(row, 1),
                &row["args"][2],
            ))
        })
    });
}

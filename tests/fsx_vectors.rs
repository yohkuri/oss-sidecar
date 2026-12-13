//! The cases of tests/vectors/fsx.json, which `difftest/vectors.py` records
//! from the system calls Python's callers make, run through `fsx` on the
//! same fixture: the outcome, and for a call that changes the fixture, every
//! entry afterwards.

mod support;

use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use oss_sidecar::base::json::{Map, Value};
use oss_sidecar::base::posix_path::{self, join};
use oss_sidecar::fsx::{self, Component, Dir, FileType, Mode};
use support::{TestDir, check, rows, str_arg};

/// The fixture the generator made for each case, from its entries, in a
/// new directory.
fn fixture(entries: &Value) -> (TestDir, String) {
    let dir = TestDir::new();
    let base = posix_path::realpath(dir.path()).expect("a readable directory");
    for (name, entry) in entries.as_object().expect("entries") {
        let path = join(&base, name);
        match entry {
            Value::String(kind) if kind == "file" => fs::write(&path, "x").unwrap(),
            Value::String(kind) if kind == "dir" => fs::create_dir(&path).unwrap(),
            Value::String(kind) if kind == "fifo" => {
                let path = CString::new(path).unwrap();
                // SAFETY: a NUL-terminated path, read during the call only.
                assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
            }
            Value::Object(link) if link.contains_key("hard") => {
                fs::hard_link(join(&base, link["hard"].as_str().unwrap()), &path).unwrap();
            }
            Value::Object(link) => symlink(link["link"].as_str().unwrap(), &path).unwrap(),
            other => panic!("unknown entry {other}"),
        }
    }
    (dir, base)
}

fn kind_name(kind: FileType) -> &'static str {
    match kind {
        FileType::RegularFile => "regular",
        FileType::Directory => "directory",
        FileType::Symlink => "symlink",
        FileType::Fifo => "fifo",
        other => panic!("no fixture has a {other:?}"),
    }
}

/// `{"ok": value}`, or `{"error": name}` with the errno's name.
fn outcome(result: io::Result<Value>) -> Value {
    let mut map = Map::new();
    match result {
        Ok(value) => map.insert("ok".into(), value),
        Err(e) => {
            let errno = rustix::io::Errno::from_io_error(&e).expect("an errno");
            let name = match errno {
                rustix::io::Errno::NOENT => "ENOENT",
                rustix::io::Errno::NOTDIR => "ENOTDIR",
                rustix::io::Errno::LOOP => "ELOOP",
                rustix::io::Errno::EXIST => "EEXIST",
                rustix::io::Errno::ISDIR => "EISDIR",
                other => panic!("no case expects {other:?}"),
            };
            map.insert("error".into(), name.into())
        }
    };
    Value::Object(map)
}

/// Every entry below `base` by its relative path, and its type, as Python's
/// `os.walk` finds them: a symlink to a directory is not entered.
fn snapshot(base: &str) -> Value {
    fn walk(base: &str, relative: &str, found: &mut Vec<(String, &'static str)>) {
        let dir = if relative.is_empty() {
            base.to_owned()
        } else {
            join(base, relative)
        };
        for entry in fs::read_dir(&dir).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            let relative = if relative.is_empty() {
                name
            } else {
                join(relative, &name)
            };
            let kind = fsx::path_kind(&join(base, &relative)).unwrap().unwrap();
            found.push((relative.clone(), kind_name(kind)));
            if kind == FileType::Directory {
                walk(base, &relative, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(base, "", &mut found);
    found.sort();
    Value::Object(
        found
            .into_iter()
            .map(|(k, v)| (k, Value::from(v)))
            .collect(),
    )
}

fn component(value: &Value) -> Component<'_> {
    Component::new(value.as_str().expect("a name")).expect("one plain name")
}

fn kind_of(file: io::Result<fs::File>) -> io::Result<Value> {
    Ok(kind_name(fsx::fstat(&file?)?.kind()).into())
}

fn run(entries: &Value, operation: &str, args: &[Value]) -> Value {
    let (_dir, base) = fixture(entries);
    let dir = Dir::open(&base).unwrap();
    let name = || component(&args[0]);
    let private = Mode::from_raw_mode(0o600);
    let result = match operation {
        "path_kind" => {
            let kind = fsx::path_kind(&join(&base, args[0].as_str().unwrap()));
            return outcome(kind.map(|kind| kind.map(kind_name).into()));
        }
        "dir_open" => {
            let opened = Dir::open(&join(&base, args[0].as_str().unwrap()));
            return outcome(opened.map(|_| Value::Null));
        }
        "read_nofollow" => return outcome(kind_of(dir.read_nofollow(name()))),
        "stat_nofollow" => {
            let stat = dir.stat_nofollow(name());
            return outcome(stat.map(|stat| kind_name(stat.kind()).into()));
        }
        "same_file" => {
            let same = dir
                .stat_nofollow(component(&args[0]))
                .and_then(|a| Ok(a.same_file(&dir.stat_nofollow(component(&args[1]))?)));
            return outcome(same.map(Value::from));
        }
        "open_dir" => {
            let parts: Vec<_> = args[0].as_array().unwrap().iter().map(component).collect();
            let mode = args[1]
                .as_u64()
                .map(|m| Mode::from_raw_mode(m.try_into().unwrap()));
            Dir::open_under(&base, &parts, mode).map(|_| Value::Null)
        }
        "open_lockable" => kind_of(dir.open_lockable(name(), private)),
        "create_excl" => kind_of(dir.create_excl(name(), private)),
        "rename" => dir
            .rename(component(&args[0]), component(&args[1]))
            .map(|()| Value::Null),
        "unlink" => dir.unlink(name()).map(|()| Value::Null),
        other => panic!("unknown operation {other}"),
    };
    let Value::Object(mut map) = outcome(result) else {
        unreachable!()
    };
    map.insert("after".into(), snapshot(&base));
    Value::Object(map)
}

#[test]
fn fsx_cases_match_python() {
    // An open that waits on the FIFO would hang the test instead of failing,
    // so the cases run in a thread that has a minute, which names the case
    // it is in.
    let (done, finished) = mpsc::channel();
    let current = Arc::new(Mutex::new(String::new()));
    let running = Arc::clone(&current);
    let cases = thread::spawn(move || {
        let entries = rows("fsx.json")["fixture"]["expected"].clone();
        check("fsx.json", |operation, row| {
            if operation == "fixture" {
                return None;
            }
            *running.lock().unwrap() = row["args"].to_string();
            let args = row["args"].as_array().expect("arguments");
            // The generator passes the operation again as its first argument.
            assert_eq!(str_arg(row, 0), operation);
            Some(Ok(run(&entries, operation, &args[1..])))
        });
        done.send(()).unwrap();
    });
    match finished.recv_timeout(Duration::from_secs(60)) {
        Ok(()) => cases.join().unwrap(),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            std::panic::resume_unwind(cases.join().unwrap_err())
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            panic!("the case {} did not finish", current.lock().unwrap())
        }
    }
}

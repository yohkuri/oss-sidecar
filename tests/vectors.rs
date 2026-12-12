//! The cases in tests/vectors that `difftest/vectors.py` generates from the
//! Python reference, run against the ported functions. A file's operations
//! that are not ported yet are listed and skipped; an unknown one fails.

use std::ffi::OsStr;
use std::fmt::Write;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_sidecar::base::json::{self, Dumps, Value};
use oss_sidecar::base::{posix_path, shlex, text, which};

fn rows(file: &str) -> json::Map<String, Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors")
        .join(file);
    let data = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let Ok(Value::Object(rows)) = serde_json::from_slice(&data) else {
        panic!("{file}: not an object of cases");
    };
    rows
}

fn hex(value: &Value) -> Vec<u8> {
    let digits = value["hex"].as_str().expect("tagged bytes");
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).expect("hex digits"))
        .collect()
}

fn str_arg(row: &Value) -> &str {
    row["args"][0].as_str().expect("a string argument")
}

/// What a case expects: `Ok` with its value, or `Err` when Python raised.
fn expected(row: &Value) -> Result<&Value, ()> {
    match (row.get("expected"), row.get("error")) {
        (Some(value), None) => Ok(value),
        (None, Some(_)) => Err(()),
        _ => panic!("expected exactly one of expected or error in {row}"),
    }
}

/// Runs each case through `run` and reports every one that differs.
fn check(file: &str, run: impl Fn(&str, &Value) -> Option<Result<Value, ()>>) {
    let mut failures = Vec::new();
    let mut ran = 0;
    for (name, row) in rows(file) {
        let operation = row["operation"].as_str().expect("an operation");
        let Some(got) = run(operation, &row) else {
            continue;
        };
        ran += 1;
        let want = expected(&row);
        if got.as_ref().map_err(|_| ()) != want {
            failures.push(format!("{name} ({operation}): got {got:?}, want {want:?}"));
        }
    }
    assert!(ran > 0, "{file}: no case ran");
    assert!(failures.is_empty(), "{file}:\n{}", failures.join("\n"));
}

fn dumps_options(options: &Value) -> Dumps {
    let flag = |key: &str, default| {
        options
            .get(key)
            .map_or(default, |v| v.as_bool().expect("a bool"))
    };
    Dumps {
        ensure_ascii: flag("ensure_ascii", Dumps::DEFAULT.ensure_ascii),
        indent: options
            .get("indent")
            .map(|v| v.as_u64().expect("an indent") as usize),
        sort_keys: flag("sort_keys", Dumps::DEFAULT.sort_keys),
    }
}

#[test]
fn json_cases_match_python() {
    check("json.json", |operation, row| {
        let args = &row["args"];
        let raw = hex(&args[0]);
        let written = |value: Result<Value, json::Error>| {
            value
                .map(|v| Value::from(json::dumps(&v, Dumps::DEFAULT)))
                .map_err(|_| ())
        };
        Some(match operation {
            "loads_bytes" => written(json::loads_bytes(&raw)),
            "loads_text" => written(json::loads_text(&raw)),
            "dumps" => {
                let value = json::loads_bytes(&raw).expect("valid input");
                Ok(Value::from(json::dumps(&value, dumps_options(&args[1]))))
            }
            "float_repr" => {
                let bits: [u8; 8] = raw.try_into().expect("8 bytes");
                let value = Value::from(f64::from_be_bytes(bits));
                Ok(Value::from(json::dumps(&value, Dumps::DEFAULT)))
            }
            other => panic!("unknown operation {other}"),
        })
    });
}

#[test]
fn text_cases_match_python() {
    check("text.json", |operation, row| {
        Some(Ok(match operation {
            "splitlines" => Value::from(text::splitlines(str_arg(row))),
            "strip" => Value::from(text::strip(str_arg(row))),
            "one_line" => Value::from(text::one_line(str_arg(row))),
            "casefold" => Value::from(text::casefold(str_arg(row))),
            "nfc" => Value::from(text::nfc(str_arg(row))),
            "isspace" => {
                let spaces = (0..=0x10ffff_u32)
                    .filter(|&c| char::from_u32(c).is_some_and(text::is_space))
                    .map(Value::from)
                    .collect();
                Value::Array(spaces)
            }
            "bytes.strip" => {
                let raw = hex(&row["args"][0]);
                let stripped = text::strip_bytes(&raw);
                let mut digits = String::with_capacity(stripped.len() * 2);
                for b in stripped {
                    write!(digits, "{b:02x}").unwrap();
                }
                serde_json::json!({ "hex": digits })
            }
            // A str is UTF-8 here, so readable() would return it unchanged;
            // text that is not UTF-8 waits for the guard's port.
            "readable" | "readable_bytes" => return None,
            "shlex.quote" => Value::from(shlex::quote(str_arg(row))),
            "shlex.split" => {
                return Some(shlex::split(str_arg(row)).map(Value::from).map_err(drop));
            }
            other => panic!("unknown operation {other}"),
        }))
    });
}

/// A directory of its own in the system's temporary directory, removed when
/// dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("oss-sidecar-vectors-{}-{n}", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        Scratch(path)
    }

    fn path(&self) -> &str {
        self.0.to_str().expect("a UTF-8 temporary directory")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The working directory, changed for as long as this lives. Only the
/// `which` cases change it, and no other case in this file depends on it.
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

/// `realpath` of `path` among the fixture's symlinks, relative to the
/// fixture as the generator writes it.
fn realpath_among(path: &str, links: &Value) -> Result<Value, ()> {
    let dir = Scratch::new();
    let base = posix_path::realpath(dir.path()).expect("a readable directory");
    for (name, target) in links.as_object().expect("links") {
        let target = target.as_str().expect("a link target");
        symlink(target, posix_path::join(&base, name)).expect("a new link");
    }
    let real = posix_path::realpath(&posix_path::join(&base, path)).map_err(drop)?;
    posix_path::relpath(&real, &base)
        .map(Value::from)
        .map_err(drop)
}

/// `which` run from a directory made from the fixture's files: `exec` and
/// `file` with and without execute permission, `dir`, and symlinks.
fn which_among(command: &str, path: &str, files: &Value) -> Value {
    let dir = Scratch::new();
    for (name, kind) in files.as_object().expect("files") {
        let target = posix_path::join(dir.path(), name);
        fs::create_dir_all(posix_path::dirname(&target)).expect("a parent");
        match kind {
            Value::Object(link) => {
                symlink(link["link"].as_str().expect("a link target"), &target)
                    .expect("a new link");
            }
            Value::String(kind) if kind == "dir" => fs::create_dir(&target).expect("a new dir"),
            Value::String(kind) => {
                let mode = if kind == "exec" { 0o755 } else { 0o644 };
                fs::write(&target, b"").expect("a new file");
                fs::set_permissions(&target, fs::Permissions::from_mode(mode))
                    .expect("permissions");
            }
            other => panic!("unknown file kind {other}"),
        }
    }
    let _cwd = WorkingDir::enter(dir.path());
    Value::from(which::which(command, Some(OsStr::new(path))))
}

#[test]
fn path_cases_match_python() {
    check("paths.json", |operation, row| {
        let args = row["args"].as_array().expect("arguments");
        let arg = |i: usize| args[i].as_str().expect("a string argument");
        let result = |r: std::io::Result<String>| r.map(Value::from).map_err(drop);
        Some(match operation {
            "normpath" => Ok(Value::from(posix_path::normpath(arg(0)))),
            "dirname" => Ok(Value::from(posix_path::dirname(arg(0)))),
            "basename" => Ok(Value::from(posix_path::basename(arg(0)))),
            "split" => {
                let (head, tail) = posix_path::split(arg(0));
                Ok(Value::from(vec![head, tail]))
            }
            "isabs" => Ok(Value::from(posix_path::isabs(arg(0)))),
            "join" => {
                let joined = (1..args.len())
                    .fold(arg(0).to_owned(), |path, i| posix_path::join(&path, arg(i)));
                Ok(Value::from(joined))
            }
            "abspath" => result(posix_path::abspath(arg(0))),
            "relpath" => result(posix_path::relpath(arg(0), arg(1))),
            "expanduser" => result(posix_path::expanduser(arg(0), Some(OsStr::new(arg(1))))),
            "realpath" => realpath_among(arg(0), &args[1]),
            "which" => Ok(which_among(arg(0), arg(1), &args[2])),
            other => panic!("unknown operation {other}"),
        })
    });
}

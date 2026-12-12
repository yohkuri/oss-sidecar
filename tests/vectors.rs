//! The cases in tests/vectors that `difftest/vectors.py` generates from the
//! Python reference, run against the ported functions. A file's operations
//! that are not ported yet are listed and skipped; an unknown one fails.
//! The `which` cases are in tests/which_vectors.rs.

mod support;

use std::ffi::OsStr;
use std::fmt::Write;
use std::os::unix::fs::symlink;

use oss_sidecar::base::json::{self, Dumps, Value};
use oss_sidecar::base::{posix_path, shlex, text};
use support::{TestDir, check, hex, str_arg};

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
            "splitlines" => Value::from(text::splitlines(str_arg(row, 0))),
            "strip" => Value::from(text::strip(str_arg(row, 0))),
            "one_line" => Value::from(text::one_line(str_arg(row, 0))),
            "casefold" => Value::from(text::casefold(str_arg(row, 0))),
            "nfc" => Value::from(text::nfc(str_arg(row, 0))),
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
            "shlex.quote" => Value::from(shlex::quote(str_arg(row, 0))),
            "shlex.split" => {
                return Some(shlex::split(str_arg(row, 0)).map(Value::from).map_err(drop));
            }
            other => panic!("unknown operation {other}"),
        }))
    });
}

/// `realpath` of `path` among the fixture's symlinks, relative to the
/// fixture as the generator writes it.
fn realpath_among(path: &str, links: &Value) -> Result<Value, ()> {
    let dir = TestDir::new();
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

#[test]
fn path_cases_match_python() {
    check("paths.json", |operation, row| {
        let args = row["args"].as_array().expect("arguments");
        let arg = |i| str_arg(row, i);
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
            // Run by tests/which_vectors.rs, as it changes the working
            // directory.
            "which" => return None,
            other => panic!("unknown operation {other}"),
        })
    });
}

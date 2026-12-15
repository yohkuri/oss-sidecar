//! The cases in tests/vectors that `difftest/vectors.py` generates from the
//! Python reference, run against the ported functions. A file's operations
//! that are not ported yet are listed and skipped; an unknown one fails.
//! The `which` cases are in tests/which_vectors.rs.

mod support;

use std::ffi::OsStr;
use std::fmt::Write;
use std::os::unix::fs::symlink;

use oss_sidecar::agents::Agent;
use oss_sidecar::base::json::{self, Dumps, Value};
use oss_sidecar::base::{posix_path, shlex, text};
use oss_sidecar::cli::setup;
use oss_sidecar::manifest::{self, Handoff, Manifest};
use oss_sidecar::modules::{handoff, translations};
use oss_sidecar::prelude;
use oss_sidecar::public::{RepoId, matches, parse_public, parse_url};
use support::{TestDir, check, hex, str_arg};

fn dumps_options(options: &Value) -> Dumps {
    let flag = |key: &str, default| {
        options
            .get(key)
            .map_or(default, |v| v.as_bool().expect("a bool"))
    };
    Dumps {
        ensure_ascii: flag("ensure_ascii", Dumps::DEFAULT.ensure_ascii),
        pretty: match options.get("indent") {
            None => false,
            Some(indent) => {
                assert_eq!(
                    indent.as_u64(),
                    Some(2),
                    "the tool indents by 2 or not at all"
                );
                true
            }
        },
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
fn name_cases_match_python() {
    check("names.json", |operation, row| {
        assert_eq!(operation, "note_name");
        Some(Ok(Value::from(handoff::note_name(str_arg(row, 0)))))
    });
}

#[test]
fn translation_cases_match_python() {
    check("translations.json", |operation, row| {
        Some(Ok(match operation {
            "translation_name" => {
                let name = translations::translation_name(str_arg(row, 0), str_arg(row, 1));
                Value::from(name)
            }
            "placement" => {
                let docs = row["args"][0].as_array().expect("documents").iter();
                let docs: Vec<&str> = docs.map(|doc| doc.as_str().expect("a path")).collect();
                let ignore_case = row["args"][2].as_bool().expect("a flag");
                let limit = row["args"][3].as_u64().expect("a length") as usize;
                let problems =
                    translations::placement_problems(&docs, str_arg(row, 1), ignore_case, limit);
                problems
                    .into_iter()
                    .map(|(doc, why)| (doc, Value::from(why)))
                    .collect()
            }
            other => panic!("unknown operation {other}"),
        }))
    });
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

fn agent_named(name: &str) -> Agent {
    Agent::ALL
        .into_iter()
        .find(|agent| agent.name() == name)
        .unwrap_or_else(|| panic!("no agent {name}"))
}

#[test]
fn registration_cases_match_python() {
    check("registration.json", |operation, row| {
        let arg = |i| str_arg(row, i);
        // The executable as the snippet writes it, from the home of the case.
        let exe = |i| prelude::word(arg(i), row["home"].as_str().expect("a home"));
        let text = match operation {
            "prelude.agent" => prelude::agent(agent_named(arg(0)), arg(1), &exe(2)),
            "setup" => setup::snippet(agent_named(arg(0)), &exe(1)) + "\n",
            "git_guard" => prelude::git_guard(arg(0), &exe(1)),
            "setup_git" => {
                let scripts = row["args"][1].as_bool().expect("a bool");
                setup::git_config(&exe(0), scripts) + "\n"
            }
            "chained_pre_push" => prelude::chained_pre_push(&exe(0)),
            "print_setup_git" => {
                // The prefix names the new command: an allowed difference (X3).
                let stderr = setup::old_git(&exe(0));
                let stderr = stderr.strip_prefix("oss-").expect("the new name");
                let stdout = setup::git_config(&exe(0), true) + "\n";
                return Some(Ok(serde_json::json!({"stdout": stdout, "stderr": stderr})));
            }
            other => panic!("unknown operation {other}"),
        };
        Some(Ok(Value::from(text)))
    });
}

fn repo_value(id: &RepoId) -> Value {
    serde_json::json!({"host": id.host, "path": id.path, "ssh": id.ssh})
}

#[test]
fn public_cases_match_python() {
    check("public.json", |operation, row| {
        Some(Ok(match operation {
            "parse_public" => row["args"][0]
                .as_str()
                .and_then(parse_public)
                .as_ref()
                .map_or(Value::Null, repo_value),
            "parse_url" => parse_url(str_arg(row, 0))
                .as_ref()
                .map_or(Value::Null, repo_value),
            "matches" => {
                let public = parse_public(str_arg(row, 0)).expect("a public repository");
                let aliases = &row["args"][2];
                let resolve = |host: &str| {
                    Ok(aliases.get(host).map(|real| {
                        let port = real[1].as_u64().expect("a port");
                        (real[0].as_str().expect("a host").to_owned(), port as u16)
                    }))
                };
                Value::Bool(matches(&public, str_arg(row, 1), resolve).unwrap())
            }
            other => panic!("unknown operation {other}"),
        }))
    });
}

/// The TOML data the generator writes as `{"entries": [[key, value], ...]}`,
/// which keeps the keys' order.
fn toml_table(value: &Value) -> toml::Table {
    let entries = value["entries"].as_array().expect("entries");
    entries
        .iter()
        .map(|entry| {
            (
                entry[0].as_str().expect("a key").to_owned(),
                toml_value(&entry[1]),
            )
        })
        .collect()
}

fn toml_value(value: &Value) -> toml::Value {
    match value {
        Value::Bool(b) => toml::Value::Boolean(*b),
        Value::Number(n) => toml::Value::Integer(n.as_i64().expect("an integer")),
        Value::String(s) => toml::Value::String(s.clone()),
        Value::Array(items) => toml::Value::Array(items.iter().map(toml_value).collect()),
        Value::Object(_) => toml::Value::Table(toml_table(value)),
        Value::Null => panic!("TOML has no null"),
    }
}

/// The fields of Python's `Manifest` dataclass. [`Handoff`] folds in
/// `has_handoff`, which Python takes from whether `[handoff]` is a table.
fn manifest_value(m: &Manifest, has_handoff: bool) -> Value {
    let handoff = match &m.handoff {
        Handoff::On(settings) => serde_json::json!({
            "max_section_lines": settings.max_section_lines,
            "sections": settings.sections,
        }),
        Handoff::Off | Handoff::PathOnly => Value::Null,
    };
    let translations = m
        .translations
        .as_ref()
        .map(|t| serde_json::json!({"lang": t.lang, "suffix": t.suffix}));
    let invalid = m
        .invalid
        .iter()
        .map(|(name, reason)| ((*name).to_owned(), Value::from(*reason)))
        .collect();
    let fields = [
        ("guard_forbid", Value::from(m.guard_forbid.clone())),
        ("handoff", handoff),
        ("has_handoff", Value::from(has_handoff)),
        ("invalid", Value::Object(invalid)),
        ("path", Value::from(m.path.clone())),
        ("public", repo_value(&m.public)),
        ("translations", Value::from(translations)),
        ("unknown_keys", Value::from(m.unknown_keys.clone())),
        ("version", Value::from(m.version)),
    ];
    Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

#[test]
fn manifest_cases_match_python() {
    check("manifest.json", |operation, row| {
        assert_eq!(operation, "validate", "unknown operation");
        let data = toml_table(&row["args"][0]);
        Some(match manifest::validate(&data, str_arg(row, 1)) {
            Ok(m) => {
                let has_handoff = data.get("handoff").is_some_and(toml::Value::is_table);
                // Only a newer manifest shows the note of a `[handoff]` it
                // does not read.
                let path_only = m.newer() && has_handoff;
                assert_eq!(m.handoff == Handoff::PathOnly, path_only, "{row}");
                Ok(manifest_value(&m, has_handoff))
            }
            Err(e) => {
                let want = row["error"]["message"].as_str();
                assert_eq!(Some(e.to_string().as_str()), want, "{row}");
                Err(())
            }
        })
    });
}

//! The cases in tests/vectors that `difftest/vectors.py` generates from the
//! Python reference, run against the ported functions. A file's operations
//! that are not ported yet are listed and skipped; an unknown one fails.

use std::fmt::Write;
use std::path::Path;

use oss_sidecar::base::json::{self, Dumps, Value};
use oss_sidecar::base::text;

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
            // Ported with the shlex module.
            "shlex.quote" | "shlex.split" => return None,
            other => panic!("unknown operation {other}"),
        }))
    });
}

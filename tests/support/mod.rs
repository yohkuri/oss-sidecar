//! What the tests that run tests/vectors share: reading the cases and
//! comparing them, and the temporary directories of the library's own unit
//! tests.

#![allow(dead_code)]

use std::path::Path;
use std::process::{Child, Output};
use std::time::{Duration, Instant};

use oss_sidecar::base::json::{self, Value};

pub mod fresh;
pub mod hook;
pub mod linked;
#[path = "../../src/base/testdir.rs"]
mod testdir;
pub mod translated;

#[allow(unused_imports)]
pub use testdir::{TestDir, executable, fifo, file, mode, names};

/// The number that a script of the test writes to `file`, once it has.
pub fn written(file: &str) -> i32 {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        if let Ok(number) = text.trim().parse() {
            return number;
        }
        assert!(Instant::now() < end, "nothing written to {file}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether the process `pid` is gone, waiting a while for it to go.
pub fn gone(pid: i32) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        // SAFETY: a plain system call; signal 0 only checks.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Sends SIGINT as a terminal does, to the whole group of `child`, which it
/// leads.
pub fn ctrl_c(child: &Child) {
    kill(child, libc::SIGINT);
}

/// Sends `signal` to the group that `child` leads.
fn kill(child: &Child, signal: i32) {
    // SAFETY: a plain system call on the group of a child not yet reaped.
    assert_eq!(unsafe { libc::killpg(child.id() as i32, signal) }, 0);
}

/// What `child`, which leads its group, left once it ended, which must be
/// `within` that time.
pub fn ended(mut child: Child, within: Duration) -> Output {
    let end = Instant::now() + within;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > end {
            kill(&child, libc::SIGKILL);
            child.wait().unwrap();
            panic!("still running after {within:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

/// The cases of a file in tests/vectors, by name.
pub fn rows(file: &str) -> json::Map<String, Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors")
        .join(file);
    let data = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let Ok(Value::Object(rows)) = serde_json::from_slice(&data) else {
        panic!("{file}: not an object of cases");
    };
    rows
}

/// Bytes, which the generator writes as `{"hex": ...}`.
pub fn hex(value: &Value) -> Vec<u8> {
    let digits = value["hex"].as_str().expect("tagged bytes");
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).expect("hex digits"))
        .collect()
}

/// The case's argument `i`, which is a string.
pub fn str_arg(row: &Value, i: usize) -> &str {
    row["args"][i].as_str().expect("a string argument")
}

/// What a case expects: `Ok` with its value, or `Err` when Python raised.
pub fn expected(row: &Value) -> Result<&Value, ()> {
    match (row.get("expected"), row.get("error")) {
        (Some(value), None) => Ok(value),
        (None, Some(_)) => Err(()),
        _ => panic!("expected exactly one of expected or error in {row}"),
    }
}

/// Runs each case through `run` and reports every one that differs.
pub fn check(file: &str, run: impl Fn(&str, &Value) -> Option<Result<Value, ()>>) {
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

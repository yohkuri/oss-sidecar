//! An environment as the callers pass it: names and their values.

use std::ffi::{OsStr, OsString};

/// The value of `name` in `env`. A name given twice has its last value, as
/// in the environment of a child started with `env`.
pub fn var<'a>(env: &'a [(OsString, OsString)], name: &str) -> Option<&'a OsStr> {
    let found = env.iter().rfind(|(key, _)| key == name);
    found.map(|(_, value)| value.as_os_str())
}

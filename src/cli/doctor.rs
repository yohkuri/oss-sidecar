//! `doctor`: checks what the tool relies on, and changes nothing of it. Only
//! `--global` so far, which asks no Git.

use std::env;

use super::{Printed, Result};
use crate::doctor::global;
use crate::report::Report;

pub(super) fn run() -> Result<Printed> {
    let env: Vec<_> = env::vars_os().collect();
    let mut report = Report::new();
    global::check(&env, &mut report)?;
    Ok(report.into())
}

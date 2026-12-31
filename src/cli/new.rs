//! `new`: creates a sidecar from a template beside the checkout, and links
//! it.

use std::env;

use super::link::{linked, toplevel};
use super::{Printed, Result, with_git_writing};
use crate::base::posix_path;
use crate::link::new::{self, Wanted};
use crate::manifest;
use crate::report::Report;

/// Creates the sidecar of the checkout at `checkout`, as `wanted`.
pub(super) fn run(checkout: &str, wanted: Wanted) -> Result<Printed> {
    with_git_writing(|git, _| {
        let top = toplevel(git, checkout)?;
        if manifest::present(&top) {
            return Err(format!("{top} is a sidecar, not a checkout").into());
        }
        let home = posix_path::home(env::var_os("HOME").as_deref())?;
        let mut report = Report::new();
        let made = new::new(git, &home, &top, wanted, &mut report);
        Ok(linked("new", made, report))
    })
}

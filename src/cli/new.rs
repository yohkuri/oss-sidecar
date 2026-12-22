//! `new`: creates a sidecar from a template beside the checkout, and links
//! it.

use std::env;

use super::link::{note_trust, toplevel};
use super::{Printed, Result, with_git_writing};
use crate::base::posix_path;
use crate::git::Git;
use crate::link::new::{self, Outcome};
use crate::manifest;
use crate::report::Report;

/// Creates the sidecar of the checkout at `checkout`, named `name`, for the
/// public ID `public`, from the personal template `template`, when they are
/// given.
pub(super) fn run(
    checkout: &str,
    name: Option<&str>,
    public: Option<&str>,
    template: Option<&str>,
) -> Result<Printed> {
    with_git_writing(|git, _| {
        let top = checkout_root(git, checkout)?;
        let home = posix_path::expanduser("~", env::var_os("HOME").as_deref())?;
        let mut report = Report::new();
        Ok(
            match new::new(git, &home, &top, name, public, template, &mut report)? {
                Outcome::Linked(worktrees) => {
                    note_trust(&worktrees, &mut report);
                    report.into()
                }
                // After what was done until then.
                Outcome::Unlinked(why) => Printed::failed("new", report, &*why),
            },
        )
    })
}

/// The root of the checkout at `start`, which must not be a sidecar.
pub(super) fn checkout_root(git: &Git, start: &str) -> Result<String> {
    let top = toplevel(git, start)?;
    if manifest::present(&top) {
        return Err(format!("{top} is a sidecar, not a checkout").into());
    }
    Ok(top)
}

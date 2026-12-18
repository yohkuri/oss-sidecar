//! `unlink`: takes the link away, with what the tool made in the clone.

use std::env;

use super::{Printed, Result, with_git_writing, worktree_root};
use crate::base::posix_path;
use crate::link::unlink;
use crate::report::Report;

/// Unlinks the clone of the worktree it runs in, or with `dry_run` tells
/// what it would do.
pub(super) fn run(dry_run: bool) -> Result<Printed> {
    with_git_writing(|git, cwd| {
        let top = worktree_root(git, cwd)?;
        let home = posix_path::expanduser("~", env::var_os("HOME").as_deref())?;
        let mut report = Report {
            dry_run,
            ..Report::new()
        };
        match unlink::unlink(git, &home, &top, &mut report) {
            Ok(()) => Ok(report.into()),
            // After what was done until then.
            Err(why) => Ok(Printed::failed("unlink", report, &*why)),
        }
    })
}

//! `unlink`: takes the link away, with what the tool made in the clone.

use std::env;

use super::{Printed, Result, told, with_git_writing};
use crate::base::posix_path;
use crate::link::unlink;
use crate::report::Report;

/// Unlinks the clone of the worktree it runs in, or with `dry_run` tells
/// what it would do.
pub(super) fn run(dry_run: bool) -> Result<Printed> {
    with_git_writing(|git, cwd| {
        let Some(top) = git.toplevel(cwd)? else {
            return Err(format!("{cwd} is not inside a Git working tree").into());
        };
        let home = posix_path::expanduser("~", env::var_os("HOME").as_deref())?;
        let mut report = Report {
            dry_run,
            ..Report::new()
        };
        match unlink::unlink(git, &home, &top, &mut report) {
            Ok(()) => Ok(report.into()),
            Err(why) => {
                // After what was done until then.
                let mut printed = Printed::from(report);
                printed.stderr = told("unlink", &*why);
                printed.status = 2;
                Ok(printed)
            }
        }
    })
}

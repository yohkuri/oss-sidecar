//! `unlink`: takes the link away, with what the tool made in the clone.

use super::{Printed, Result, checkout_root, home, with_git_writing};
use crate::link::unlink;
use crate::report::Report;

/// Unlinks the clone of the worktree it runs in, or with `dry_run` tells
/// what it would do.
pub(super) fn run(dry_run: bool) -> Result<Printed> {
    with_git_writing(|git, cwd| {
        let instead = format!(
            "; run {} unlink in the checkout that is linked to it",
            crate::NAME
        );
        let top = checkout_root(git, cwd, &instead)?;
        let mut report = Report {
            dry_run,
            ..Report::new()
        };
        match unlink::unlink(git, &home()?, &top, &mut report) {
            Ok(()) => Ok(report.into()),
            // After what was done until then.
            Err(why) => Ok(Printed::failed("unlink", report, &*why)),
        }
    })
}

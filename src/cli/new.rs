//! `new`: creates a sidecar from a template beside the main checkout, and
//! links it.

use super::link::linked;
use super::{Printed, Result, checkout_root, directory, home, with_git_writing};
use crate::link::new::{self, Wanted};
use crate::report::Report;

/// Creates the sidecar of the checkout at `checkout`, as `wanted`.
pub(super) fn run(checkout: &str, wanted: Wanted) -> Result<Printed> {
    with_git_writing(|git, _| {
        let top = checkout_root(git, directory(checkout)?, "")?;
        let mut report = Report::new();
        let made = new::new(git, &home()?, &top, wanted, &mut report);
        Ok(linked("new", made, report))
    })
}

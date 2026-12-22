//! `adopt`: adds a manifest to a sidecar built by hand, and links it.

use std::env;

use super::link::linked;
use super::new::checkout_root;
use super::{Printed, Result, with_git_writing};
use crate::base::posix_path;
use crate::link::adopt;
use crate::report::Report;

/// Adopts the sidecar at `store` for the checkout at `checkout`, with the
/// public ID `public` and the modules of the personal template `template`,
/// when they are given.
pub(super) fn run(
    store: &str,
    checkout: &str,
    public: Option<&str>,
    template: Option<&str>,
) -> Result<Printed> {
    with_git_writing(|git, _| {
        let top = checkout_root(git, checkout)?;
        let home = posix_path::expanduser("~", env::var_os("HOME").as_deref())?;
        let mut report = Report::new();
        let adopted = adopt::adopt(git, &home, store, &top, public, template, &mut report);
        Ok(linked("adopt", adopted, report))
    })
}

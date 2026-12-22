//! `handoff`: the check of the current branch's note, and the lint of all.

use super::roots::{Place, checked_link, place};
use super::{Result, module, with_git};
use crate::manifest::{self, Handoff, HandoffSettings, Manifest};
use crate::modules::handoff;
use crate::report::Report;

/// `handoff check`: how fresh the note of the worktree's branch is.
pub(super) fn check() -> Result<Report> {
    with_git(|git, cwd| {
        let Place::Checkout { top, linked } = place(git, cwd)? else {
            return Err(
                "handoff check compares a note with a worktree; run it in a linked checkout".into(),
            );
        };
        let target = checked_link(git, &linked, &top)?.target;
        settings(&target.manifest)?;
        let mut report = Report::new();
        handoff::check(git, &top, &target.store, &mut report)?;
        Ok(report)
    })
}

/// `handoff lint`: the form of every note, from the sidecar or a linked
/// checkout.
pub(super) fn lint() -> Result<Report> {
    with_git(|git, cwd| {
        let (store, manifest) = match place(git, cwd)? {
            Place::Sidecar(top) => {
                let manifest = manifest::load(&top)?;
                (top, manifest)
            }
            Place::Checkout { top, linked } => {
                let target = checked_link(git, &linked, &top)?.target;
                (target.store, target.manifest)
            }
        };
        let mut report = Report::new();
        handoff::lint_all(git, &store, settings(&manifest)?, &mut report);
        Ok(report)
    })
}

/// What `[handoff]` says, which must be there and valid.
fn settings(manifest: &Manifest) -> Result<&HandoffSettings> {
    let table = match &manifest.handoff {
        Handoff::On(settings) => Some(settings),
        Handoff::Off | Handoff::PathOnly => None,
    };
    module(manifest, "handoff", "notes", table)
}

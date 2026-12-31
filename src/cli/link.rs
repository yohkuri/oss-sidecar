//! `link`: creates the connection between a checkout and its sidecar, or
//! repairs it.

use std::env;

use super::{Printed, Result, checkout_root, directory, home, sidecar_root, with_git_writing};
use crate::codex::trust;
use crate::link::connect::{self, To};
use crate::report::Report;

/// Links `checkout`, or without one, the checkout it runs in.
pub(super) fn run(checkout: Option<&str>) -> Result<Printed> {
    with_git_writing(|git, cwd| {
        let (store, start) = match checkout {
            Some(path) => (sidecar_root(git, cwd)?, directory(path)?),
            None => (None, cwd),
        };
        let name = crate::NAME;
        let instead = format!("; to link one to it, run {name} link <checkout> there");
        let top = checkout_root(git, start, &instead)?;
        let to = store.as_deref().map_or(To::Linked, To::Sidecar);
        let mut report = Report::new();
        let done = connect::link(git, &home()?, to, &top, &mut report);
        Ok(linked("link", done, report))
    })
}

/// What `command` prints once it linked `worktrees`, or once an error stopped
/// it after what `report` holds.
pub(super) fn linked(command: &str, worktrees: Result<Vec<String>>, mut report: Report) -> Printed {
    match worktrees {
        Ok(worktrees) => {
            note_trust(&worktrees, &mut report);
            report.into()
        }
        Err(why) => Printed::failed(command, report, &*why),
    }
}

/// Whether Codex trusts each worktree, and what that enables. The tool never
/// grants trust, nor asks for it.
fn note_trust(worktrees: &[String], report: &mut Report) {
    let env: Vec<_> = env::vars_os().collect();
    let config = match trust::load(&env) {
        // Codex does not start there either.
        Ok(None) | Err(trust::Error::NoHome(_)) => return,
        Err(e) => {
            let why = "so whether Codex trusts the checkout is not known";
            return report.add("note", format!("codex: {e}, {why}"));
        }
        Ok(Some(config)) => config,
    };
    for note in config.notes(worktrees) {
        report.add("note", note);
    }
}

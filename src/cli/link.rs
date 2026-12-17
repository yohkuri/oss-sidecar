//! `link`: creates the connection between a checkout and its sidecar, or
//! repairs it.

use std::env;
use std::path::Path;

use super::{Printed, Result, told, with_git_writing};
use crate::base::posix_path;
use crate::base::shlex::quote;
use crate::codex::trust;
use crate::git::Git;
use crate::link::connect;
use crate::report::Report;
use crate::{locate, manifest};

/// Links `checkout`; without one, the checkout it runs in, or when that is
/// the sidecar, the one checkout that a search finds.
pub(super) fn run(checkout: Option<&str>, allow_name: bool) -> Result<Printed> {
    with_git_writing(|git, cwd| {
        let here = git.toplevel(cwd)?;
        let in_sidecar = here.as_deref().is_some_and(manifest::present);
        let top = match (checkout, &here) {
            (Some(path), _) => toplevel(git, path)?,
            (None, Some(store)) if in_sidecar => match search(git, store)? {
                Ok(only) => toplevel(git, &only)?,
                Err(unsettled) => return Ok(unsettled),
            },
            (None, Some(top)) => top.clone(),
            (None, None) => return Err(format!("{cwd} is not inside a Git working tree").into()),
        };
        if manifest::present(&top) {
            let name = crate::NAME;
            let why =
                format!("{top} is a sidecar, not a checkout; to link it, run {name} link there");
            return Err(why.into());
        }
        let store = here.filter(|_| in_sidecar);
        let home = posix_path::expanduser("~", env::var_os("HOME").as_deref())?;
        let mut report = Report::new();
        match connect::link(git, &home, store.as_deref(), &top, allow_name, &mut report) {
            Ok(worktrees) => {
                note_trust(&worktrees, &mut report);
                Ok(report.into())
            }
            Err(why) => {
                // After what was done until then.
                let mut printed = Printed::from(report);
                printed.stderr = told("link", &*why);
                printed.status = 2;
                Ok(printed)
            }
        }
    })
}

/// The root of the working tree at `start`. The system follows a `..` after
/// a symlink, so the path stays as it was given.
fn toplevel(git: &Git, start: &str) -> Result<String> {
    if !Path::new(start).is_dir() {
        return Err(format!("{start} is not a directory").into());
    }
    match git.toplevel(start)? {
        Some(top) => Ok(top),
        None => Err(format!("{start} is not inside a Git working tree").into()),
    }
}

/// The one checkout that a search from the sidecar at `store` finds, or what
/// to tell the user otherwise.
fn search(git: &Git, store: &str) -> Result<std::result::Result<String, Printed>> {
    let public = manifest::load(store)?.public;
    let mut lines = Vec::new();
    let found = locate::matching(git, store, &public, &mut lines)?;
    if let [only] = found.as_slice() {
        return Ok(Ok(only.clone()));
    }
    let name = crate::NAME;
    if found.is_empty() {
        let how = format!("run {name} link <checkout> with its path");
        lines.push(format!("{name} link: found no checkout of {public}; {how}"));
    } else {
        let count = found.len();
        lines.push(format!(
            "{name} link: found {count} checkouts of {public}; run one of these"
        ));
        let commands = found
            .iter()
            .map(|top| format!("  {name} link {}", quote(top)));
        lines.extend(commands);
    }
    Ok(Err(Printed {
        stderr: lines.iter().map(|line| super::line(line)).collect(),
        status: 2,
        ..Printed::default()
    }))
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
    for top in worktrees {
        let decision = config.decide(top);
        report.add("note", trust::note(top, decision.as_ref()));
    }
}

//! `doctor`: checks what the tool relies on, and changes nothing of it.

use std::env;
use std::ffi::OsString;

use super::{Printed, Result, home, with_git};
use crate::NAME;
use crate::doctor::{checkout, git_hooks, global, sidecar};
use crate::git::Git;
use crate::prelude::STORE_KEY;
use crate::report::Report;
use crate::{manifest, ownership};

/// What the working directory is in.
enum Place {
    Sidecar,
    /// The worktree with this root, of a clone that the guard checks.
    Clone(String),
    Elsewhere,
    Unknown,
}

/// Checks the sidecar or the linked checkout that holds the working
/// directory, and with `hooks`, the hooks in the user's own configuration,
/// from anywhere.
pub(super) fn run(hooks: bool) -> Result<Printed> {
    with_git(|git, cwd| {
        let home = home()?;
        let env: Vec<_> = env::vars_os().collect();
        let mut report = Report::new();
        let place = check_place(git, &env, cwd, &home, &mut report).unwrap_or_else(|why| {
            let why = format!("{cwd}: whether it is linked is unknown; {why}");
            report.unchecked("unchecked", why);
            Place::Unknown
        });
        let guarded = match &place {
            // Whatever is wrong with its link, and with the hooks in its own
            // config too.
            Place::Clone(top) => Some(top.as_str()),
            Place::Elsewhere if !hooks => {
                let why =
                    "is neither a sidecar nor a linked checkout; --global checks only the hooks";
                return Err(format!("{cwd} {why}").into());
            }
            _ => hooks.then_some("/"),
        };
        if let Some(cwd) = guarded {
            git_hooks::check(git, cwd, &home, &mut report);
        }
        if hooks {
            global::check(&env, &home, &mut report);
        }
        Ok(report.into())
    })
}

/// Checks what holds `cwd`, if that is anything of the tool's, but for the
/// guard's hooks.
fn check_place(
    git: &Git,
    env: &[(OsString, OsString)],
    cwd: &str,
    home: &str,
    report: &mut Report,
) -> Result<Place> {
    let Some(top) = git.toplevel(cwd)? else {
        return Ok(Place::Elsewhere);
    };
    if manifest::present(&top) {
        sidecar::check(git, &top, report);
        let note = format!(
            "this is the sidecar; run {NAME} doctor in a linked checkout to check its link"
        );
        report.add("note", note);
        return Ok(Place::Sidecar);
    }
    if let Some(linked) = git.config_get(&top, STORE_KEY)? {
        checkout::check(git, env, &top, &linked, home, report);
        return Ok(Place::Clone(top));
    }
    let common_dir = git.common_dir(&top)?;
    if !ownership::any(&common_dir).map_err(|e| format!("{common_dir}: {e}"))? {
        // Shown only with the hooks' findings, which alone may be all ok.
        let note = format!(
            "{top}: not linked, so there is no link to check; to link it, run {NAME} link with \
             its path in its sidecar"
        );
        report.add("note", note);
        return Ok(Place::Elsewhere);
    }
    let why = format!(
        "{top}: not linked, but ownership records remain: an unlink did not finish, and the \
         guard keeps checking this clone; run {NAME} unlink again"
    );
    report.problem("unfinished", why);
    Ok(Place::Clone(top))
}

//! `doctor`: checks what the tool relies on, and changes nothing of it.

use std::env;

use super::{Printed, Result, run_with_git};
use crate::NAME;
use crate::base::posix_path::{basename, expanduser};
use crate::doctor::{git_hooks, global, sidecar, toplevel};
use crate::git::{self, Git, environment};
use crate::link::{self, connect::ALLOW_KEY};
use crate::prelude::STORE_KEY;
use crate::report::Report;
use crate::{manifest, ownership};

/// What the working directory is in.
#[derive(PartialEq)]
enum Place {
    Sidecar,
    /// A clone that the guard checks.
    Clone,
    Elsewhere,
    Unknown,
}

/// Checks the sidecar or the linked checkout that holds the working
/// directory, and with `hooks`, the hooks in the user's own configuration,
/// from anywhere.
pub(super) fn run(hooks: bool) -> Result<Printed> {
    // Whatever repository the environment names, and fetching nothing.
    run_with_git(environment(), |git, cwd| {
        let env: Vec<_> = env::vars_os().collect();
        let home = expanduser("~", env::var_os("HOME").as_deref())?;
        let mut report = Report::new();
        let place = check_place(git, cwd, &home, &mut report).unwrap_or_else(|why| {
            let why = format!("{cwd}: whether it is linked is unknown; {why}");
            report.unchecked("unchecked", why);
            Place::Unknown
        });
        if place == Place::Elsewhere && !hooks {
            let why = "is neither a sidecar nor a linked checkout; --global checks only the hooks";
            return Err(format!("{cwd} {why}").into());
        }
        if hooks {
            global::check(&env, &home, &mut report)?;
            // A clone's were checked there, with those of its own config.
            if place != Place::Clone {
                check_guard(git, "/", &home, &mut report);
            }
        }
        Ok(report.into())
    })
}

/// Checks what holds `cwd`, if that is anything of the tool's.
fn check_place(git: &Git, cwd: &str, home: &str, report: &mut Report) -> Result<Place> {
    let Some(top) = toplevel(git, cwd)? else {
        return Ok(Place::Elsewhere);
    };
    if manifest::present(&top) {
        sidecar::check(git, &top, manifest::load(&top), report);
        let note = format!(
            "this is the sidecar; run {NAME} doctor in a linked checkout to check its link"
        );
        report.add("note", note);
        return Ok(Place::Sidecar);
    }
    if let Some(linked) = git.config_get(&top, STORE_KEY)? {
        check_linked(git, &top, &linked, home, report);
        return Ok(Place::Clone);
    }
    let common_dir = git.common_dir(&top)?;
    if ownership::any(&common_dir).map_err(|e| format!("{common_dir}: {e}"))? {
        let why = format!(
            "{top}: not linked, but ownership records remain: an unlink did not finish, and the \
             guard keeps checking this clone; run {NAME} unlink again"
        );
        report.problem("unfinished", why);
        check_guard(git, &top, home, report);
        return Ok(Place::Clone);
    }
    Ok(Place::Elsewhere)
}

/// Checks the worktree at `top`, whose link is `linked`, and the sidecar
/// that it leads to. The guard runs whatever is wrong with the link.
fn check_linked(git: &Git, top: &str, linked: &str, home: &str, report: &mut Report) {
    let found = link::resolve_linked(git, home, linked, top);
    match &found {
        Ok(found) => {
            let store = &found.target.store;
            report.add("ok", format!("the link to {store}"));
            if let Err(why) = check_allowed_name(git, top, [store, linked], report) {
                report.unchecked("unchecked", format!("{ALLOW_KEY}: {why}"));
            }
        }
        Err(why) => {
            let why = format!(
                "the link does not check out: {why}; hooks inject nothing and repair nothing \
                 until it does"
            );
            report.unchecked("failed", why);
        }
    }
    check_guard(git, top, home, report);
    if let Ok(found) = found {
        let target = found.target;
        sidecar::check(git, &target.store, Ok(target.manifest), report);
    }
}

/// Notes a name of the sidecar's directory, which the guard has from
/// `paths`, that it does not look for in the clone.
fn check_allowed_name(
    git: &Git,
    top: &str,
    paths: [&str; 2],
    report: &mut Report,
) -> std::result::Result<(), git::Error> {
    let allowed = git.config_get(top, ALLOW_KEY)?;
    let names = paths.map(|path| basename(path.trim_end_matches('/')));
    if let Some(allowed) = allowed.filter(|allowed| names.contains(&allowed.as_str())) {
        let note = format!(
            "the guard does not look for the sidecar's directory name {allowed} in this clone \
             ({ALLOW_KEY}), but still for its path and for the words in [guard] forbid"
        );
        report.add("note", note);
    }
    Ok(())
}

/// Checks the guard's hooks as Git has them in `cwd`.
fn check_guard(git: &Git, cwd: &str, home: &str, report: &mut Report) {
    if let Err(why) = git_hooks::check(git, cwd, home, report) {
        let why = format!("git: whether it runs the guard is unknown; {why}");
        report.unchecked("unchecked", why);
    }
}

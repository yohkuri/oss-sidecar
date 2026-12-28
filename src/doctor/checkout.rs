//! Whether a checkout is connected to its sidecar.

use std::ffi::OsString;

use super::{codex, connection, sidecar};
use crate::NAME;
use crate::approval::{self, SCRIPTS};
use crate::git::Git;
use crate::link::{self, connect::ALLOW_KEY};
use crate::manifest::{self, Handoff, Manifest};
use crate::modules::guard::directory_name;
use crate::modules::{handoff, translations};
use crate::public::PROVISIONAL_KEY;
use crate::report::Report;

/// Checks the worktree at `top`, whose link is `linked`, and the sidecar
/// that it leads to, for the user whose environment is `env` and home
/// directory `home`.
pub fn check(
    git: &Git,
    env: &[(OsString, OsString)],
    top: &str,
    linked: &str,
    home: &str,
    report: &mut Report,
) {
    let resolved = link::resolve_linked(git, home, linked, top, None);
    let (link::Target { store, manifest }, common_dir) = match resolved {
        Ok(found) => (found.target, found.common_dir),
        Err(why) => {
            // The guard goes on without a sidecar that is not there.
            let gone = matches!(why, link::Error::Manifest(manifest::Error::Unreadable(_)));
            let guard = match gone {
                true => "",
                false => ", and the guard stops every commit and push",
            };
            let next = link::mend(git, linked, top, &why);
            let next = next.map_or_else(String::new, |next| format!(". To mend it, {next}"));
            let why = format!(
                "the link does not check out: {why}; hooks inject nothing and repair nothing \
                 until it does{guard}{next}"
            );
            return report.unchecked("failed", why);
        }
    };
    report.add("ok", format!("the link to {store}"));
    check_provisional(git, top, report);
    check_allowed_name(git, top, [&store, linked], report);
    match connection::check(git, home, top, &store, report) {
        Ok(worktrees) => codex::check(git, env, &worktrees, &store, report),
        Err(why) => {
            let why = format!("{top}: the rest of the connection is not checked; {why}");
            report.unchecked("unchecked", why);
        }
    }
    sidecar::check(git, &store, report);
    for name in SCRIPTS {
        check_script(&store, &common_dir, name, report);
    }
    check_branches(git, top, &store, &manifest, report);
}

/// Checks the sidecar's hook script `name`, and the copy of it that the user
/// approved for the clone.
fn check_script(store: &str, common_dir: &str, name: &str, report: &mut Report) {
    let offered = match approval::offered(store, name) {
        Ok(offered) => offered,
        Err(why) => {
            let why = format!(
                "{why}; {NAME} approve refuses it, and an earlier approval stays in force while a \
                 regular file is there"
            );
            return report.problem("unusable", why);
        }
    };
    let approved = match approval::approved(common_dir, name) {
        Ok(approved) => approved,
        Err(why) => {
            let path = approval::approved_path(common_dir, name);
            return report.unchecked("unchecked", format!("{path}: {why}"));
        }
    };
    let path = approval::offered_path(store, name);
    match (offered, approved) {
        (None, None) => {}
        (None, Some(_)) => {
            let why = "gone, so what was approved is no longer in force";
            let why = format!("{path}: {why}; {NAME} approve removes the copy");
            report.add("note", why);
        }
        (Some(_), None) => {
            let why = "not approved in this clone, so hooks do not run it";
            report.problem("unapproved", format!("{path}: {why}; run {NAME} approve"));
        }
        (Some(offered), Some(approved)) if offered.as_bytes() != approved => {
            let why = "changed since it was approved; only the approved version is in force";
            report.problem("unapproved", format!("{path}: {why}; run {NAME} approve"));
        }
        (Some(_), Some(_)) => report.add("ok", format!("{path}, as approved")),
    }
}

/// Notes a link that holds, without a remote to compare, by what `link` was
/// told of the checkout.
fn check_provisional(git: &Git, top: &str, report: &mut Report) {
    match git.remotes(top) {
        Ok(remotes) if remotes.is_empty() => {
            let why = format!(
                "{top}: no remote yet, so the link holds by {PROVISIONAL_KEY}; once there is \
                 one, a remote has to match"
            );
            report.add("provisional", why);
        }
        Ok(_) => {}
        Err(why) => {
            let why = format!("{top}: whether it has a remote is unknown; {why}");
            report.unchecked("unchecked", why);
        }
    }
}

/// Checks what the sidecar keeps for each branch of the clone, as its
/// `manifest` says.
fn check_branches(git: &Git, top: &str, store: &str, manifest: &Manifest, report: &mut Report) {
    let notes = matches!(manifest.handoff, Handoff::On(_));
    let settings = manifest.translations.as_ref();
    if !notes && settings.is_none() {
        return;
    }
    let live = match handoff::branch_note_names(git, top) {
        Ok(live) => Some(live),
        Err(why) => {
            let why = format!("{store}: whether each note and set has a branch is unknown; {why}");
            report.unchecked("unchecked", why);
            None
        }
    };
    if notes && let Some(live) = &live {
        handoff::report_unmatched(store, live, report);
    }
    if let Some(settings) = settings {
        translations::check(git, top, store, settings, live.as_ref(), report);
    }
}

/// Notes a name of the sidecar's directory, which the guard has from
/// `paths`, that it does not look for in the clone.
fn check_allowed_name(git: &Git, top: &str, paths: [&str; 2], report: &mut Report) {
    match git.config_get(top, ALLOW_KEY) {
        Ok(Some(allowed)) if paths.map(directory_name).contains(&allowed.as_str()) => {
            let note = format!(
                "the guard does not look for the sidecar's directory name {allowed} in this clone \
                 ({ALLOW_KEY}), but still for its path and for the words in [guard] forbid"
            );
            report.add("note", note);
        }
        Ok(_) => {}
        Err(why) => report.unchecked("unchecked", format!("{ALLOW_KEY}: {why}")),
    }
}

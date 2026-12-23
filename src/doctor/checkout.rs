//! Whether a checkout is connected to its sidecar.

use super::sidecar;
use crate::git::Git;
use crate::link::{self, connect::ALLOW_KEY};
use crate::modules::guard::directory_name;
use crate::report::Report;

/// Checks the worktree at `top`, whose link is `linked`, and the sidecar
/// that it leads to. `home` is the user's home directory.
pub fn check(git: &Git, top: &str, linked: &str, home: &str, report: &mut Report) {
    let store = match link::resolve_linked(git, home, linked, top) {
        Ok(found) => found.target.store,
        Err(why) => {
            let why = format!(
                "the link does not check out: {why}; hooks inject nothing and repair nothing \
                 until it does"
            );
            return report.unchecked("failed", why);
        }
    };
    report.add("ok", format!("the link to {store}"));
    check_allowed_name(git, top, [&store, linked], report);
    sidecar::check(git, &store, report);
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

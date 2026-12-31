//! What `doctor` checks, from Python's `doctor`: a linked checkout
//! ([`checkout`]) with what connects its worktrees ([`connection`]) and what
//! Codex loads there ([`codex`]), the sidecar ([`sidecar`]), and the hooks
//! registered in Git ([`git_hooks`]) and with the agents ([`global`]).

pub mod checkout;
pub mod codex;
pub mod connection;
pub mod git_hooks;
pub mod global;
pub mod sidecar;
mod visibility;

use std::collections::BTreeSet;

use crate::NAME;
use crate::base::shlex::quote;
use crate::fsx::same_path;
use crate::report::Report;

/// Notes each of `exes`, which the registered hooks of `name` run, that is not
/// the executable that runs now, such as an older one left in another
/// directory.
fn note_others(name: &str, mut exes: Vec<String>, report: &mut Report) {
    let this = std::env::current_exe().ok();
    let Some(this) = this.as_ref().and_then(|this| this.to_str()) else {
        return;
    };
    let mut seen = BTreeSet::new();
    exes.retain(|exe| seen.insert(exe.clone()) && same_path(this, exe).is_ok_and(|same| !same));
    let this = quote(this);
    for exe in exes {
        let why = format!(
            "{name}: its hooks run {exe}, which is not this {NAME}; if it is an older one, \
             update it, or register this one with {NAME} setup {name} --exe {this}"
        );
        report.add("note", why);
    }
}

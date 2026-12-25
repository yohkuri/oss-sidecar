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

use crate::NAME;
use crate::base::shlex::quote;
use crate::fsx::same_path;
use crate::report::Report;

/// The executables that registered hooks run and that are not the one that
/// runs now, such as an older one left in another directory.
#[derive(Default)]
struct Others(Vec<String>);

impl Others {
    /// Adds `exe` unless it is the one that runs now, or that cannot be told.
    fn add(&mut self, exe: &str) {
        let runs = std::env::current_exe().ok();
        let same = runs
            .as_ref()
            .and_then(|runs| same_path(runs.to_str()?, exe).ok());
        if same == Some(false) && !self.0.iter().any(|known| known == exe) {
            self.0.push(exe.to_owned());
        }
    }

    /// Notes each of them for the hooks of `name`.
    fn note(self, name: &str, report: &mut Report) {
        let this = std::env::current_exe().unwrap_or_default();
        let this = this.to_string_lossy();
        let this = quote(&this);
        for exe in self.0 {
            let why = format!(
                "{name}: its hooks run {exe}, which is not this {NAME}; if it is an older one, \
                 update it, or register this one with {NAME} setup {name} --exe {this}"
            );
            report.add("note", why);
        }
    }
}

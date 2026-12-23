//! What `doctor` checks, from Python's `doctor`: the sidecar ([`sidecar`]),
//! and the hooks registered in Git ([`git_hooks`]) and with the agents
//! ([`global`]). Of the connection in a checkout, only the link so far.

pub mod git_hooks;
pub mod global;
pub mod sidecar;

use crate::git::{self, Call, Git};

/// The root of the worktree that holds `cwd`, as [`Git::toplevel`] finds it,
/// but a config that Git cannot read is an error, not the lack of a
/// worktree.
pub fn toplevel(git: &Git, cwd: &str) -> Result<Option<String>, git::Error> {
    let top = git.toplevel(cwd)?;
    if top.is_none() {
        git.run(&["config", "--list", "--name-only"], cwd, Call::CHECKED)?;
    }
    Ok(top)
}

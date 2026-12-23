//! What `doctor` checks, from Python's `doctor`: the sidecar ([`sidecar`]),
//! and the hooks registered in Git ([`git_hooks`]) and with the agents
//! ([`global`]). Of the connection in a checkout, only the link so far.

pub mod git_hooks;
pub mod global;
pub mod sidecar;

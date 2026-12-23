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

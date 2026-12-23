//! What `doctor` checks, from Python's `doctor`: a linked checkout
//! ([`checkout`]) with what connects its worktrees ([`connection`]), the
//! sidecar ([`sidecar`]), and the hooks registered in Git ([`git_hooks`])
//! and with the agents ([`global`]). Of Codex, it does not check yet what it
//! trusts and may write.

pub mod checkout;
pub mod connection;
pub mod git_hooks;
pub mod global;
pub mod sidecar;

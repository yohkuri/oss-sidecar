//! What `doctor` checks, from Python's `doctor`: a linked checkout
//! ([`checkout`]), of whose connection only the link so far, the sidecar
//! ([`sidecar`]), and the hooks registered in Git ([`git_hooks`]) and with
//! the agents ([`global`]).

pub mod checkout;
pub mod git_hooks;
pub mod global;
pub mod sidecar;

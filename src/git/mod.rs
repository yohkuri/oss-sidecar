//! The git command line, from Python's `git` module.
//!
//! The runner, how the tool starts Git and what it makes of the result, and
//! the questions callers ported so far ask Git. The rest come with the
//! callers that ask them.

mod remote;
mod run;

#[cfg(test)]
pub(crate) mod fixture;
#[cfg(test)]
pub(crate) use remote::tests as remote_tests;

pub use remote::{SSH_PORT, SSH_TIMEOUT};
pub use run::{Call, Error, Git, decode};

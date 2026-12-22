//! The git command line, from Python's `git` module.
//!
//! The runner, how the tool starts Git and what it makes of the result, and
//! the questions callers ported so far ask Git. The rest come with the
//! callers that ask them.

mod branches;
mod changes;
mod marker;
mod paths;
mod remote;
mod repo;
mod run;
mod stash;
mod worktree;

#[cfg(test)]
pub(crate) mod fixture;

pub use changes::Changes;
pub use marker::{git_dir_from_marker, nearest_dot_git};
pub use paths::{IgnoreRule, status_paths};
pub use remote::{SSH_PORT, SSH_TIMEOUT};
pub use repo::is_object_id;
pub use run::{Call, Error, Git, decode, environment};
pub use worktree::{NoWorktree, Worktree};

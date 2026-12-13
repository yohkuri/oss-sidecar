//! The git command line, from Python's `git` module.
//!
//! For now this is the runner alone: how the tool starts Git and what it
//! makes of the result. The questions it asks Git come with the callers
//! that ask them.

mod run;

pub use run::{Call, Error, Git, decode};

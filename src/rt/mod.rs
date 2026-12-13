//! What a call needs at run time beyond its files: the deadline and the
//! child processes it bounds.

pub mod deadline;
pub mod proc;

pub use deadline::{Deadline, Expired};

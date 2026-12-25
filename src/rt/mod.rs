//! What a call needs at run time beyond its files: the deadline and the
//! child processes it bounds.

pub mod deadline;
pub mod interrupt;
pub mod proc;
pub mod watch;

pub use deadline::{Deadline, Expired};

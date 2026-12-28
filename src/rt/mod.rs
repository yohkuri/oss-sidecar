//! What a call needs at run time beyond its files: the deadline, the child
//! processes it bounds, and the user's answer.

pub mod ask;
pub mod deadline;
pub mod interrupt;
pub mod proc;
pub mod script;
pub mod watch;

pub use deadline::{Deadline, Expired};

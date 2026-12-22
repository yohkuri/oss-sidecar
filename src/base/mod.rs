//! The parts of Python's behavior that the tool's files and output depend on,
//! written once so that the rest of the code does not name Python.
//!
//! Paths that are not UTF-8 are not supported: text here is `str`, and the
//! callers report such a path as an error before it gets this far.

pub mod digest;
pub mod env;
pub mod json;
pub mod posix_path;
pub mod shlex;
pub mod text;
pub mod toml;
pub mod which;

#[cfg(test)]
pub(crate) mod testdir;

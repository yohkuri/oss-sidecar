//! The Rust implementation of oss-sidecar, ported from the Python one in
//! `src/oss_sidecar`, which stays the reference until the port is accepted.

// Hooks fail open and the CLI exits 2 by catching panics, which an aborting
// build cannot do.
#[cfg(panic = "abort")]
compile_error!("oss-sidecar must be built with panic = \"unwind\"");

pub mod agents;
pub mod base;
pub mod cli;
pub mod fsx;
pub mod git;
pub mod manifest;
pub mod markdown;
pub mod modules;
pub mod prelude;
pub mod public;
pub mod report;
pub mod rt;

/// The program name, the first word of `--version`.
pub const NAME: &str = "oss-sidecar";

/// The package version, the second word of `--version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What `--version` prints, without the newline.
pub fn version_line() -> String {
    format!("{NAME} {VERSION}")
}

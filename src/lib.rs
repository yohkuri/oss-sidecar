//! The Rust implementation of oss-sidecar, ported from the Python one in
//! `src/oss_sidecar`, which is still the one shipped. What the port keeps of
//! the Python version is under Implementation in docs/design.md.

// Hooks fail open and the CLI exits 2 by catching panics, which an aborting
// build cannot do.
#[cfg(panic = "abort")]
compile_error!("oss-sidecar must be built with panic = \"unwind\"");

pub mod agents;
pub mod base;
pub mod cli;
pub mod codex;
pub mod connection;
pub mod doctor;
pub mod fsx;
pub mod git;
pub mod github;
pub mod hook;
pub mod link;
pub mod locate;
pub mod manifest;
pub mod markdown;
pub mod modules;
pub mod ownership;
pub mod prelude;
pub mod public;
pub mod report;
pub mod rt;
pub mod visibility;

/// The program name, the first word of `--version`.
pub const NAME: &str = "oss-sidecar";

/// The package version, the second word of `--version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

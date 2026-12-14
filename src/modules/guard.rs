//! The guard that Git's hooks start: Python's `modules.guard`. Only what
//! `setup` registers so far.

/// The hooks the guard registers, in the order `setup git` prints them.
pub const EVENTS: [&str; 4] = ["pre-commit", "pre-merge-commit", "commit-msg", "pre-push"];

/// The start of the name of each config-based hook the guard registers.
pub const HOOK_PREFIX: &str = "oss-sidecar-";

/// The first Git that runs hooks named in its config.
pub const CONFIG_HOOKS: (u32, u32) = (2, 54);

/// Whether a Git of `version` runs hooks named in its config.
pub fn supports_config_hooks((major, minor, _): (u32, u32, u32)) -> bool {
    (major, minor) >= CONFIG_HOOKS
}

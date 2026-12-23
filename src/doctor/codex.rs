//! What Codex loads in the worktrees of a clone, and what it may write there,
//! as far as the user's `config.toml` tells. See "Codex write access" in
//! docs/design.md.

use std::ffi::OsString;

use crate::NAME;
use crate::base::posix_path::{dirname, join};
use crate::codex::trust::{self, Config};
use crate::connection::codex;
use crate::git::Git;
use crate::report::Report;

/// Checks the worktrees at `tops`, linked to the sidecar at `store`, for the
/// user whose environment is `env`.
pub fn check(
    git: &Git,
    env: &[(OsString, OsString)],
    tops: &[String],
    store: &str,
    report: &mut Report,
) {
    let config = match trust::load(env) {
        // Codex has never run here.
        Ok(None) => return,
        Ok(Some(config)) => Some(config),
        Err(e) => {
            let why = format!(
                "codex: {e}, so what it trusts is not known, and {NAME} codex does not work"
            );
            report.unchecked("unchecked", why);
            None
        }
    };
    if let Some(config) = &config {
        for note in config.notes(tops) {
            report.add("note", note);
        }
    }
    let mut granted = false;
    for top in tops {
        match check_layers(git, config.as_ref(), top, store, report) {
            Ok(grants) => granted |= grants,
            Err(e) => {
                let why = format!("{top}: what Codex loads there is not known; {e}");
                report.unchecked("unchecked", why);
            }
        }
    }
    if let Some(config) = config.filter(|_| granted) {
        note_roots(&config, report);
    }
}

/// Tells of what each `.codex/` in the worktree at `top` holds but the
/// tool's. Returns whether Codex loads the tool's `config.toml` there, or
/// will once `link` has made it.
fn check_layers(
    git: &Git,
    config: Option<&Config>,
    top: &str,
    store: &str,
    report: &mut Report,
) -> Result<bool, Box<dyn std::error::Error>> {
    let trusts = |dir: &str| config.is_some_and(|config| config.trusts(dir, top));
    let mut grants = trusts(top);
    for mut found in git.directories(top, codex::NAME)? {
        let path = join(top, &found.path);
        let dir = dirname(&path);
        let root = dir == top;
        if root {
            if !found.tracked {
                // Checked with the other items.
                continue;
            }
            // `link` writes nothing beside what the branch tracks, but may
            // have before.
            let own = codex::is_config(top, store)
                .map_err(|e| format!("{}: {e}", join(top, codex::CONFIG_PATH)))?;
            found
                .untracked
                .retain(|file| !own || file != codex::CONFIG_PATH);
            grants &= own;
        }
        let trusted = trusts(dir);
        if found.tracked && trusted {
            let why = format!(
                "{path}/: the current branch tracks it, and Codex trusts it, so sessions \
                 started in {dir} or below load it; review it, and start Codex with {NAME} codex \
                 to have it write to the sidecar"
            );
            report.add("loaded", why);
        }
        if let Some((file, others)) = found.untracked.split_first() {
            let more = match others.len() {
                0 => String::new(),
                more => format!(" and {more} more there"),
            };
            let loads = match trusted {
                true => "Codex without it loads what is there",
                false => "Codex without it loads what is there if it trusts the checkout",
            };
            let why = format!(
                "{}{more}: not tracked, so {NAME} codex refuses to start in {dir} or below, and \
                 {loads}; move it out, or commit it if the project needs it",
                join(top, file)
            );
            let state = if root { "foreign" } else { "nested" };
            match trusted {
                true => report.problem(state, why),
                false => report.add("note", why),
            }
        }
    }
    Ok(grants)
}

/// Notes what comes of the user's own permissions where Codex loads the
/// tool's `.codex/config.toml`.
fn note_roots(config: &Config, report: &mut Report) {
    let (path, own) = (&config.path, codex::CONFIG_PATH);
    if config.permissions {
        let why = format!(
            "codex: {path} sets default_permissions, with which the writable_roots in {own} do \
             not count; {NAME} codex adds the sidecar with --add-dir"
        );
        report.add("note", why);
    } else if config.roots {
        let why = format!(
            "codex: where it is trusted, {own} takes the place of the writable_roots in {path}; \
             add those a session needs with --add-dir"
        );
        report.add("note", why);
    }
}

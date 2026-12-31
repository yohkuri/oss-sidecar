//! What Codex loads in the worktrees of a clone, and what it may write there,
//! as far as the user's `config.toml` tells. See "Codex write access" in
//! docs/design.md.

use std::ffi::OsString;

use crate::NAME;
use crate::base::posix_path::{dirname, join};
use crate::codex::trust::{self, Config};
use crate::connection::codex;
use crate::git::{self, Git};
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
        Ok(Some(config)) => {
            for note in config.notes(tops) {
                report.add("note", note);
            }
            Some(config)
        }
        Err(e) => {
            let why = format!(
                "codex: {e}, so what it trusts is not known, and {NAME} codex does not work"
            );
            report.unchecked("unchecked", why);
            None
        }
    };
    for top in tops {
        if let Err(e) = check_layers(git, config.as_ref(), top, store, report) {
            let why = format!("{top}: what Codex loads there is not known; {e}");
            report.unchecked("unchecked", why);
        }
    }
    if let Some(config) = config {
        let loads = |top: &String| config.trusts(top, top) && holds_own(top, store);
        if tops.iter().any(loads) {
            note_roots(&config, report);
        }
    }
}

/// Tells of what each `.codex/` in the worktree at `top` holds but the
/// tool's.
fn check_layers(
    git: &Git,
    config: Option<&Config>,
    top: &str,
    store: &str,
    report: &mut Report,
) -> Result<(), git::Error> {
    let trusts = |dir: &str| config.is_some_and(|config| config.trusts(dir, top));
    for mut found in git.directories(top, codex::NAME)? {
        let path = join(top, &found.path);
        let dir = dirname(&path);
        let root = dir == top;
        if root {
            if !found.tracked {
                // Told of with the other items, unless Git does not ignore
                // it, which they tell instead.
                continue;
            }
            // `link` writes nothing beside what the branch tracks, but may
            // have before.
            if holds_own(top, store) {
                found.untracked.retain(|file| file != codex::CONFIG_PATH);
            }
        }
        let trusted = trusts(dir);
        if found.tracked && trusted {
            // It refuses to start while there are others, told of below.
            let start = match found.untracked.is_empty() {
                true => {
                    format!(", and start Codex with {NAME} codex to have it write to the sidecar")
                }
                false => String::new(),
            };
            let why = format!(
                "{path}/: the current branch tracks it, and Codex trusts it, so sessions \
                 started in {dir} or below load it; review it{start}"
            );
            report.add("loaded", why);
        }
        if let Some((file, others)) = found.untracked.split_first() {
            let more = match others.len() {
                0 => String::new(),
                more => format!(" and {more} more there"),
            };
            let only = match trusted {
                true => "",
                false => " if it trusts it there",
            };
            let why = format!(
                "{}{more}: not tracked, so {NAME} codex refuses to start in {dir} or below, and \
                 Codex without it loads what is there{only}; move it out, or, if the project \
                 needs it there, run: command codex",
                join(top, file)
            );
            match (trusted, root) {
                (true, true) => report.problem("foreign", why),
                (true, false) => report.problem("nested", why),
                (false, _) => report.add("note", why),
            }
        }
    }
    Ok(())
}

/// Whether the worktree at `top` holds the `config.toml` that the tool writes.
/// One that does not read is taken for another's, and told of as such.
fn holds_own(top: &str, store: &str) -> bool {
    codex::is_config(top, store).unwrap_or(false)
}

/// Notes what comes of the user's own permissions where Codex loads the
/// tool's `.codex/config.toml`.
fn note_roots(config: &Config, report: &mut Report) {
    let (path, own) = (&config.path, codex::CONFIG_PATH);
    if config.sets_permissions {
        let why = format!(
            "codex: {path} sets default_permissions, with which the writable_roots in {own} do \
             not count; {NAME} codex adds the sidecar with --add-dir"
        );
        report.add("note", why);
    } else if config.lists_roots {
        let why = format!(
            "codex: where it is trusted, {own} takes the place of the writable_roots in {path}; \
             add those a session needs with --add-dir"
        );
        report.add("note", why);
    }
}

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

/// Checks the worktrees at `tops`, linked to one sidecar, for the user whose
/// environment is `env`.
pub fn check(git: &Git, env: &[(OsString, OsString)], tops: &[String], report: &mut Report) {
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
        match check_layers(git, config.as_ref(), top, report) {
            Ok(grants) => granted |= grants,
            Err(e) => {
                let why = format!("{top}: where it has a {} is not known; {e}", codex::PATH);
                report.unchecked("unchecked", why);
            }
        }
    }
    if let Some(config) = config.filter(|_| granted) {
        note_roots(&config, report);
    }
}

/// Tells of each `.codex/` in the worktree at `top` but the tool's. Returns
/// whether Codex loads the tool's there, or will once `link` has made it.
fn check_layers(
    git: &Git,
    config: Option<&Config>,
    top: &str,
    report: &mut Report,
) -> Result<bool, git::Error> {
    let trusts = |dir: &str| config.is_some_and(|config| config.trusts(dir, top));
    let mut grants = trusts(top);
    for found in git.directories(top, codex::NAME)? {
        let path = join(top, &found.path);
        let dir = dirname(&path);
        // What is not tracked at the root was checked with the other items.
        if dir != top && found.untracked {
            let why = format!(
                "{path}/: not tracked, so {NAME} codex refuses to start in {dir} or below; \
                 without it, Codex loads it there if it trusts the checkout"
            );
            match trusts(dir) {
                true => report.problem("nested", why),
                false => report.add("note", why),
            }
        } else if found.tracked && trusts(dir) {
            let why = format!(
                "{path}/: the current branch tracks it, and Codex trusts it, so sessions \
                 started in {dir} or below load it; review it, and start Codex with {NAME} codex \
                 to have it write to the sidecar"
            );
            report.add("loaded", why);
        }
        grants &= dir != top || !found.tracked;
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

//! Whether the sidecar itself is in order, and stays private.

use crate::NAME;
use crate::base::posix_path::join;
use crate::connection::gemini;
use crate::connection::standing::{STATE, Standing, TRANSLATIONS, each};
use crate::fsx::{Found, read_regular, same_path};
use crate::git::Git;
use crate::hook::{LOG_NAME, session, session_start};
use crate::manifest::{self, Manifest};
use crate::report::Report;
use crate::visibility::{self, State};

/// Checks the sidecar at `store`. Where a check gets no answer, the others
/// go on.
pub fn check(git: &Git, store: &str, report: &mut Report) {
    let translations = match manifest::load(store) {
        Ok(manifest) => {
            check_manifest(&manifest, report);
            manifest.translations.is_some()
        }
        Err(why) => {
            report.unchecked("invalid", why.to_string());
            false
        }
    };
    check_config(store, report);
    // Else Git may answer for a repository that holds it.
    let no_root = match git.toplevel_or_failure(store) {
        Ok(Some(top)) if same_path(&top, store).unwrap_or(false) => None,
        Ok(_) => Some("it is not the root of a Git working tree".to_owned()),
        Err(why) => Some(why.to_string()),
    };
    if let Some(why) = no_root {
        let why = format!("{store}: nothing that takes Git is checked; {why}");
        return report.unchecked("unchecked", why);
    }
    if check_directories(git, store, translations, report) {
        check_log(store, report);
    }
    check_changes(git, store, report);
    check_visibility(git, store, report);
}

fn check_manifest(manifest: &Manifest, report: &mut Report) {
    let path = &manifest.path;
    if let Err(why) = manifest.require_supported() {
        let why = format!(
            "{why}. Until then hooks run no module but the guard and repair nothing, and link \
             refuses"
        );
        report.problem("upgrade", why);
    } else {
        for key in &manifest.unknown_keys {
            report.problem(
                "unknown",
                format!("{path}: unknown key {key}; hooks ignore it"),
            );
        }
    }
    for (module, reason) in &manifest.invalid {
        let then = match *module {
            "guard" => "the guard stops every commit, and every push that does more than delete",
            _ => "hooks turn the module off",
        };
        let why = format!("{path}: [{module}] {reason}; {then}, and link refuses");
        report.problem("invalid", why);
    }
    if manifest.problems().is_empty() && manifest.unknown_keys.is_empty() {
        report.add("ok", path);
    }
}

/// Whether each agent gets the content of `config.md`.
fn check_config(store: &str, report: &mut Report) {
    let config = gemini::target(store);
    let size = match std::fs::metadata(&config) {
        Ok(found) if found.is_file() => found.len(),
        other => {
            let why = other.map_or_else(|e| e.to_string(), |_| "not a regular file".to_owned());
            let why = format!("{config}: {why}; agents are pointed at it");
            return report.problem("missing", why);
        }
    };
    let too_long = gemini::size_problem(&config, size);
    let path_only = session_start::read_inline(&config).err();
    if too_long.is_none() && path_only.is_none() {
        report.add("ok", config.as_str());
    }
    if let Some(why) = too_long {
        report.problem("too-long", why);
    }
    if let Some(why) = path_only {
        let why = format!("{config}: {why}; Codex gets its path, not its content");
        report.problem("path-only", why);
    }
}

/// Whether the tool may write in the sidecar's directories, that of its
/// `translations` only where it keeps any. Returns whether `.state/` is one
/// where hooks log.
fn check_directories(git: &Git, store: &str, translations: bool, report: &mut Report) -> bool {
    let standings = each(git, store, [STATE, TRANSLATIONS]);
    let [state, kept] = match standings {
        Ok(standings) => standings.map(|standing| standing == Standing::Ignored),
        Err(why) => {
            let why =
                format!("{store}: whether it ignores its private directories is unknown; {why}");
            report.unchecked("unchecked", why);
            return false;
        }
    };
    let mut unusable = |directory: &str, then: &str| {
        let why = format!(
            "{store}/{directory}: not an ignored, untracked directory in the sidecar; {then}"
        );
        report.problem("not-ignored", why);
    };
    if !state {
        let then = "hooks keep no state there, so they tell nothing of the handoff note, \
                    uncommitted changes or translations after a session's start, and log no \
                    failure; those logged before are not shown here, and link moves nothing \
                    aside into it";
        unusable(STATE.item, then);
    }
    if translations && !kept {
        let then = format!("{NAME} tr records, promotes and prunes nothing until it is");
        unusable(TRANSLATIONS.item, &then);
    }
    state
}

/// The failures that hooks logged, one a line, until the user deletes them.
fn check_log(store: &str, report: &mut Report) {
    let name = join(session::STATE, LOG_NAME);
    let path = join(store, &name);
    let log = match read_regular(store, &name) {
        Ok(Found::File(log)) => log,
        // Hooks write to no other.
        Ok(Found::Missing | Found::Other) => return,
        Err(why) => return report.unchecked("unchecked", format!("{path}: {why}")),
    };
    let log = String::from_utf8_lossy(&log);
    let failures: Vec<&str> = log.lines().filter(|line| !line.trim().is_empty()).collect();
    if let Some(last) = failures.last() {
        let count = failures.len();
        let why =
            format!("{path}: {count} hook failure(s), the last: {last}; delete the file once read");
        report.problem("logged", why);
    }
}

/// Whether what steers sessions is as it was committed.
fn check_changes(git: &Git, store: &str, report: &mut Report) {
    match session_start::uncommitted(git, store) {
        Ok(changed) if changed.is_empty() => {}
        Ok(changed) => {
            let why = format!(
                "{store}: uncommitted changes to {}; they steer later sessions, so review them",
                changed.join(", ")
            );
            report.problem("uncommitted", why);
        }
        Err(why) => {
            let why =
                format!("{store}: whether config.md or the manifest has changes is unknown; {why}");
            report.unchecked("unchecked", why);
        }
    }
}

/// Whether what the sidecar pushes to is private.
fn check_visibility(git: &Git, store: &str, report: &mut Report) {
    for finding in visibility::check(git, store) {
        match finding.state {
            State::Private => report.add("ok", finding.message),
            State::NotPrivate => report.problem("not-private", finding.message),
            State::Unchecked => report.unchecked("unchecked", finding.message),
        }
    }
}

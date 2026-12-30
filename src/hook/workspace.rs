//! The linked worktree a hook call is about, Python's `hook_workspace`.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use super::translations::time_for;
use super::{Call, PREFIX, Result};
use crate::NAME;
use crate::base::env::var;
use crate::base::posix_path::{self, join, realpath};
use crate::codex::trust::{self, Level};
use crate::connection::codex;
use crate::git::{self, Git};
use crate::link::{self, Linked};
use crate::modules::handoff;
use crate::prelude::STORE_KEY;
use crate::rt::Expired;

/// The session state's key for the tracked `.codex/` last warned of, by
/// worktree.
pub(super) const TRACKED_TOLD: &str = "codex-tracked";
/// The time that asking for the name of the branch may take.
const NAME_LIMIT: Duration = Duration::from_secs(1);

/// The user's home directory, as `HOME` in `env` gives it.
pub(super) fn home(env: &[(OsString, OsString)]) -> Result<String> {
    Ok(posix_path::home(var(env, "HOME"))?)
}

/// The real paths of the files among `written`, once each, that `wanted`
/// takes; a relative one is from the first of `candidates`, or else `cwd`.
pub(super) fn written_files(
    written: &[&str],
    candidates: &[String],
    cwd: &str,
    wanted: impl Fn(&str) -> bool,
) -> Vec<String> {
    let base = candidates.first().map_or(cwd, String::as_str);
    let mut found = Vec::new();
    for path in written {
        if let Ok(real) = realpath(&join(base, path))
            && wanted(&real)
            && !found.contains(&real)
        {
            found.push(real);
        }
    }
    found
}

/// The link of a clone, unchecked, and the worktree it was found from.
pub(super) struct Found {
    /// The worktree's root.
    pub top: String,
    /// The worktree's own Git directory.
    pub git_dir: String,
    /// The clone's common Git directory.
    pub common_dir: String,
    pub linked: String,
}

/// The first of `candidates` inside a worktree whose clone has a link of
/// its own. The link is read first, so that an unlinked directory costs one
/// Git command.
pub(super) fn find_link(git: &Git, candidates: &[String]) -> Result<Option<Found>> {
    for directory in candidates {
        let Some(linked) = link_in(git, directory)? else {
            continue;
        };
        if let Some([top, git_dir, common_dir]) = git.find_worktree(directory)? {
            return Ok(Some(Found {
                top,
                git_dir,
                common_dir,
                linked,
            }));
        }
    }
    Ok(None)
}

/// The link of the first of `candidates` whose clone has one of its own,
/// unchecked.
pub(super) fn first_link(git: &Git, candidates: &[String]) -> Result<Option<String>> {
    for directory in candidates {
        if let Some(linked) = link_in(git, directory)? {
            return Ok(Some(linked));
        }
    }
    Ok(None)
}

/// The link of the clone that the directory `directory` is in, if it has
/// one of its own.
fn link_in(git: &Git, directory: &str) -> Result<Option<String>> {
    if !Path::new(directory).is_dir() {
        return Ok(None);
    }
    // Outside a repository, or with a config Git cannot read, there is no
    // link to go by.
    let args = ["config", "--local", "--get", STORE_KEY];
    Ok(git.find_text(&args, directory)?)
}

/// The link `found`, checked; None, with a notice, when it does not check
/// out.
pub(super) fn verify(
    call: &mut Call,
    git: &Git,
    home: &str,
    found: &Found,
) -> Result<Option<Linked>> {
    let common_dir = Some(found.common_dir.as_str());
    match link::resolve_linked(git, home, &found.linked, &found.top, common_dir) {
        Ok(linked) => Ok(Some(linked)),
        Err(link::Error::Git(e)) => Err(e.into()),
        Err(_) => {
            call.notices.push(format!(
                "{PREFIX}the link of this checkout does not check out; run `{NAME} doctor`."
            ));
            Ok(None)
        }
    }
}

/// The warning, if any, for a current branch that tracks `.codex/` in a
/// checkout Codex trusts; None when it could not be told, so that what was
/// told before stands. Starts Git only where Codex trusts the checkout.
pub(super) fn tracked_warning(
    git: &Git,
    top: &str,
    env: &[(OsString, OsString)],
) -> Result<Option<Vec<String>>> {
    let config = match trust::load(env) {
        Ok(Some(config)) => config,
        Ok(None) => return Ok(Some(Vec::new())),
        // Which .codex/ Codex loads is not known; doctor says why.
        Err(_) => return Ok(None),
    };
    let Some(decision) = config.decide(top).filter(|d| d.level == Level::Trusted) else {
        return Ok(Some(Vec::new()));
    };
    match git.tracked_among(top, &[codex::NAME]) {
        Ok(tracked) if tracked.is_empty() => Ok(Some(Vec::new())),
        Ok(_) => {
            // By name, so that another branch that tracks its own is told of too.
            // The one checked out, not the one a rebase or bisect started from.
            let found = time_for(git, NAME_LIMIT, NAME_LIMIT).map(|timeout| {
                let call = git::Call {
                    timeout: Some(timeout),
                    ..git::Call::UNCHECKED
                };
                git.run(&["symbolic-ref", "-q", "HEAD"], top, call)
            });
            let at = match found {
                Some(Ok(found)) if found.code == 0 => {
                    let name = String::from_utf8_lossy(&found.stdout);
                    format!("the branch {}", handoff::branch_name(name.trim_end()))
                }
                Some(Ok(found)) if found.code == 1 => "the detached HEAD".to_owned(),
                // Told all the same.
                _ => "the current branch".to_owned(),
            };
            let (path, key) = (join(top, codex::NAME), decision.key);
            Ok(Some(vec![format!(
                "{PREFIX}{at} tracks {path}/, and Codex trusts {key}, so Codex sessions load it; \
                 the tool never overwrites it. Review it before starting Codex."
            )]))
        }
        Err(git::Error::Expired) => Err(Expired.into()),
        // Doctor says what Git could not.
        Err(_) => Ok(None),
    }
}

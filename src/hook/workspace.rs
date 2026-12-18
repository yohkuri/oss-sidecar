//! The linked worktree a hook call is about, Python's `hook_workspace`.

use std::path::Path;

use super::{Call, PREFIX, Result};
use crate::NAME;
use crate::git::{Git, decode};
use crate::link::{self, Linked};
use crate::prelude::STORE_KEY;

/// The first of `candidates` inside a worktree whose clone has a link of
/// its own: the worktree's root and the link. The link is read first, so
/// that an unlinked directory costs one Git command.
pub(super) fn find_link(git: &Git, candidates: &[String]) -> Result<Option<(String, String)>> {
    for directory in candidates {
        if !Path::new(directory).is_dir() {
            continue;
        }
        // Outside a repository, or with a config Git cannot read, there is
        // no link to go by.
        let args = ["config", "--local", "--get", STORE_KEY];
        let Some(output) = git.find(&args, directory)? else {
            continue;
        };
        let linked = decode(&output.stdout)?.trim_end_matches('\n').to_owned();
        if let Some(top) = git.toplevel(directory)? {
            return Ok(Some((top, linked)));
        }
    }
    Ok(None)
}

/// The link `linked` of the worktree `top`, checked; None, with a notice,
/// when it does not check out. The sidecar then takes the call's failures.
pub(super) fn verify(
    call: &mut Call,
    git: &Git,
    home: &str,
    linked: &str,
    top: &str,
) -> Result<Option<Linked>> {
    match link::resolve_linked(git, home, linked, top) {
        Ok(linked) => {
            call.store = Some(linked.target.store.clone());
            Ok(Some(linked))
        }
        Err(link::Error::Git(e)) => Err(e.into()),
        Err(_) => {
            call.notices.push(format!(
                "{PREFIX}the link of this checkout does not check out; run `{NAME} doctor`."
            ));
            Ok(None)
        }
    }
}

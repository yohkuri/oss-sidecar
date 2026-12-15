//! `where`: the sidecar's root, for scripts in the sidecar.

use std::env;
use std::error::Error;

use super::Printed;
use crate::base::posix_path;
use crate::git::Git;
use crate::prelude::STORE_KEY;
use crate::rt::Deadline;
use crate::{link, manifest};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// What the working directory is in.
enum Place {
    /// A sidecar, with its root.
    Sidecar(String),
    /// A worktree, with its root, of a clone whose link is `linked`.
    Checkout { top: String, linked: String },
}

/// `where store`: the sidecar's root, from the sidecar or from a linked
/// checkout whose link holds.
pub(super) fn store() -> Result<Printed> {
    let env: Vec<_> = env::vars_os().collect();
    let deadline = Deadline::unarmed();
    let git = Git::new(&deadline, &env);
    let store = match place(&git)? {
        Place::Sidecar(top) => top,
        Place::Checkout { top, linked } => {
            let target = checked_link(&git, &linked, &top)?;
            // A script goes on to use the sidecar, so it has to be in order.
            let problems = target.manifest.problems();
            if !problems.is_empty() {
                return Err(broken_link(&problems.join("; ")));
            }
            target.store
        }
    };
    Ok(Printed {
        stdout: store + "\n",
        stderr: String::new(),
    })
}

/// Where the working directory is, which must be a sidecar or a linked
/// checkout.
fn place(git: &Git) -> Result<Place> {
    git.require()?;
    let cwd = posix_path::abspath(".")?;
    if let Some(top) = git.toplevel(&cwd)? {
        if manifest::present(&top) {
            return Ok(Place::Sidecar(top));
        }
        if let Some(linked) = git.config_get(&top, STORE_KEY)? {
            return Ok(Place::Checkout { top, linked });
        }
    }
    Err(format!("{cwd} is neither a sidecar nor a linked checkout").into())
}

/// The checked link of the worktree at `top`.
fn checked_link(git: &Git, linked: &str, top: &str) -> Result<link::Target> {
    let home = posix_path::expanduser("~", env::var_os("HOME").as_deref())?;
    link::resolve(git, &home, linked, top).map_err(|e| match e {
        link::Error::Git(e) => e.into(),
        e => broken_link(&e.to_string()),
    })
}

fn broken_link(why: &str) -> Box<dyn Error> {
    let name = crate::NAME;
    format!("the link does not check out: {why}; run {name} doctor").into()
}

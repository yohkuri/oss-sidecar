//! `where`: the sidecar's or the checkout's root, for scripts in the sidecar.

use std::env;
use std::error::Error;
use std::io::{self, Write};
use std::path::Path;

use super::{Printed, Result, with_git};
use crate::base::{posix_path, text};
use crate::git::{Git, SSH_TIMEOUT};
use crate::prelude::STORE_KEY;
use crate::public::check_checkout;
use crate::{link, locate, manifest};

/// What a directory is in.
pub(super) enum Place {
    /// A sidecar, with its root.
    Sidecar(String),
    /// A worktree, with its root, of a clone whose link is `linked`.
    Checkout { top: String, linked: String },
}

/// `where store`: the sidecar's root, from the sidecar or from a linked
/// checkout whose link holds.
pub(super) fn store() -> Result<Printed> {
    with_git(|git, cwd| Ok(line(store_of(git, cwd)?)))
}

/// `where public`: the root of the worktree; from the sidecar, that of the
/// one checkout a search finds, or that of `checkout` when it is `public`'s.
pub(super) fn public(checkout: Option<&str>) -> Result<Printed> {
    with_git(|git, cwd| {
        Ok(line(match checkout {
            Some(checkout) => checked(git, cwd, checkout)?,
            None => current_or_found(git, cwd)?,
        }))
    })
}

/// The root of `checkout`, checked against the `public` of the sidecar that
/// `cwd` is in, or else of the one `checkout` is linked to.
fn checked(git: &Git, cwd: &str, checkout: &str) -> Result<String> {
    if !Path::new(checkout).is_dir() {
        return Err(format!("{checkout} is not a directory").into());
    }
    // Git gets the path as it was given: `..` after a symlink is for the
    // system to follow.
    if let Some(store) = git.toplevel(cwd)?.filter(|top| manifest::present(top)) {
        let Some(top) = git.toplevel(checkout)? else {
            return Err(format!("{checkout} is not inside a Git working tree").into());
        };
        let public = manifest::load(&store)?.public;
        let resolve_ssh = |host: &str| git.ssh_hostname(host, SSH_TIMEOUT);
        let check = check_checkout(git, &public, &top, resolve_ssh)?;
        if !check.ok {
            return Err(format!("{top}: {}", check.reason).into());
        }
        return Ok(top);
    }
    match place(git, checkout)? {
        Place::Sidecar(top) => Err(format!("{top} is a sidecar, not a checkout").into()),
        Place::Checkout { top, linked } => {
            // A link that holds is one whose `public` is this checkout.
            linked_store(git, &linked, &top)?;
            Ok(top)
        }
    }
}

/// The root of the worktree that holds `cwd`, linked or not; when that is
/// the sidecar, of its one checkout a search finds.
fn current_or_found(git: &Git, cwd: &str) -> Result<String> {
    let Some(top) = git.toplevel(cwd)? else {
        return Err(format!("{cwd} is neither a sidecar nor inside a checkout").into());
    };
    if !manifest::present(&top) {
        return Ok(top);
    }
    let public = manifest::load(&top)?.public;
    let mut notes = Vec::new();
    let found = locate::matching(git, &top, &public, &mut notes);
    // Whatever the search comes to, and not on stdout, which holds only the
    // path.
    for note in notes {
        writeln!(io::stderr(), "{}", text::one_line(&note))?;
    }
    match found?.as_slice() {
        [only] => Ok(only.clone()),
        found => Err(format!("found {} checkouts of {public}", found.len()).into()),
    }
}

/// The root of the sidecar that `cwd` is in, or that its checkout's link
/// leads to.
fn store_of(git: &Git, cwd: &str) -> Result<String> {
    match place(git, cwd)? {
        Place::Sidecar(top) => Ok(top),
        Place::Checkout { top, linked } => linked_store(git, &linked, &top),
    }
}

/// The root of the sidecar that the link of the worktree at `top` leads to,
/// which has to be in order: a script goes on to use it.
fn linked_store(git: &Git, linked: &str, top: &str) -> Result<String> {
    let target = checked_link(git, linked, top)?;
    let problems = target.manifest.problems();
    if !problems.is_empty() {
        return Err(broken_link(&problems.join("; ")));
    }
    Ok(target.store)
}

/// Where `cwd` is, which must be a sidecar or a linked checkout.
pub(super) fn place(git: &Git, cwd: &str) -> Result<Place> {
    if let Some(top) = git.toplevel(cwd)? {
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
pub(super) fn checked_link(git: &Git, linked: &str, top: &str) -> Result<link::Target> {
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

fn line(path: String) -> Printed {
    Printed {
        stdout: path + "\n",
        ..Printed::default()
    }
}

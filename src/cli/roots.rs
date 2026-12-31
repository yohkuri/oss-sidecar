//! `where`: the sidecar's or the checkout's root, for scripts in the sidecar.

use super::{Printed, Result, checkout_root, directory, home, sidecar_root, with_git};
use crate::git::Git;
use crate::prelude::STORE_KEY;
use crate::public::mismatch;
use crate::{link, manifest};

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

/// `where public`: the root of the worktree it runs in, linked or not, or
/// that of `checkout` when it is `public`'s.
pub(super) fn public(checkout: Option<&str>) -> Result<Printed> {
    with_git(|git, cwd| {
        Ok(line(match checkout {
            Some(checkout) => checked(git, cwd, checkout)?,
            None => checkout_root(git, cwd, "; pass the checkout's path")?,
        }))
    })
}

/// The root of `checkout`, checked against the `public` of the sidecar that
/// `cwd` is in, or else of the one `checkout` is linked to.
fn checked(git: &Git, cwd: &str, checkout: &str) -> Result<String> {
    let checkout = directory(checkout)?;
    if let Some(store) = sidecar_root(git, cwd)? {
        let top = checkout_root(git, checkout, "")?;
        let public = manifest::load(&store)?.public;
        return match mismatch(git, &public, &top)? {
            Some(why) => Err(format!("{top}: {why}").into()),
            None => Ok(top),
        };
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

/// The root of the sidecar that `cwd` is in, or that its checkout's link
/// leads to.
fn store_of(git: &Git, cwd: &str) -> Result<String> {
    match place(git, cwd)? {
        Place::Sidecar(top) => Ok(top),
        Place::Checkout { top, linked } => linked_store(git, &linked, &top),
    }
}

/// The root of the sidecar that the link of the worktree at `top` leads to.
/// What is wrong with a module's table in the manifest does not matter here.
fn linked_store(git: &Git, linked: &str, top: &str) -> Result<String> {
    let target = checked_link(git, linked, top)?.target;
    target.manifest.require_supported()?;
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
pub(super) fn checked_link(git: &Git, linked: &str, top: &str) -> Result<link::Linked> {
    link::resolve_linked(git, &home()?, linked, top, None).map_err(|e| match e {
        link::Error::Git(e) => e.into(),
        e => link::broken(&e.to_string()).into(),
    })
}

fn line(path: String) -> Printed {
    Printed {
        stdout: path + "\n",
        ..Printed::default()
    }
}

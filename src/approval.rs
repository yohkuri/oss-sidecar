//! The scripts that a sidecar brings for hooks to run, and the copies of
//! them that the user approved for a clone.
//!
//! Every agent can write the sidecar, so a script there runs only as the
//! user last saw it: `approve` copies what it showed into the clone's common
//! Git directory, and hooks run that copy, while the sidecar still has a
//! script of that name. See "Project hooks" in docs/design.md.

use std::io;

use crate::base::posix_path::join;
use crate::base::which::executable_file;
use crate::fsx::{Component, Dir, FileType, Found, Mode, path_kind, read_regular};

/// Runs for each file that an agent's file tool wrote.
pub const AFTER_WRITE: &str = "after-write";
/// Runs when a turn is about to end.
pub const BEFORE_STOP: &str = "before-stop";
/// All of the scripts there are.
pub const SCRIPTS: [&str; 2] = [AFTER_WRITE, BEFORE_STOP];

/// Where they are in the sidecar.
const OFFERED: &str = ".sidecar/hooks";
/// Where the tool's own files are in the common Git directory.
pub const OWN: Component = Component::of(crate::NAME);
/// Where the approved copies are in that.
const HOOKS: Component = Component::of("hooks");

/// The path of the script `name` in the sidecar at `store`.
pub fn offered_path(store: &str, name: &str) -> String {
    join(store, &join(OFFERED, name))
}

/// The path of the approved copy of `name` in the clone.
pub fn approved_path(common_dir: &str, name: &str) -> String {
    [common_dir, OWN.as_str(), HOOKS.as_str(), name].join("/")
}

/// The script `name` of the sidecar at `store`, None when it has none; or
/// why it cannot be approved.
pub fn offered(store: &str, name: &str) -> Result<Option<String>, String> {
    let path = offered_path(store, name);
    let content = match read_regular(store, &join(OFFERED, name)) {
        Ok(Found::File(content)) => content,
        Ok(Found::Missing) => return Ok(None),
        Ok(Found::Other) => {
            return Err(format!(
                "{path}: not a regular file, or reached by a symlink"
            ));
        }
        Err(e) => return Err(format!("{path}: {e}")),
    };
    if !executable_file(&path) {
        return Err(format!("{path}: not executable; chmod +x it"));
    }
    let content = String::from_utf8(content);
    content.map(Some).map_err(|_| {
        format!("{path}: not UTF-8 text, so it cannot be shown; have a script run the program")
    })
}

/// Whether the sidecar at `store` still has a file `name`, whatever it
/// holds: without one, the approved copy no longer runs.
pub fn still_offered(store: &str, name: &str) -> bool {
    regular(&offered_path(store, name))
}

/// The approved copy of `name` that hooks may run, if there is one.
pub fn runnable(common_dir: &str, name: &str) -> Option<String> {
    let path = approved_path(common_dir, name);
    (regular(&path) && executable_file(&path)).then_some(path)
}

/// What the approved copy of `name` holds, None when there is none that
/// runs.
pub fn approved(common_dir: &str, name: &str) -> io::Result<Option<Vec<u8>>> {
    let Some(path) = runnable(common_dir, name) else {
        return Ok(None);
    };
    std::fs::read(path).map(Some)
}

fn regular(path: &str) -> bool {
    matches!(path_kind(path), Ok(Some(FileType::RegularFile)))
}

/// Makes `content` the approved copy of `name`. The caller holds the clone's
/// lock.
pub fn approve(common_dir: &str, name: &str, content: &str) -> io::Result<()> {
    let private = Mode::from_raw_mode(0o700);
    let dir = Dir::open_under(common_dir, &[OWN, HOOKS], Some(private))?;
    let prepared = dir.prepare(content.as_bytes(), Some(private))?;
    prepared.rename_to(Component::of(name))
}

/// The approved copies of `names` that are there, also ones that do not run.
pub fn copies(common_dir: &str, names: &[&'static str]) -> io::Result<Vec<&'static str>> {
    let mut found = Vec::new();
    for &name in names {
        if path_kind(&approved_path(common_dir, name))?.is_some() {
            found.push(name);
        }
    }
    Ok(found)
}

/// Removes the approved copies of `names`, and their directory once it is
/// empty, and returns those that were there. The caller holds the clone's
/// lock.
pub fn withdraw(common_dir: &str, names: &[&'static str]) -> io::Result<Vec<&'static str>> {
    let found = copies(common_dir, names)?;
    if !found.is_empty() {
        let own = Dir::open_under(common_dir, &[OWN], None)?;
        let dir = own.child(HOOKS, None)?;
        for name in &found {
            dir.unlink(Component::of(name))?;
        }
        // It stays while anything else is in it.
        let _ = own.remove_dir(HOOKS);
    }
    Ok(found)
}

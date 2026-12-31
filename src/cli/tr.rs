//! `tr`: the translations of the public documents.

use std::path::Path;

use super::roots::{Place, checked_link, place};
use super::{Printed, Result, module, with_git, with_git_writing};
use crate::base::posix_path::{below, join, realpath, split};
use crate::git::Git;
use crate::manifest::Translations;
use crate::modules::translations;
use crate::report::Report;

/// `tr status`: how the translation of each document stands, or of those at
/// `paths` when there are any.
pub(super) fn status(paths: &[String]) -> Result<Report> {
    with_git(|git, cwd| {
        let (top, store, settings) = linked(git, cwd)?;
        let wanted = sources(&top, cwd, paths)?;
        let mut report = Report::new();
        translations::status(git, &top, cwd, &store, &settings, &wanted, &mut report)?;
        Ok(report)
    })
}

/// `tr record`: records the translation of the document at `path`, made
/// for the version of it with the SHA-256 `source_sha`. The worktree is the
/// one that holds the document, wherever the command runs: the hooks give
/// the document's full path, and an agent's shell may be elsewhere.
pub(super) fn record(path: &str, source_sha: &str) -> Result<Report> {
    with_git_writing(|git, cwd| {
        let full = join(cwd, path);
        let dir = split(&full).0;
        if !Path::new(dir).is_dir() {
            return Err(format!("{path}: no such document, as seen from {cwd}").into());
        }
        let (top, store, settings) = linked(git, dir)?;
        let source = source(&top, cwd, path)?;
        let line = translations::record(git, &top, &store, &settings, &source, source_sha)?;
        let mut report = Report::new();
        report.add("recorded", line);
        Ok(report)
    })
}

/// `tr promote`: copies the translations that match in other sets into the
/// worktree's own one, of the documents at `paths` when there are any.
pub(super) fn promote(paths: &[String], dry_run: bool) -> Result<Printed> {
    with_git_writing(|git, cwd| {
        let (top, store, settings) = linked(git, cwd)?;
        let wanted = sources(&top, cwd, paths)?;
        let mut report = Report {
            dry_run,
            ..Report::new()
        };
        match translations::promote(git, &top, &store, &settings, &wanted, &mut report) {
            Ok(()) => Ok(report.into()),
            // After what was done until then.
            Err(why) => Ok(Printed::failed("tr", report, &why)),
        }
    })
}

/// `tr prune`: deletes the translations of the sets that no branch of the
/// clone derives, where another set makes them redundant.
pub(super) fn prune(dry_run: bool) -> Result<Printed> {
    with_git_writing(|git, cwd| {
        let (top, store, settings) = linked(git, cwd)?;
        let mut report = Report {
            dry_run,
            ..Report::new()
        };
        match translations::prune(git, &top, &store, &settings, &mut report) {
            Ok(()) => Ok(report.into()),
            // After what was done until then.
            Err(why) => Ok(Printed::failed("tr", report, &why)),
        }
    })
}

/// The root of the worktree that holds the directory `dir`, its sidecar,
/// and the translations the sidecar keeps.
fn linked(git: &Git, dir: &str) -> Result<(String, String, Translations)> {
    let Place::Checkout { top, linked } = place(git, dir)? else {
        let why = "tr reads the public documents of a linked checkout";
        return Err(format!("{dir} is in a sidecar; {why}").into());
    };
    let target = checked_link(git, &linked, &top)?.target;
    let table = target.manifest.translations.as_ref();
    let settings = module(&target.manifest, "translations", "translations", table)?.clone();
    Ok((top, target.store, settings))
}

/// The documents at `paths`, given from `cwd`, as paths from `top`.
fn sources(top: &str, cwd: &str, paths: &[String]) -> Result<Vec<String>> {
    paths.iter().map(|path| source(top, cwd, path)).collect()
}

/// The document at `path`, given from `cwd`, as a path from the worktree's
/// root `top`. Its directory's symlinks are followed as the system follows
/// them, before the `..` after them; a symlink it names itself is not.
fn source(top: &str, cwd: &str, path: &str) -> Result<String> {
    let full = join(cwd, path);
    let (parent, name) = split(&full);
    if matches!(name, "" | "." | "..") {
        return Err(format!("{path} names no file").into());
    }
    let full = join(&realpath(parent)?, name);
    match below(&full, top) {
        Some(source) => Ok(source.to_owned()),
        None => Err(format!("{path} is not inside the worktree {top}").into()),
    }
}

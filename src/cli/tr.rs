//! `tr`: the translations of the public documents. Only `status` so far.

use super::roots::{Place, checked_link, place};
use super::{Result, module, with_git};
use crate::base::posix_path::{join, realpath, split};
use crate::modules::translations;
use crate::report::Report;

/// `tr status`: how the translation of each document stands, or of those at
/// `paths` when there are any.
pub(super) fn status(paths: &[&str]) -> Result<Report> {
    with_git(|git, cwd| {
        let Place::Checkout { top, linked } = place(git, cwd)? else {
            return Err(
                "tr reads the public documents of a worktree; run it in a linked checkout".into(),
            );
        };
        let target = checked_link(git, &linked, &top)?;
        let table = target.manifest.translations.as_ref();
        let settings = module(&target.manifest, "translations", "translations", table)?;
        let wanted = paths
            .iter()
            .map(|path| source(&top, cwd, path))
            .collect::<Result<Vec<_>>>()?;
        let mut report = Report::new();
        translations::status(
            git,
            &top,
            cwd,
            &target.store,
            settings,
            &wanted,
            &mut report,
        )?;
        Ok(report)
    })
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
    match full.strip_prefix(top).and_then(|p| p.strip_prefix('/')) {
        Some(below) => Ok(below.to_owned()),
        None => Err(format!("{path} is not inside the worktree {top}").into()),
    }
}

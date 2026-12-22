//! What the `.codex/` directories that Codex reads in a session hold that is
//! not the tool's. See "Keeping `.codex/` the tool's own" in docs/design.md.
//!
//! Codex reads one in each directory from the checkout's root down to the
//! one it starts in. In a linked worktree it takes the hooks from the main
//! checkout's counterpart of each.

use std::fmt;
use std::io;

use super::trust;
use crate::NAME;
use crate::base::posix_path::join;
use crate::connection::codex;
use crate::fsx::{Component, Dir, FileType, Found, path_kind, read_regular};
use crate::git::{self, Git};

/// What Codex would load besides the tool's own `config.toml`.
#[derive(Debug, Default)]
pub struct Loaded {
    /// What the project does not have either, each with why it stands in the
    /// way.
    pub foreign: Vec<String>,
    /// The files that the current branch tracks.
    pub tracked: Vec<String>,
}

/// Why it is not known what Codex would load.
#[derive(Debug)]
pub enum Error {
    /// What could not be read, and why.
    Read(String, io::Error),
    Git(git::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Read(path, e) => write!(f, "{path}: {e}"),
            Error::Git(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

/// Looks through each `.codex/` for a session in the directory `below` of
/// the worktree at `top`, empty for its root, linked to the sidecar `store`.
pub fn load(git: &Git, top: &str, below: &str, store: &str) -> Result<Loaded, Error> {
    let mut layers = vec![codex::NAME.to_owned()];
    let mut dir = String::new();
    for part in below.split('/').filter(|part| !part.is_empty()) {
        dir = join(&dir, part);
        layers.push(join(&dir, codex::NAME));
    }
    let mut loaded = Loaded::default();
    loaded.add(git, top, &layers, store, "")?;
    if let Some(main) = trust::main_root(top) {
        let why = "; Codex takes this worktree's hooks from it";
        loaded.add(git, &main, &layers, store, why)?;
    }
    Ok(loaded)
}

impl Loaded {
    /// Adds what the directories `layers` of the checkout at `root` hold.
    /// `why` ends each reason.
    fn add(
        &mut self,
        git: &Git,
        root: &str,
        layers: &[String],
        store: &str,
        why: &str,
    ) -> Result<(), Error> {
        let mut there = Vec::new();
        let mut files = Vec::new();
        for layer in layers {
            let path = join(root, layer);
            let failed = |e| Error::Read(path.clone(), e);
            match path_kind(&path) {
                Ok(Some(FileType::Directory)) => {
                    there.push(layer.as_str());
                    let dir = Dir::open(&path).map_err(failed)?;
                    self.walk(&dir, root, layer, why, &mut files)
                        .map_err(failed)?;
                }
                Ok(Some(FileType::Symlink)) => self.symlink(&path, why),
                // Codex reads nothing from a file, or where there is none.
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotADirectory => {}
                Err(e) => return Err(failed(e)),
            }
        }
        let own = codex::config(store);
        let mut others = Vec::new();
        for file in &files {
            let is_own = file == codex::CONFIG_PATH
                && matches!(
                    read_regular(root, file).map_err(|e| Error::Read(join(root, file), e))?,
                    Found::File(data) if data == own.as_bytes()
                );
            if !is_own {
                others.push(file.as_str());
            }
        }
        if others.is_empty() {
            return Ok(());
        }
        let tracked = git.tracked_files(root, &there, &others);
        let tracked = tracked.map_err(Error::Git)?;
        for file in others {
            let path = join(root, file);
            if tracked.contains(&file) {
                self.tracked.push(path);
            } else {
                self.foreign.push(format!(
                    "{path}: not written by the tool for this sidecar{why}"
                ));
            }
        }
        Ok(())
    }

    /// Adds the files at and below `dir`, which is `path` in `root`, to
    /// `files`. What no file stands for is foreign, tracked or not: Git
    /// tracks no empty directory, and of a symlink not what it leads to.
    fn walk(
        &mut self,
        dir: &Dir,
        root: &str,
        path: &str,
        why: &str,
        files: &mut Vec<String>,
    ) -> io::Result<()> {
        let names = dir.names()?;
        if names.is_empty() {
            self.foreign.push(format!(
                "{}/: an empty directory; Codex still takes it as part of a layer{why}",
                join(root, path)
            ));
        }
        for name in &names {
            let name = Component::new(name).ok_or(io::ErrorKind::InvalidFilename)?;
            let path = join(path, name.as_str());
            match dir.stat_nofollow(name)?.kind() {
                FileType::Symlink => self.symlink(&join(root, &path), why),
                FileType::Directory => {
                    self.walk(&dir.child(name, None)?, root, &path, why, files)?;
                }
                _ => files.push(path),
            }
        }
        Ok(())
    }

    fn symlink(&mut self, path: &str, why: &str) {
        self.foreign.push(format!(
            "{path}: a symlink; Codex loads what it leads to, which {NAME} codex cannot check{why}"
        ));
    }
}

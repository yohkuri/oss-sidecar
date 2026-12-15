//! What the guard looks for in a clone.

use super::{Problem, Repo, Result, Stop};
use crate::base::json::Value;
use crate::base::posix_path::{basename, realpath};
use crate::base::text;
use crate::git::Git;
use crate::link;
use crate::manifest::{self, Manifest};
use crate::ownership;
use crate::prelude::STORE_KEY;
use crate::public::RepoId;

/// The directory name that the clone may carry, in its Git config. Only an
/// explicit `link` sets it.
const ALLOW_KEY: &str = "oss-sidecar.allowName";

/// What must not reach the public repository.
#[derive(Debug, PartialEq, Eq)]
pub struct Word {
    kind: Kind,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Path,
    Name,
    Forbidden,
}

impl Word {
    /// The problem of finding it at `place`.
    pub fn found(&self, place: &str) -> Problem {
        let label = match self.kind {
            Kind::Path => "the sidecar's path",
            Kind::Name => "the sidecar's directory name",
            Kind::Forbidden => "the forbidden word",
        };
        Problem {
            text: format!("{place}: holds {label} {}", text::repr(&self.text)),
            can_be_allowed: self.kind == Kind::Name,
        }
    }

    fn is_in(&self, data: &[u8]) -> bool {
        let word = self.text.as_bytes();
        data.windows(word.len()).any(|window| window == word)
    }
}

/// The first of `words`, the most specific first, that `data` holds.
pub fn first_in<'w>(words: &'w [Word], data: &[u8]) -> Option<&'w Word> {
    words.iter().find(|word| word.is_in(data))
}

pub struct Policy {
    /// The most specific first.
    pub words: Vec<Word>,
    /// The public repository, when the manifest could be read.
    pub public: Option<RepoId>,
}

impl Policy {
    /// None in a clone with neither a link nor an ownership record.
    ///
    /// The record names the sidecar that the last explicit `link` verified.
    /// After an unfinished `unlink`, with no link left, no manifest is read:
    /// only the path and the name are checked, and no remote counts as
    /// public. So it is too when the manifest cannot be read.
    pub fn read(git: &Git, home: &str, repo: &Repo) -> Result<Option<Policy>> {
        let name = crate::NAME;
        let linked = git.config_get(&repo.top, STORE_KEY)?;
        let common = &repo.common_dir;
        let store = ownership::store(common).map_err(|e| Stop::new(e.to_string()))?;
        let store = match (store, &linked) {
            (Some(store), _) => store,
            (None, Some(linked)) => {
                return Err(Stop::new(format!(
                    "{name} link has not verified the link to {linked}; run {name} link"
                )));
            }
            (None, None) => {
                let left = ownership::any(common);
                return if left.map_err(|e| Stop::new(format!("{common}: {e}")))? {
                    Err(Stop::new(format!(
                        "ownership records remain, but none names the sidecar; run {name} unlink"
                    )))
                } else {
                    Ok(None)
                };
            }
        };
        let manifest = match &linked {
            Some(linked) => verified(git, home, &repo.top, linked, &store)?,
            None => None,
        };

        let mut words: Vec<Word> = Vec::new();
        let mut add = |kind, text: String| {
            // The first, most specific kind wins.
            if !text.is_empty() && words.iter().all(|word| word.text != text) {
                words.push(Word { kind, text });
            }
        };
        // The link may reach the sidecar through a symlink.
        let paths = || [Some(store.as_str()), linked.as_deref()];
        let paths = || {
            paths()
                .into_iter()
                .flatten()
                .map(|p| p.trim_end_matches('/'))
        };
        for path in paths() {
            for form in path_forms(path, home) {
                add(Kind::Path, form);
            }
        }
        let allowed = git.config_get(&repo.top, ALLOW_KEY)?;
        for path in paths() {
            let directory = basename(path);
            if allowed.as_deref() != Some(directory) {
                add(Kind::Name, directory.to_owned());
            }
        }
        for word in manifest.iter().flat_map(|m| &m.guard_forbid) {
            add(Kind::Forbidden, word.clone());
        }
        Ok(Some(Policy {
            words,
            public: manifest.map(|m| m.public),
        }))
    }
}

/// The manifest of the sidecar the link names, which must be `store` and
/// pass the check that the agents' hooks make. None when the manifest cannot
/// be read, as when the sidecar is gone; one that is invalid stops the
/// command.
fn verified(
    git: &Git,
    home: &str,
    top: &str,
    linked: &str,
    store: &str,
) -> Result<Option<Manifest>> {
    let name = crate::NAME;
    let broken = |why: &str| {
        let why = format!("the link does not check out: {why}; run {name} doctor");
        Stop::new(why)
    };
    if realpath(linked).map_err(|e| broken(&format!("{linked}: {e}")))? != store {
        return Err(Stop::new(format!(
            "the link names {linked}, but {name} link verified {store}; run {name} link"
        )));
    }
    let manifest = match link::resolve(git, home, linked, top) {
        Ok(target) => target.manifest,
        Err(link::Error::Manifest(manifest::Error::Unreadable(_))) => return Ok(None),
        Err(link::Error::Git(e)) => return Err(e.into()),
        Err(e) => return Err(broken(&e.to_string())),
    };
    match manifest.invalid_reason("guard") {
        Some(reason) => Err(Stop::new(format!("{}: [guard] {reason}", manifest.path))),
        None => Ok(Some(manifest)),
    }
}

/// `path` as the tool or a person may write it: as it is, from `~`, also
/// when the home directory is reached through a symlink, and each escaped as
/// in the JSON and TOML strings the tool writes. Some may be the same.
fn path_forms(path: &str, home: &str) -> Vec<String> {
    let mut forms = vec![path.to_owned()];
    let real = realpath(home).ok();
    for home in [Some(home), real.as_deref()].into_iter().flatten() {
        let home = home.trim_end_matches('/');
        let rest = path.strip_prefix(home).filter(|_| !home.is_empty());
        if let Some(rest) = rest.filter(|rest| rest.starts_with('/')) {
            forms.push(format!("~{rest}"));
        }
    }
    let escaped = |form: &String| {
        let quoted = Value::from(form.as_str()).to_string();
        quoted[1..quoted.len() - 1].to_owned()
    };
    forms.extend(forms.iter().map(escaped).collect::<Vec<_>>());
    forms
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::testdir::TestDir;

    #[test]
    fn a_path_is_written_in_several_forms() {
        let mut forms = path_forms("/home/u/a\"b", "/home/u/");
        forms.sort();
        // The home directory may or may not be its own real path.
        forms.dedup();
        assert_eq!(
            forms,
            ["/home/u/a\"b", "/home/u/a\\\"b", "~/a\"b", "~/a\\\"b"]
        );
        assert!(!path_forms("/home/user2/foo-local", "/home/u").contains(&"~".to_owned()));
        assert!(path_forms("/foo", "/").iter().all(|form| form == "/foo"));

        let dir = TestDir::new();
        std::fs::create_dir(dir.at("real")).unwrap();
        std::os::unix::fs::symlink("real", dir.at("home")).unwrap();
        let real = realpath(&dir.at("real")).unwrap();
        let forms = path_forms(&format!("{real}/foo-local"), &dir.at("home"));
        assert!(forms.contains(&"~/foo-local".to_owned()), "{forms:?}");
    }
}

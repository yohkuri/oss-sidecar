//! What the guard looks for in a clone.

use super::{Problem, Repo, Result, Stop, WayOut};
use crate::base::json::Value;
use crate::base::posix_path::{basename, below, realpath};
use crate::connection::gemini::CONFIG_MD;
use crate::fsx::{Found, read_regular};
use crate::git::{Call, Git, holds};
use crate::link::{self, connect::ALLOW_KEY};
use crate::manifest::{self, Manifest};
use crate::ownership::{self, Record};
use crate::prelude::STORE_KEY;
use crate::public::RepoId;

/// What must not reach the public repository.
pub struct Word {
    kind: Kind,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Path,
    EarlierPath,
    Name,
    Forbidden,
    /// The object ID of the sidecar's `config.md`, which a copy of it has too.
    Config,
}

impl Word {
    /// The problem of finding it at `place`.
    pub fn found(&self, place: &str) -> Problem {
        let holds = |label| format!("holds {label} '{}'", self.text);
        let what = match self.kind {
            Kind::Path => holds("the sidecar's path"),
            Kind::EarlierPath => holds("the sidecar's earlier path"),
            Kind::Name => holds("the sidecar's directory name"),
            Kind::Forbidden => holds("the forbidden word"),
            Kind::Config => format!("is a copy of the sidecar's {CONFIG_MD}"),
        };
        Problem {
            text: format!("{place}: {what}"),
            way_out: match self.kind {
                Kind::Path | Kind::EarlierPath | Kind::Config => None,
                Kind::Name => Some(WayOut::AllowName),
                Kind::Forbidden => Some(WayOut::NotForbidden),
            },
        }
    }

    fn is_in(&self, data: &[u8]) -> bool {
        self.kind != Kind::Config && holds(data, &self.text)
    }

    /// Whether a file whose object is `id` is what this looks for.
    pub fn is_object(&self, id: &[u8]) -> bool {
        self.kind == Kind::Config && self.text.as_bytes() == id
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
    /// no word is forbidden, and no remote counts as public. So it is too when
    /// the manifest cannot be read.
    pub fn read(git: &Git, home: &str, repo: &Repo) -> Result<Option<Policy>> {
        let name = crate::NAME;
        let [linked, allowed] = git.config_values(&repo.top, [STORE_KEY, ALLOW_KEY])?;
        let common = &repo.common_dir;
        let record = Record::load(common).map_err(|e| Stop::new(e.to_string()))?;
        let Some(current) = record.store() else {
            if let Some(linked) = linked {
                return Err(Stop::new(format!(
                    "{name} link has not verified the link to {linked}; run {name} link"
                )));
            }
            if ownership::any(common).map_err(|e| Stop::new(format!("{common}: {e}")))? {
                return Err(Stop::new(format!(
                    "ownership records remain, but none names the sidecar; run {name} unlink"
                )));
            }
            return Ok(None);
        };
        let manifest = match &linked {
            Some(linked) => verified(git, home, repo, linked, current)?,
            None => None,
        };

        let mut words: Vec<Word> = Vec::new();
        let mut add = |kind, text: String| {
            // The first, most specific kind wins.
            if !text.is_empty() && words.iter().all(|word| word.text != text) {
                words.push(Word { kind, text });
            }
        };
        let real_home = realpath(home).ok();
        let homes = [Some(home), real_home.as_deref()];
        let homes: Vec<&str> = homes.into_iter().flatten().collect();
        // The link may reach the sidecar through a symlink.
        let paths: Vec<&str> = [Some(current), linked.as_deref()]
            .into_iter()
            .flatten()
            .map(|path| path.trim_end_matches('/'))
            .collect();
        // What a link could not write may still hold them.
        let earlier = record
            .earlier()
            .iter()
            .map(|path| (Kind::EarlierPath, path.as_str()));
        for (kind, path) in paths.iter().map(|path| (Kind::Path, *path)).chain(earlier) {
            for form in path_forms(path, &homes) {
                add(kind, form);
            }
        }
        // Before the name, whose exception does not hold for them.
        for word in manifest.iter().flat_map(|m| &m.guard_forbid) {
            add(Kind::Forbidden, word.clone());
        }
        for path in &paths {
            let directory = directory_name(path);
            if allowed.as_deref() != Some(directory) {
                add(Kind::Name, directory.to_owned());
            }
        }
        // One that is a symlink may be the project's own file.
        if let Ok(Found::File(data)) = read_regular(current, CONFIG_MD)
            && !data.is_empty()
        {
            let call = Call {
                input: Some(&data),
                ..Call::CHECKED
            };
            let id = git.out(&["hash-object", "--stdin"], &repo.top, call)?;
            add(Kind::Config, id);
        }
        Ok(Some(Policy {
            words,
            public: manifest.map(|m| m.public),
        }))
    }
}

/// The name of the sidecar's directory at `path`, as the guard looks for it
/// unless [`ALLOW_KEY`] holds it.
pub fn directory_name(path: &str) -> &str {
    basename(path.trim_end_matches('/'))
}

/// The manifest of the sidecar the link names, which must be `store` and
/// pass the check that the agents' hooks make. None when the manifest cannot
/// be read, as when the sidecar is gone; one that is invalid stops the
/// command.
fn verified(
    git: &Git,
    home: &str,
    repo: &Repo,
    linked: &str,
    store: &str,
) -> Result<Option<Manifest>> {
    let name = crate::NAME;
    let broken = |why: &str| Stop::new(link::broken(why));
    if realpath(linked).map_err(|e| broken(&format!("{linked}: {e}")))? != store {
        return Err(Stop::new(format!(
            "the link names {linked}, but {name} link verified {store}; run {name} link"
        )));
    }
    let manifest = match link::resolve(git, home, linked, &repo.top, Some(&repo.common_dir)) {
        Ok(target) => target.manifest,
        Err(link::Error::Manifest(manifest::Error::Unreadable(_))) => return Ok(None),
        Err(link::Error::Git(e)) => return Err(e.into()),
        Err(e) => return Err(broken(&e.to_string())),
    };
    let valid = manifest.require_valid("guard");
    valid.map_err(|e| Stop::new(e.to_string()))?;
    Ok(Some(manifest))
}

/// `path` as the tool or a person may write it: as it is, and from `~`,
/// `$HOME`, `${HOME}` and each of `homes`, the home directory as given and as
/// its real path; and each form also escaped as in the JSON and TOML strings
/// the tool writes. Some may be the same.
fn path_forms(path: &str, homes: &[&str]) -> Vec<String> {
    let mut forms = vec![path.to_owned()];
    let homes = homes.iter().map(|home| home.trim_end_matches('/'));
    let homes: Vec<&str> = homes.filter(|home| !home.is_empty()).collect();
    for rest in homes.iter().filter_map(|home| below(path, home)) {
        let from = ["~", "$HOME", "${HOME}"]
            .into_iter()
            .chain(homes.iter().copied());
        forms.extend(from.map(|home| format!("{home}/{rest}")));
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
        let mut forms = path_forms("/home/u/a\"b", &["/home/u/"]);
        forms.sort();
        forms.dedup();
        assert_eq!(
            forms,
            [
                "$HOME/a\"b",
                "$HOME/a\\\"b",
                "${HOME}/a\"b",
                "${HOME}/a\\\"b",
                "/home/u/a\"b",
                "/home/u/a\\\"b",
                "~/a\"b",
                "~/a\\\"b"
            ]
        );
        assert!(!path_forms("/home/user2/foo-local", &["/home/u"]).contains(&"~".to_owned()));
        assert!(path_forms("/foo", &["/"]).iter().all(|form| form == "/foo"));

        let dir = TestDir::new();
        std::fs::create_dir(dir.at("real")).unwrap();
        std::os::unix::fs::symlink("real", dir.at("home")).unwrap();
        let real = realpath(&dir.at("real")).unwrap();
        let home = dir.at("home");
        let real_home = realpath(&home).unwrap();
        let forms = path_forms(&format!("{real}/foo-local"), &[&home, &real_home]);
        assert!(forms.contains(&"~/foo-local".to_owned()), "{forms:?}");
        assert!(forms.contains(&format!("{home}/foo-local")), "{forms:?}");
        // The link names it from the home as given.
        let forms = path_forms(&format!("{home}/foo-local"), &[&home, &real_home]);
        assert!(forms.contains(&format!("{real}/foo-local")), "{forms:?}");
    }
}

//! The link from a checkout to its sidecar: whether it holds, without
//! changing anything, and in [`connect`], what `link` writes.
//!
//! The link is the sidecar's absolute path in the clone's own Git config
//! ([`crate::prelude::STORE_KEY`]). See "Linking" in docs/design.md.

pub mod adopt;
pub mod connect;
pub mod new;
mod publish;
pub mod template;
pub mod unlink;

use std::fmt;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::base::posix_path;
use crate::base::shlex::quote;
use crate::fsx::{contains, same_path};
use crate::git::{self, Git, NoWorktree, Worktree};
use crate::manifest::{self, MANIFEST_PATH, Manifest};
use crate::public::{self, RepoId};

/// A sidecar that a link was found to name rightly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The sidecar's real path.
    pub store: String,
    pub manifest: Manifest,
}

/// Why a link does not hold, or that this could not be told.
#[derive(Debug)]
pub enum Error {
    /// What the link names is no sidecar for this checkout.
    Refused(String),
    /// Nothing names the checkout as the sidecar's `public`.
    Mismatch(String),
    /// The sidecar's manifest does not read, also when the sidecar is gone.
    Manifest(manifest::Error),
    /// Git gave no answer, which says nothing about the link.
    Git(git::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Refused(why) | Error::Mismatch(why) => f.write_str(why),
            Error::Manifest(e) => e.fmt(f),
            Error::Git(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<manifest::Error> for Error {
    fn from(e: manifest::Error) -> Error {
        Error::Manifest(e)
    }
}

impl From<git::Error> for Error {
    fn from(e: git::Error) -> Error {
        Error::Git(e)
    }
}

/// What puts the link `linked` of the worktree at `top` right, which does not
/// hold for `why`, or None where the reason says it.
pub fn mend(git: &Git, linked: &str, top: &str, why: &Error) -> Option<String> {
    let name = crate::NAME;
    match why {
        // The path is as an earlier `link` wrote it, or written by hand.
        Error::Manifest(manifest::Error::Unreadable(_)) | Error::Refused(_)
            if !posix_path::isabs(linked) || !Path::new(linked).is_dir() =>
        {
            Some(format!(
                "{}; if it is gone for good, run {name} unlink here",
                moved(top)
            ))
        }
        // Without a remote, by the binding that `link` records.
        Error::Mismatch(_) if git.remotes(top).is_ok_and(|names| names.is_empty()) => Some(
            format!("once public in the sidecar's {MANIFEST_PATH} is right, run {name} link here"),
        ),
        Error::Mismatch(_) => Some(format!(
            "if the public repository has another name now, correct public in the sidecar's \
             {MANIFEST_PATH} and commit it, or else the checkout's remote"
        )),
        Error::Refused(_) | Error::Manifest(_) | Error::Git(_) => None,
    }
}

/// What to run when the sidecar that the checkout at `top` is linked to is
/// somewhere else by now.
fn moved(top: &str) -> String {
    let (name, top) = (crate::NAME, quote(top));
    format!("if it moved, run {name} link {top} where it is now")
}

/// What to tell the user of a link that does not hold, as `why` says.
pub fn broken(why: &str) -> String {
    let name = crate::NAME;
    format!("the link does not check out: {why}; run {name} doctor")
}

/// Checks the link `linked` of the worktree whose root is `top`: that it
/// names a sidecar whose `public` is this checkout, in a place and of an
/// owner that keep it private. `home` is the user's home directory, and
/// `common_dir` the clone's common Git directory, if it is known already.
///
/// The manifest may be newer than this tool or hold an invalid module's
/// table ([`Manifest::problems`]), which each caller weighs for itself.
///
/// From a linked worktree of a clone with a separate Git directory, Git
/// does not say where the main worktree is ([`Git::main_root`]), so a
/// sidecar inside that one is refused only from there.
pub fn resolve(
    git: &Git,
    home: &str,
    linked: &str,
    top: &str,
    common_dir: Option<&str>,
) -> Result<Target, Error> {
    resolve_linked(git, home, linked, top, common_dir).map(|linked| linked.target)
}

/// A link that [`resolve`] found to hold, with what it learnt of the clone
/// on the way.
#[derive(Debug)]
pub struct Linked {
    pub target: Target,
    pub common_dir: String,
    /// The main worktree's root, when it is known from here.
    pub main: Option<String>,
}

/// Checks the link as [`resolve`] does.
pub fn resolve_linked(
    git: &Git,
    home: &str,
    linked: &str,
    top: &str,
    common_dir: Option<&str>,
) -> Result<Linked, Error> {
    let target = sidecar(linked)?;
    let checkout = match common_dir {
        Some(common_dir) => Checkout::with(git, top, common_dir.to_owned())?,
        None => Checkout::find(git, top)?,
    };
    if let Some(why) = public::mismatch(git, &target.manifest.public, top)? {
        return Err(Error::Mismatch(format!("{top}: {why}")));
    }
    checkout.allows(&target.store, home)?;
    Ok(Linked {
        target,
        common_dir: checkout.common_dir,
        main: checkout.main,
    })
}

/// The sidecar that `linked` leads to, whatever checkout it is for.
fn sidecar(linked: &str) -> Result<Target, Error> {
    let store = resolve_store(linked)?;
    let manifest = manifest::load(&store)?;
    // realpath passes over what is not there, so `gone/../sidecar` gets here.
    if !Path::new(linked).is_dir() {
        let why = format!("the link {linked} does not lead to a directory");
        return Err(Error::Refused(why));
    }
    Ok(Target { store, manifest })
}

/// The real path of the sidecar that the link `linked` names.
pub fn resolve_store(linked: &str) -> Result<String, Error> {
    // Else it would name another place from each working directory.
    if !posix_path::isabs(linked) {
        let why = format!("the link {linked} is not an absolute path");
        return Err(Error::Refused(why));
    }
    posix_path::realpath(linked).map_err(|e| unreadable(linked, e))
}

fn unreadable(store: &str, e: io::Error) -> Error {
    Error::Refused(format!("the sidecar {store}: {e}"))
}

/// Where a worktree that Git lists is.
enum Reach {
    /// The main worktree of a separate Git directory, whose root is not
    /// known from another worktree.
    Unknown,
    /// Not the worktree at `path`.
    Away {
        path: String,
        why: NoWorktree,
    },
    Here {
        path: String,
        git_dir: String,
    },
}

/// What to tell of the worktree that is not at `path`, as `why` says.
fn away(path: &str, why: NoWorktree) -> String {
    let next = match why {
        NoWorktree::Missing => {
            "; if it moved, run git worktree repair in it, and if it is gone for good, \
             git worktree prune drops its record too"
        }
        NoWorktree::NotARoot => {
            "; if the main checkout moved, git worktree repair run there mends it"
        }
        NoWorktree::OtherRepository | NoWorktree::OtherWorktree => "",
    };
    format!("{path}: {why}{next}")
}

/// Why the worktree at `top`, for which a command runs, is none of those that
/// it reached, whose roots are `reached`, or None when it is one. Git lists a
/// linked worktree where it was made until it is told of a move, and prunes
/// one that is not there, with its index.
pub(crate) fn astray<'r>(top: &str, reached: impl IntoIterator<Item = &'r str>) -> Option<String> {
    let mut reached = reached.into_iter();
    if reached.any(|root| same_path(root, top).unwrap_or(false)) {
        return None;
    }
    Some(format!(
        "{top}: Git has this worktree at another path; if it was moved without git worktree move, \
         run git worktree repair in it, and then this again"
    ))
}

/// The clone that a worktree belongs to.
pub(crate) struct Checkout<'t> {
    /// The root of that worktree.
    top: &'t str,
    pub(crate) common_dir: String,
    /// The worktrees as Git lists them, the main one first.
    worktrees: Vec<Worktree>,
    /// The main worktree's root, when it is known from here.
    pub(crate) main: Option<String>,
}

impl<'t> Checkout<'t> {
    pub(crate) fn find(git: &Git, top: &'t str) -> Result<Checkout<'t>, Error> {
        Checkout::with(git, top, git.common_dir(top)?)
    }

    /// The clone as [`Checkout::find`] finds it, whose common Git directory
    /// is known already.
    fn with(git: &Git, top: &'t str, common_dir: String) -> Result<Checkout<'t>, Error> {
        let worktrees = git.worktrees(top)?;
        if worktrees.first().is_none_or(|main| main.bare) {
            let why = "a bare repository with worktrees is not supported; if this clone was not \
                       made bare, git config core.bare false mends it";
            return Err(Error::Refused(why.to_owned()));
        }
        let main = git.main_root(top, &common_dir, &worktrees)?;
        Ok(Checkout {
            top,
            common_dir,
            worktrees,
            main,
        })
    }

    /// Each worktree that Git lists, whether it is the main one, and where
    /// it is as far as can be told from here.
    fn reach(&self, git: &Git) -> Result<Vec<(bool, Reach)>, git::Error> {
        let mut found = Vec::new();
        for (index, listed) in self.worktrees.iter().enumerate() {
            let main = index == 0;
            let path = if main {
                self.main.as_deref()
            } else {
                Some(listed.path.as_str())
            };
            let Some(path) = path else {
                found.push((main, Reach::Unknown));
                continue;
            };
            let common = &self.common_dir;
            let reach = match git.worktree_at(path, common, main.then_some(common))? {
                Ok(git_dir) => Reach::Here {
                    path: path.to_owned(),
                    git_dir,
                },
                Err(why) => Reach::Away {
                    path: path.to_owned(),
                    why,
                },
            };
            found.push((main, reach));
        }
        Ok(found)
    }

    /// Whether `reached` is all of the worktrees that Git lists.
    pub(crate) fn all_reached(&self, reached: &[connect::Worktree]) -> bool {
        reached.len() == self.worktrees.len()
    }

    /// Refuses a sidecar that would not stay private at the real path
    /// `store`.
    fn allows(&self, store: &str, home: &str) -> Result<(), Error> {
        let problem = match self.overlap(store, home) {
            Ok(None) => owner_problem(store),
            found => found,
        };
        match problem.map_err(|e| unreadable(store, e))? {
            Some(why) => Err(Error::Refused(why)),
            None => Ok(()),
        }
    }

    /// Why the sidecar at the real path `store`, which need not exist yet,
    /// would be the home directory or overlap a worktree, or None.
    fn overlap(&self, store: &str, home: &str) -> io::Result<Option<String>> {
        if contains(store, home)? {
            let why = format!("the sidecar {store} is the home directory or contains it");
            return Ok(Some(why));
        }
        // The main worktree as Git lists it can be its Git directory instead.
        let linked = self.worktrees[1..].iter().map(|tree| tree.path.as_str());
        for path in linked.chain(self.main.as_deref()).chain([self.top]) {
            if contains(path, store)? || contains(store, path)? {
                let why =
                    format!("the sidecar {store} and the worktree {path} contain one another");
                return Ok(Some(why));
            }
        }
        Ok(None)
    }
}

/// Why the sidecar at `store` is not the user's own, or None.
fn owner_problem(store: &str) -> io::Result<Option<String>> {
    let owned = fs::metadata(store)?.uid() == rustix::process::getuid().as_raw();
    Ok((!owned).then(|| format!("the sidecar {store} is not owned by you")))
}

/// Why a first link of the worktree at `top` to `store`, by `new` or
/// `adopt`, would take the place of another: the clone is linked elsewhere
/// (`linked`), its records name another sidecar (`recorded`), or it is bound
/// to another public ID until it has a remote (`planned`, against `public`).
/// None when it would not.
fn replaces(
    top: &str,
    store: &str,
    linked: Option<&str>,
    recorded: Option<&str>,
    planned: Option<(&str, &RepoId)>,
) -> Option<String> {
    let name = crate::NAME;
    if let Some(linked) = linked.filter(|linked| *linked != store) {
        return Some(format!(
            "{top} is linked to {linked}; run {name} unlink there first, or {name} link to move \
             the link"
        ));
    }
    if let Some(recorded) = recorded.filter(|recorded| *recorded != store) {
        return Some(format!(
            "the tool's records in {top} name {recorded}; run {name} unlink there first"
        ));
    }
    let (planned, _) =
        planned.filter(|(planned, public)| !public::matches_provisional(public, planned))?;
    Some(format!(
        "{top} is bound to {planned} until it has a remote; pass --public {planned}, or unset {}",
        public::PROVISIONAL_KEY
    ))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::git::fixture::Fixture;

    /// A fixture with a checkout of github.com/example/foo in `foo`, a
    /// sidecar for it in `foo-local` and a home directory.
    struct Linked {
        fx: Fixture,
        root: String,
    }

    const MANIFEST: &str = "version = 1\npublic = \"github.com/example/foo\"\n";
    const ORIGIN: &str = "https://github.com/example/foo.git";

    impl Linked {
        fn new() -> Linked {
            let fx = Fixture::new();
            let root = fs::canonicalize(fx.path()).unwrap();
            let root = root.to_str().unwrap().to_owned();
            fx.setup(&["init", "-q", "foo"]);
            let linked = Linked { fx, root };
            linked.in_checkout(&["remote", "add", "origin", ORIGIN]);
            fs::create_dir(linked.at("home")).unwrap();
            linked.sidecar("foo-local", MANIFEST);
            linked
        }

        fn at(&self, name: &str) -> String {
            format!("{}/{name}", self.root)
        }

        fn in_checkout(&self, args: &[&str]) {
            self.fx.setup(&[&["-C", "foo"], args].concat());
        }

        fn sidecar(&self, name: &str, manifest: &str) {
            fs::create_dir_all(self.at(&format!("{name}/.sidecar"))).unwrap();
            fs::write(
                self.at(&format!("{name}/{}", manifest::MANIFEST_PATH)),
                manifest,
            )
            .unwrap();
        }

        fn resolve_from(&self, store: &str, checkout: &str) -> Result<Target, Error> {
            let (home, top) = (self.at("home"), self.at(checkout));
            resolve(&self.fx.git(), &home, store, &top, None)
        }

        fn resolve(&self, store: &str) -> Result<Target, Error> {
            self.resolve_from(&self.at(store), "foo")
        }

        /// Why the link to `store` is refused.
        fn refused(&self, store: &str) -> String {
            match self.resolve(store) {
                Err(Error::Refused(why) | Error::Mismatch(why)) => why,
                other => panic!("{store}: {other:?}"),
            }
        }
    }

    #[test]
    fn a_link_leads_to_the_sidecars_real_path() {
        let l = Linked::new();
        let target = l.resolve("foo-local").unwrap();
        assert_eq!(target.store, l.at("foo-local"));
        assert_eq!(target.manifest.public.to_string(), "github.com/example/foo");
        symlink(l.at("foo-local"), l.at("link")).unwrap();
        assert_eq!(l.resolve("link").unwrap(), target);
    }

    #[test]
    fn a_relative_link_is_refused() {
        let l = Linked::new();
        for relative in ["", "foo-local", "../foo-local"] {
            let Err(Error::Refused(why)) = l.resolve_from(relative, "foo") else {
                panic!("{relative:?} was not refused");
            };
            let want = format!("the link {relative} is not an absolute path");
            assert_eq!(why, want);
        }
    }

    #[test]
    fn a_link_the_system_cannot_follow_is_refused() {
        let l = Linked::new();
        fs::write(l.at("file"), "").unwrap();
        // Taken as text, both lead to the sidecar.
        for through in ["missing", "file"] {
            let link = format!("{through}/../foo-local");
            let want = format!("the link {} does not lead to a directory", l.at(&link));
            assert_eq!(l.refused(&link), want);
        }
    }

    #[test]
    fn the_manifests_error_stays_apart() {
        let l = Linked::new();
        fs::create_dir(l.at("plain")).unwrap();
        fs::write(l.at("file"), "").unwrap();
        for store in ["plain", "file", "missing"] {
            let got = l.resolve(store);
            assert!(
                matches!(got, Err(Error::Manifest(manifest::Error::Unreadable(_)))),
                "{store}: {got:?}"
            );
        }
        l.sidecar("bad", "version = 1\npublic = \"foo\"\n");
        let invalid = l.resolve("bad");
        assert!(
            matches!(invalid, Err(Error::Manifest(manifest::Error::Invalid(_)))),
            "{invalid:?}"
        );
    }

    #[test]
    fn a_newer_manifest_or_an_invalid_module_is_left_to_the_caller() {
        let l = Linked::new();
        l.sidecar("newer", &MANIFEST.replace('1', "2"));
        assert!(l.resolve("newer").unwrap().manifest.newer());
        l.sidecar("module", &format!("{MANIFEST}[handoff]\n"));
        assert_eq!(l.resolve("module").unwrap().manifest.problems().len(), 1);
    }

    #[test]
    fn the_checkout_must_be_the_manifests_public() {
        let l = Linked::new();
        l.in_checkout(&["remote", "set-url", "origin", "https://github.com/a/b"]);
        let want = format!("{}: no remote matches github.com/example/foo", l.at("foo"));
        assert_eq!(l.refused("foo-local"), want);
        l.in_checkout(&["remote", "remove", "origin"]);
        let want = format!("{}: the checkout has no remote", l.at("foo"));
        assert_eq!(l.refused("foo-local"), want);
        // What an explicit link recorded until there is a remote.
        let binding = ["config", public::PROVISIONAL_KEY, "github.com/example/foo"];
        l.in_checkout(&binding);
        l.resolve("foo-local").unwrap();
    }

    #[test]
    fn an_ssh_host_alias_is_resolved() {
        let mut l = Linked::new();
        l.in_checkout(&["remote", "set-url", "origin", "gh:example/foo.git"]);
        l.fx.stub("ssh", "echo 'hostname github.com'\necho 'port 22'");
        l.resolve("foo-local").unwrap();
    }

    #[test]
    fn the_sidecar_and_a_worktree_may_not_contain_one_another() {
        let l = Linked::new();
        let overlap = |store: &str, worktree: &str| {
            let want = format!(
                "the sidecar {} and the worktree {} contain one another",
                l.at(store),
                l.at(worktree)
            );
            assert_eq!(l.refused(store), want);
        };
        l.sidecar("foo/inner", MANIFEST);
        overlap("foo/inner", "foo");
        // Any worktree of the clone counts, not only the one asked from.
        let add = ["worktree", "add", "-q", "--orphan"];
        l.in_checkout(&[&add[..], &["../foo-local/topic"]].concat());
        overlap("foo-local", "foo-local/topic");
        // A worktree whose directory is gone could come back.
        fs::remove_dir_all(l.at("foo-local/topic")).unwrap();
        overlap("foo-local", "foo-local/topic");
        l.in_checkout(&["worktree", "prune"]);
        l.resolve("foo-local").unwrap();
        // From a linked worktree, the main one still counts.
        l.in_checkout(&[&add[..], &["-b", "other", "../other"]].concat());
        let inner = l.resolve_from(&l.at("foo/inner"), "other");
        assert!(matches!(inner, Err(Error::Refused(_))), "{inner:?}");
        assert!(l.resolve_from(&l.at("foo-local"), "other").is_ok());
    }

    #[test]
    fn the_home_directory_is_no_sidecar() {
        let l = Linked::new();
        l.sidecar("home", MANIFEST);
        let want = |store: &str| {
            let store = l.at(store);
            format!("the sidecar {store} is the home directory or contains it")
        };
        assert_eq!(l.refused("home"), want("home"));
        l.sidecar("above", MANIFEST);
        fs::rename(l.at("home"), l.at("above/home")).unwrap();
        symlink(l.at("above/home"), l.at("home")).unwrap();
        assert_eq!(l.refused("above"), want("above"));
    }

    #[test]
    fn the_sidecar_must_be_your_own() {
        // Root owns everything a test can count on finding.
        if rustix::process::getuid().is_root() {
            return;
        }
        let problem = owner_problem("/usr").unwrap();
        let want = "the sidecar /usr is not owned by you";
        assert_eq!(problem.as_deref(), Some(want));
    }

    #[test]
    fn a_bare_repository_with_worktrees_is_refused() {
        let l = Linked::new();
        l.fx.setup(&["init", "-q", "--bare", "bare"]);
        l.fx.setup(&[
            "-C", "bare", "worktree", "add", "-q", "--orphan", "../topic",
        ]);
        l.fx.setup(&["-C", "bare", "remote", "add", "origin", ORIGIN]);
        let got = l.resolve_from(&l.at("foo-local"), "topic").unwrap_err();
        let want = "a bare repository with worktrees is not supported; if this clone was not \
                    made bare, git config core.bare false mends it";
        assert_eq!(got.to_string(), want);
    }

    #[test]
    fn a_separate_git_dir_is_no_worktree() {
        let l = Linked::new();
        // The Git directory is in the sidecar; no worktree is.
        l.fx.setup(&[
            "init",
            "-q",
            "--separate-git-dir",
            "foo-local/meta",
            "apart",
        ]);
        l.fx.setup(&["-C", "apart", "remote", "add", "origin", ORIGIN]);
        l.fx.setup(&[
            "-C",
            "apart",
            "worktree",
            "add",
            "-q",
            "--orphan",
            "../linked",
        ]);
        for checkout in ["apart", "linked"] {
            let target = l.resolve_from(&l.at("foo-local"), checkout);
            assert!(target.is_ok(), "{checkout}: {target:?}");
        }
        // The main worktree is found from itself.
        l.sidecar("apart/inner", MANIFEST);
        let inner = l.resolve_from(&l.at("apart/inner"), "apart");
        assert!(matches!(inner, Err(Error::Refused(_))), "{inner:?}");
    }

    #[test]
    fn gits_failure_is_not_a_link_that_does_not_hold() {
        let mut l = Linked::new();
        l.fx.set_env("PATH", "/nonexistent");
        let got = l.resolve("foo-local");
        assert!(matches!(got, Err(Error::Git(_))), "{got:?}");
        // Nor is one that is stopped while it gives the remote's URL.
        l.fx.stub(
            "git",
            "case \"$*\" in *get-url*) kill -KILL $$ ;; esac\nPATH=$REAL_PATH exec git \"$@\"",
        );
        let got = l.resolve("foo-local");
        assert!(matches!(got, Err(Error::Git(_))), "{got:?}");
        let why = "git remote get-url -- origin: exit -9";
        assert_eq!(got.unwrap_err().to_string(), why);
    }
}

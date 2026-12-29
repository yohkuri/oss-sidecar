//! `new`: makes a sidecar from a template beside the main checkout, with
//! its first commit, and links it. It checks what would make it or the link
//! refuse before it writes anything. See "new" and "Where `new` puts the
//! sidecar" under CLI in docs/design.md.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};

use rustix::fs::Mode;

use super::publish::{self, Plan};
use super::template::{File, Template};
use super::{Checkout, Reach, astray, connect, replaces};
use crate::base::posix_path::{basename, dirname, join, realpath};
use crate::base::shlex::quote;
use crate::connection::{aside, exclude};
use crate::fsx::{Component, Dir, FileType, fstat, path_kind};
use crate::git::{Call, Git};
use crate::manifest::{self, MANIFEST_PATH};
use crate::modules::translations;
use crate::ownership::Records;
use crate::prelude::STORE_KEY;
use crate::public::{PROVISIONAL_KEY, RepoId, any_remote_matches, parse_public, portable_id};
use crate::report::Report;
use crate::rt::interrupt;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const COMMIT_MESSAGE: &str = "chore: initialize sidecar";

/// The rules that the sidecar's root `.gitignore` needs, for the
/// directories that hold per-machine files.
const RULES: [&str; 2] = ["/.state/", "/translations/"];

/// Where a clone linked to the sidecar puts what it keeps there.
const STATE: &str = ".state";

pub(super) const GITIGNORE: &str = ".gitignore";

/// What the user asks of [`new`].
#[derive(Debug, Clone, Copy)]
pub struct Wanted<'a> {
    /// The sidecar's directory name.
    pub name: Option<&'a str>,
    /// The public ID.
    pub public: Option<&'a str>,
    /// The personal template.
    pub template: Option<&'a str>,
    /// Whether to create the sidecar's repository on GitHub too, and to push
    /// the first commit to it.
    pub remote: bool,
}

/// Creates a sidecar beside the main checkout of the worktree at `top`, as
/// `wanted`, and links that clone to it. `home` is the user's home
/// directory.
///
/// What would stop it before the link stops it before it writes anything,
/// and a sidecar left half made is removed, after Ctrl-C too. What was done
/// goes to `report`, also before an error stops it; a link that fails leaves
/// the sidecar, and says how to resume. So does a repository on GitHub that
/// could not be made or pushed to, which does not stop the link. Returns the
/// roots of the worktrees that the link reached.
pub fn new(
    git: &Git,
    home: &str,
    top: &str,
    wanted: Wanted,
    report: &mut Report,
) -> Result<Vec<String>> {
    if wanted.remote {
        publish::require_terminal()?;
    }
    let checkout = Checkout::find(git, top)?;
    let Some(main) = checkout.main.as_deref() else {
        let why = format!(
            "the main checkout's root is unknown from {top}; run {} new in the main checkout",
            crate::NAME
        );
        return Err(why.into());
    };
    let default = format!("{}-local", basename(main));
    let store_name = wanted.name.unwrap_or(&default);
    let Some(component) = Component::new(store_name) else {
        return Err(format!("--name {}: not one directory name", quote(store_name)).into());
    };
    let parent = dirname(main);
    let store = join(parent, store_name);
    if path_kind(&store)?.is_some() {
        let name = crate::NAME;
        // As one that Ctrl-C kept from its link.
        let why = if manifest::present(&store) {
            format!(
                "is a sidecar already; {name} link {} run there links it",
                quote(top)
            )
        } else {
            format!("already exists; {name} adopt takes a sidecar built by hand")
        };
        return Err(format!("{store} {why}").into());
    }
    let (public, provisional) = find_public(git, top, wanted.public)?;
    let parent = realpath(parent)?;
    let real = join(&parent, store_name);
    if let Some(why) = checkout.overlap(&real, home)? {
        return Err(why.into());
    }
    // Not as if there were none where the config around it does not read, nor
    // where the environment or another file system ends the search below it: a
    // git add there will not.
    let unbounded = git.env_with(&[
        ("GIT_CEILING_DIRECTORIES", ""),
        ("GIT_DISCOVERY_ACROSS_FILESYSTEM", "1"),
    ]);
    if let Some(outer) = Git::new(git.deadline(), &unbounded).toplevel(&parent)?
        && shows(git, &outer, &real)?
    {
        let name = crate::NAME;
        let ignore = match real.strip_prefix(&outer) {
            Some(below) => {
                let file = exclude::path(&git.common_dir(&outer)?);
                format!("add {below}/ to {file} and run this again, or ")
            }
            None => String::new(),
        };
        let why = format!(
            "{real} would be in the working tree of {outer}, whose git add would take it; {ignore}\
             make a Git repository with a config.md outside that, and run {name} adopt <sidecar> {}",
            quote(top)
        );
        return Err(why.into());
    }
    check_first(git, &checkout, &real, provisional.then_some(&public))?;
    let template = match wanted.template {
        Some(name) => Template::load(home, name)?,
        None => Template::builtin(),
    };
    let manifest = template.manifest(&public)?;
    let mut files = template.files;
    files.insert(MANIFEST_PATH.to_owned(), manifest.into_bytes().into());
    let plan = match wanted.remote {
        true => Some(Plan::confirmed(git, store_name)?),
        false => None,
    };

    let parent = Dir::open(&parent)?;
    let making = interrupt::hold();
    let made = parent.make(component, Mode::from(0o777));
    let made = made.map_err(|e| format!("{real}: {e}"))?;
    if let Err(why) = build(git, &real, &made, files) {
        return Err(match remove_made(&parent, component, &made, &real) {
            Ok(true) => why,
            Ok(false) => {
                let moved = aside::moved(&real).unwrap_or_default();
                let yours = match moved.is_empty() {
                    true => String::new(),
                    false => format!("; files of yours are there: {}", moved.join(", ")),
                };
                format!(
                    "{why}; {real} stays, since something was put in its {STATE}/ meanwhile, as \
                     by a clone that was linked there before{yours}"
                )
                .into()
            }
            Err(e) => format!("{why}; could not remove {real}: {e}").into(),
        });
    }
    drop(making);
    report.add(
        "created",
        format!(
            "{real}, for {public}, from the {} template, with its first commit",
            template.name
        ),
    );
    if let Some(plan) = plan {
        plan.publish(git, &real, report);
    }
    link_first(git, home, &real, top, report)
}

/// Whether Git would show the directory at the real path `directory`, once it
/// is there, in the worktree around it, whose root is `outer`, as a submodule's
/// parent has it.
fn shows(git: &Git, outer: &str, directory: &str) -> Result<bool> {
    let directory = format!("{directory}/");
    let args = ["check-ignore", "--quiet", "--", &directory];
    Ok(git.ask(&args, outer)?.is_none())
}

/// Links the clone of the worktree at `top` to the finished sidecar at
/// `store`, and returns the roots of the worktrees that it reached. An error
/// says how to resume.
pub(super) fn link_first(
    git: &Git,
    home: &str,
    store: &str,
    top: &str,
    report: &mut Report,
) -> Result<Vec<String>> {
    connect::link(git, home, Some(store), top, false, true, report).map_err(|why| {
        let (name, top) = (crate::NAME, quote(top));
        format!("{why}; the sidecar {store} stays, and {name} link {top} run there resumes").into()
    })
}

/// The public ID of the checkout at `top`, and whether it has no remote,
/// so that the link records the ID until it has one. A `given` ID must be
/// named by a remote; without one, the remotes must name a single
/// repository.
pub(super) fn find_public(git: &Git, top: &str, given: Option<&str>) -> Result<(RepoId, bool)> {
    let public = given
        .map(|given| match parse_public(given) {
            // As at the end of a URL; no remote would match it.
            Some(_) if given.ends_with(".git") => {
                Err("the ID given as --public ends in .git, which is not part of the name")
            }
            Some(public) => Ok((given, public)),
            // Not shown: it may be a remote's URL with a password.
            None => Err("the ID given as --public is not host/owner/name"),
        })
        .transpose()?;
    let names = git.remotes(top)?;
    if names.is_empty() {
        return public
            .map(|(_, public)| (public, true))
            .ok_or_else(|| format!("{top} has no remote; pass --public <host/owner/name>").into());
    }
    if let Some((given, public)) = public {
        if !any_remote_matches(git, &public, top, &names)? {
            return Err(format!("--public {given}: no remote of {top} names it").into());
        }
        return Ok((public, false));
    }
    let mut found: Vec<RepoId> = Vec::new();
    for name in &names {
        // A remote with no fetch URL, such as a push-only one, names none.
        let Some(url) = git.remote_fetch_url(top, name)? else {
            continue;
        };
        if let Some(repo) = portable_id(&url, |host| git.ssh_hostname(host))?
            && !found.iter().any(|known| known.key() == repo.key())
        {
            found.push(repo);
        }
    }
    match found.len() {
        0 => Err(format!(
            "no remote URL of {top} names a repository the tool can match; add a remote that \
             names the public repository, or with no remote at all, pass --public \
             <host/owner/name>"
        )
        .into()),
        1 => Ok((found.remove(0), false)),
        count => {
            let listed: Vec<String> = found.iter().map(RepoId::to_string).collect();
            let listed = listed.join(", ");
            Err(format!(
                "the remotes name {count} repositories ({listed}); pass --public with one of them"
            )
            .into())
        }
    }
}

/// Refuses, before anything is written, what the first link would refuse:
/// another link, records that name another sidecar, another provisional
/// public ID (`provisional`, when the checkout has no remote), or records
/// that cannot be read, and a worktree that Git has at another path. It takes
/// no lock, which would write.
pub(super) fn check_first(
    git: &Git,
    checkout: &Checkout,
    store: &str,
    provisional: Option<&RepoId>,
) -> Result<()> {
    let top = checkout.top;
    let linked = git.config_get(top, STORE_KEY)?;
    let (mut roots, mut git_dirs) = (Vec::new(), Vec::new());
    for (_, reach) in checkout.reach(git)? {
        if let Reach::Here { path, git_dir } = reach {
            roots.push(path);
            git_dirs.push(git_dir);
        }
    }
    if let Some(why) = astray(top, roots.iter().map(String::as_str)) {
        return Err(why.into());
    }
    let git_dirs = git_dirs.iter().map(String::as_str);
    let records = Records::load(&checkout.common_dir, git_dirs)?;
    let planned = match provisional {
        Some(_) => git.config_get(top, PROVISIONAL_KEY)?,
        None => None,
    };
    let recorded = records.common().store();
    let planned = planned.as_deref().zip(provisional);
    match replaces(top, store, linked.as_deref(), recorded, planned) {
        Some(why) => Err(why.into()),
        None => Ok(()),
    }
}

/// Initializes and commits a sidecar in the empty directory `dir` at
/// `store`, with `files` and the rules its `.gitignore` lacks.
fn build(git: &Git, store: &str, dir: &Dir, mut files: Files) -> Result<()> {
    // Without the user's template directory, whose hooks would run.
    git.run(&["init", "--quiet", "--template="], store, Call::CHECKED)?;
    let mut gitignore = files.remove(GITIGNORE).unwrap_or_default();
    add_rules(&mut gitignore.content);
    files.insert(GITIGNORE.to_owned(), gitignore);
    // Whatever the template's and the user's own ignore rules say, but not what
    // a link or a hook puts there meanwhile.
    let mut add = vec!["--literal-pathspecs", "add", "--force", "--"];
    for (path, file) in &files {
        add.push(path);
        create(dir, path, file.executable)
            .and_then(|mut made| made.write_all(&file.content))
            .map_err(|e| format!("{store}/{path}: {e}"))?;
    }
    git.run(&add, store, Call::CHECKED)?;
    git.run(
        &["commit", "--quiet", "-m", COMMIT_MESSAGE],
        store,
        Call::CHECKED,
    )?;
    match translations::unusable(git, store)? {
        Some(why) => Err(why.into()),
        None => Ok(()),
    }
}

/// The files `new` writes, by their path with slashes in the sidecar.
type Files = BTreeMap<String, File>;

/// Makes the new file at `path`, with slashes, below `dir`, and the
/// directories it needs there.
fn create(dir: &Dir, path: &str, executable: bool) -> io::Result<fs::File> {
    let parts: Option<Vec<Component>> = path.split('/').map(Component::new).collect();
    let Some((name, parents)) = parts.as_deref().and_then(<[_]>::split_last) else {
        return Err(io::Error::other(format!("{path}: not a relative path")));
    };
    let mut opened = None;
    for part in parents {
        let parent = opened.as_ref().unwrap_or(dir);
        opened = Some(parent.child(*part, Some(Mode::from(0o777)))?);
    }
    opened
        .as_ref()
        .unwrap_or(dir)
        .create_excl(*name, Mode::from(if executable { 0o777 } else { 0o666 }))
}

/// Appends the rules that the `.gitignore` with `content` does not hold yet,
/// and returns them.
pub(super) fn add_rules(content: &mut Vec<u8>) -> Vec<&'static str> {
    let bare = |line: &[u8]| {
        String::from_utf8_lossy(line)
            // What Git passes over: a space before or a tab is part of a rule.
            .trim_end_matches([' ', '\r'])
            .trim_matches('/')
            .to_owned()
    };
    let held: Vec<String> = content.split(|byte| *byte == b'\n').map(bare).collect();
    let mut missing = RULES.to_vec();
    missing.retain(|rule| !held.contains(&bare(rule.as_bytes())));
    if !missing.is_empty() && !content.is_empty() && !content.ends_with(b"\n") {
        content.push(b'\n');
    }
    for rule in &missing {
        content.extend_from_slice(format!("{rule}\n").as_bytes());
    }
    missing
}

/// Removes the directory at `path` that this run made, and holds open as
/// `made`, `name` in `parent`, if the path still names that one, and returns
/// whether nothing is left to tell of. It stays once it has a `.state/`: a clone
/// linked to that path before finds a sidecar there already, and what it puts
/// there may be the user's.
fn remove_made(parent: &Dir, name: Component, made: &Dir, path: &str) -> Result<bool> {
    if !fstat(&Dir::open(path)?)?.same_file(&fstat(made)?) {
        return Ok(true);
    }
    // By its name, which may be in another case. The names come first, so that
    // one that comes to be there later is not among them.
    let names = made.names()?;
    let used = || match made.stat_nofollow(Component::of(STATE)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        found => found.map(|_| true),
    };
    if used()? {
        return Ok(false);
    }
    remove_all(made, &names)?;
    match parent.remove_dir(name) {
        Err(_) if used()? => Ok(false),
        removed => Ok(removed.map(|()| true)?),
    }
}

/// Removes `names` in `dir`, each with what is in it, through no symlink.
fn remove_all(dir: &Dir, names: &[String]) -> io::Result<()> {
    for name in names {
        let name = Component::new(name).ok_or(io::ErrorKind::InvalidFilename)?;
        if dir.stat_nofollow(name)?.kind() == FileType::Directory {
            let below = dir.child(name, None)?;
            remove_all(&below, &below.names()?)?;
            dir.remove_dir(name)?;
        } else {
            dir.unlink(name)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::base::testdir::{TestDir, names};

    #[test]
    fn what_was_not_finished_goes_unless_a_clone_uses_it() {
        let unfinished = |dir: &TestDir| {
            fs::create_dir_all(dir.at("s/.git/objects/ab")).unwrap();
            fs::create_dir(dir.at("theirs")).unwrap();
            for path in ["s/config.md", "s/.git/objects/ab/c", "theirs/a"] {
                fs::write(dir.at(path), "").unwrap();
            }
            symlink(dir.at("theirs"), dir.at("s/link")).unwrap();
        };
        let remove = |dir: &TestDir| {
            let parent = Dir::open(dir.path()).unwrap();
            let name = Component::of("s");
            let made = parent.child(name, None).unwrap();
            remove_made(&parent, name, &made, &dir.at("s")).unwrap()
        };
        let dir = TestDir::new();
        unfinished(&dir);
        assert!(remove(&dir));
        assert_eq!(names(dir.path()), ["theirs"]);
        assert_eq!(names(&dir.at("theirs")), ["a"]);
        for state in [".state", ".STATE"] {
            let dir = TestDir::new();
            unfinished(&dir);
            fs::create_dir(dir.at(&format!("s/{state}"))).unwrap();
            // The other is one only where the file system ignores case.
            if fs::exists(dir.at("s/.state")).unwrap() {
                assert!(!remove(&dir));
                assert_eq!(names(&dir.at("s")).len(), 4);
            }
        }
    }

    #[test]
    fn rules_that_are_not_there_come_last() {
        for (content, want) in [
            ("", "/.state/\n/translations/\n"),
            ("x", "x\n/.state/\n/translations/\n"),
            (
                ".state\n!translations/\n",
                ".state\n!translations/\n/translations/\n",
            ),
            // Nothing to add changes nothing, a missing line feed included.
            ("/.state/ \r\ntranslations/", "/.state/ \r\ntranslations/"),
            // To Git, these are rules for other names.
            (
                " /.state/\ntranslations/\t\n",
                " /.state/\ntranslations/\t\n/.state/\n/translations/\n",
            ),
        ] {
            let mut content = content.as_bytes().to_vec();
            add_rules(&mut content);
            assert_eq!(content, want.as_bytes());
        }
    }
}

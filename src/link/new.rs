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
use crate::fsx::{Component, Dir, path_kind};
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

const GITIGNORE: &str = ".gitignore";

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
/// and a sidecar that could not be finished stays, which the error says, or
/// after Ctrl-C a line on stderr. What was done goes to `report`, also before
/// an error stops it; a link that fails leaves the sidecar, and says how to
/// resume. So does a repository on GitHub that could not be made or pushed to,
/// which does not stop the link. Returns the roots of the worktrees that the
/// link reached.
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
            "already exists; --name gives the sidecar another name".to_owned()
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
        let ignore = match real.strip_prefix(&outer) {
            Some(below) => {
                let file = exclude::path(&git.common_dir(&outer)?);
                // As a pattern that matches only itself.
                let mut rule = String::new();
                for c in below.chars() {
                    if matches!(c, '\\' | '*' | '?' | '[') {
                        rule.push('\\');
                    }
                    rule.push(c);
                }
                format!("add {rule}/ to {file}, which a .gitignore there can override,")
            }
            None => "have Git ignore it there".to_owned(),
        };
        let why = format!(
            "{real} would be in the working tree of {outer}, whose git add would take it; {ignore} \
             and run this again"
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
        // Nothing is removed: another program may have put something there by now.
        let moved = aside::moved(&real).unwrap_or_default();
        let yours = match moved.is_empty() {
            true => String::new(),
            false => format!(", once you have moved your files out: {}", moved.join(", ")),
        };
        let stays = format!(
            "{real} stays, not finished; to start over, rm -rf {}{yours}",
            quote(&real)
        );
        // An interrupted command ends with the hold.
        if interrupt::pending() {
            let _ = writeln!(io::stderr(), "{} new: {stays}", crate::NAME);
        }
        return Err(format!("{why}; {stays}").into());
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
fn link_first(
    git: &Git,
    home: &str,
    store: &str,
    top: &str,
    report: &mut Report,
) -> Result<Vec<String>> {
    connect::link(git, home, Some(store), top, true, report).map_err(|why| {
        let (name, top) = (crate::NAME, quote(top));
        format!("{why}; the sidecar {store} stays, and {name} link {top} run there resumes").into()
    })
}

/// The public ID of the checkout at `top`, and whether it has no remote,
/// so that the link records the ID until it has one. A `given` ID must be
/// named by a remote; without one, the remotes must name a single
/// repository.
fn find_public(git: &Git, top: &str, given: Option<&str>) -> Result<(RepoId, bool)> {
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
fn check_first(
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
    let mut paths = Vec::new();
    for (path, file) in &files {
        paths.extend_from_slice(path.as_bytes());
        paths.push(0);
        create(dir, path, file.executable)
            .and_then(|mut made| made.write_all(&file.content))
            .map_err(|e| format!("{store}/{path}: {e}"))?;
    }
    // Not in a repository around it, should this one's be gone.
    let within = git.env_with(&[("GIT_CEILING_DIRECTORIES", dirname(store))]);
    let git = &Git::new(git.deadline(), &within);
    let add = [
        "--literal-pathspecs",
        "add",
        "--force",
        "--pathspec-from-file=-",
        "--pathspec-file-nul",
    ];
    let call = Call {
        input: Some(&paths),
        ..Call::CHECKED
    };
    git.run(&add, store, call)?;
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

/// Appends the rules that the `.gitignore` with `content` does not hold yet.
fn add_rules(content: &mut Vec<u8>) {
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
}

#[cfg(test)]
mod tests {
    use super::*;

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

//! `new`: makes a sidecar from the built-in template beside the main
//! checkout, with its first commit, and links it. It checks what would make
//! it or the link refuse before it writes anything. See "new" and "Where
//! `new` puts the sidecar" under CLI in docs/design.md.

use std::collections::HashMap;
use std::fs;
use std::io::Write;

use rustix::fs::Mode;

use super::{Checkout, Reach, connect, replaces};
use crate::base::json::Value;
use crate::base::posix_path::{basename, dirname, join, realpath};
use crate::base::shlex::quote;
use crate::fsx::{Component, Dir, Found, Stat, fstat, path_kind, read_regular};
use crate::git::{self, Call, Git, SSH_TIMEOUT};
use crate::manifest::{self, MANIFEST_PATH, SUPPORTED_VERSION};
use crate::modules::translations;
use crate::ownership::Records;
use crate::prelude::STORE_KEY;
use crate::public::{
    PROVISIONAL_KEY, RepoId, Resolved, matching_remote, parse_public, portable_id,
};
use crate::report::Report;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const COMMIT_MESSAGE: &str = "chore: initialize sidecar";

/// The tables of the built-in template's manifest, after `version` and
/// `public`.
const MODULES: &str = r#"[handoff]
sections = ["Next", "Considered and dropped", "Done"]

[guard]
forbid = ["handoff/"]
"#;

/// The built-in template's `config.md`.
const CONFIG: &str = "# Personal instructions

This file holds the user's own instructions for this project. It lives in a
private sidecar repository beside the public checkout, and has the same
authority as AGENTS.md.

## Keeping the sidecar private

- Never write the sidecar's path, its name or anything from it into files the
  public checkout tracks, or into the public repository's commit messages,
  branch names, issues or pull requests.
- When a permission is missing, report it. Do not move personal files into
  the checkout to work around it.

## Handoff

The sidecar keeps one handoff note per branch, `handoff/<name>.md`. The
session start names the current branch's note. It is a working memo shared
by every agent.

- Read it at the start of a session. If `branch:` or `head:` differs from the
  checkout, treat the rest as stale and do not act on it.
- Before acting on it, check the working tree: the note describes
  uncommitted work too.
- Rewrite it rather than append to it. It describes the current state, not a
  log.
- Keep its header: `branch:` with the full ref on the first line, and `head:`
  with the full commit id, or `unborn`, on the second.
- Use exactly the three sections `## Next`, `## Considered and dropped` and
  `## Done`. Start each item with its claim in bold, and give
  the evidence below it.
- Leave out what `git status`, `git log` or the tests tell. Write rejected
  approaches and why, hypotheses not yet tested, and the next steps.
";

/// The sidecar's root `.gitignore`: the directories that hold per-machine
/// files, and Python's caches.
const GITIGNORE: &str = "/.state/\n/translations/\n__pycache__/\n";

/// Creates a sidecar beside the main checkout of the worktree at `top`, and
/// links that clone to it; returns the sidecar's real path. `name` is its
/// directory name, and `public` the public ID when it is given. `home` is
/// the user's home directory.
///
/// What would stop it before the link stops it before it writes anything,
/// and a sidecar left half made is removed. What the link did goes to
/// `report`; a link that fails leaves the sidecar, and says how to resume.
pub fn new(
    git: &Git,
    home: &str,
    top: &str,
    name: Option<&str>,
    public: Option<&str>,
    report: &mut Report,
) -> Result<Outcome> {
    let checkout = Checkout::find(git, top)?;
    let Some(main) = checkout.main.as_deref() else {
        let why = format!(
            "the main checkout's root is unknown from {top}; run {} new in the main checkout",
            crate::NAME
        );
        return Err(why.into());
    };
    let default = format!("{}-local", basename(main));
    let store_name = name.unwrap_or(&default);
    let Some(component) = Component::new(store_name) else {
        return Err(format!("--name {}: not one directory name", quote(store_name)).into());
    };
    let parent = dirname(main);
    let store = join(parent, store_name);
    if path_kind(&store)?.is_some() {
        return Err(format!("{store} already exists").into());
    }
    let (public, provisional) = find_public(git, top, public)?;
    let parent = realpath(parent)?;
    let real = join(&parent, store_name);
    if let Some(why) = checkout.overlap(&real, home)? {
        return Err(why.into());
    }
    check_first(git, &checkout, &real, provisional.then_some(&public))?;
    let manifest = manifest_text(&public)?;

    let parent = Dir::open(&parent)?;
    let made = parent.make(component, Mode::from(0o777))?;
    let identity = fstat(&made)?;
    if let Err(why) = build(git, &real, &made, &manifest) {
        drop(made);
        return Err(match remove_made(&identity, &real) {
            Ok(()) => why,
            Err(e) => format!("{why}; could not remove {real}: {e}").into(),
        });
    }
    report.add(
        "created",
        format!("{real}, from the built-in template, with its first commit"),
    );
    Ok(
        match connect::link(git, home, Some(&real), top, false, true, report) {
            Ok(worktrees) => Outcome::Linked(worktrees),
            Err(why) => {
                let (name, top) = (crate::NAME, quote(top));
                let resume =
                    format!("the sidecar {real} stays, and {name} link {top} run there resumes");
                Outcome::Unlinked(format!("{why}; {resume}").into())
            }
        },
    )
}

/// How `new` ended once the sidecar was made.
#[derive(Debug)]
pub enum Outcome {
    /// The roots of the worktrees the link reached.
    Linked(Vec<String>),
    /// Why the link failed, and how to resume it.
    Unlinked(Box<dyn std::error::Error>),
}

/// The public ID of the checkout at `top`, and whether it has no remote,
/// so that the link records the ID until it has one. A `given` ID must be
/// named by a remote; without one, the remotes must name a single
/// repository.
fn find_public(git: &Git, top: &str, given: Option<&str>) -> Result<(RepoId, bool)> {
    let public = match given {
        Some(given) => match parse_public(given) {
            Some(public) => Some(public),
            None => return Err(format!("--public {given}: not host/owner/name").into()),
        },
        None => None,
    };
    let names = git.remotes(top)?;
    if names.is_empty() {
        let why = format!("{top} has no remote; pass --public <host/owner/name>");
        return public
            .map(|public| (public, true))
            .ok_or_else(|| why.into());
    }
    // One `ssh -G` an alias, however many remotes name it.
    let mut resolved = HashMap::new();
    let mut resolve = |host: &str| -> Resolved {
        let found = resolved.entry(host.to_owned());
        found
            .or_insert_with(|| git.ssh_hostname(host, SSH_TIMEOUT))
            .clone()
    };
    if let Some(public) = public {
        if matching_remote(git, &public, top, &names, &mut resolve)?.is_none() {
            let given = given.unwrap_or_default();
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
        if let Some(repo) = portable_id(&url, &mut resolve)?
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
/// that cannot be read. It takes no lock, which would write.
fn check_first(
    git: &Git,
    checkout: &Checkout,
    store: &str,
    provisional: Option<&RepoId>,
) -> Result<()> {
    let top = checkout.top;
    let linked = git.config_get(top, STORE_KEY)?;
    let mut git_dirs = Vec::new();
    for (_, reach) in checkout.reach(git)? {
        if let Reach::Here { git_dir, .. } = reach {
            git_dirs.push(git_dir);
        }
    }
    let records = Records::load(&checkout.common_dir, git_dirs.iter().map(String::as_str))?;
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

/// The manifest for the sidecar: `version` and `public`, then the built-in
/// template's tables. One that `link` would not read is an error.
fn manifest_text(public: &RepoId) -> Result<String> {
    // A JSON string is a valid TOML basic string.
    let public = Value::from(public.to_string());
    let text = format!("version = {SUPPORTED_VERSION}\npublic = {public}\n\n{MODULES}");
    let parsed = manifest::parse(&text, MANIFEST_PATH)?;
    let problems = parsed.problems();
    if !problems.is_empty() {
        return Err(format!("{MANIFEST_PATH}: {}", problems.join("; ")).into());
    }
    Ok(text)
}

/// The files `new` writes, by their path in the sidecar.
fn files(manifest: &str) -> [(&'static str, &str); 3] {
    [
        (".gitignore", GITIGNORE),
        (MANIFEST_PATH, manifest),
        ("config.md", CONFIG),
    ]
}

/// Initializes, commits and checks a sidecar in the empty directory `dir`
/// at `store`.
fn build(git: &Git, store: &str, dir: &Dir, manifest: &str) -> Result<()> {
    // Without the user's template directory, whose hooks would run.
    git.run(&["init", "--quiet", "--template="], store, Call::CHECKED)?;
    let sidecar = dir.make(Component::of(".sidecar"), Mode::from(0o777))?;
    for (path, content) in files(manifest) {
        let (at, name) = opened(dir, &sidecar, path);
        at.create_excl(name, Mode::from(0o666))?
            .write_all(content.as_bytes())?;
    }
    git.run(&["add", "--all"], store, Call::CHECKED)?;
    git.run(
        &["commit", "--quiet", "-m", COMMIT_MESSAGE],
        store,
        Call::CHECKED,
    )?;
    check_commit(git, store, manifest)?;
    if let Some(why) = translations::unusable(git, store)? {
        return Err(why.into());
    }
    // After the commit's hooks, at the paths that the tool reads them from.
    for (path, content) in files(manifest) {
        let found = read_regular(store, path)?;
        if !matches!(found, Found::File(found) if found == content.as_bytes()) {
            let why =
                format!("{store}/{path} changed after the first commit; a Git hook changed it");
            return Err(why.into());
        }
    }
    Ok(())
}

/// The directory that holds `path`, of the sidecar's root `dir` and its
/// `.sidecar`, and its name there.
fn opened<'d>(dir: &'d Dir, sidecar: &'d Dir, path: &'static str) -> (&'d Dir, Component<'static>) {
    match path.split_once('/') {
        Some((_, name)) => (sidecar, Component::of(name)),
        None => (dir, Component::of(path)),
    }
}

/// Checks that HEAD holds every file `new` wrote as a regular file with
/// what it wrote, as a clone sees the objects: without replace refs.
fn check_commit(git: &Git, store: &str, manifest: &str) -> Result<()> {
    let env = git.env_with(&[
        ("GIT_NO_REPLACE_OBJECTS", "1"),
        // Below a file, so that Git finds none.
        ("GIT_GRAFT_FILE", "/dev/null/grafts"),
    ]);
    let call = Call {
        env: Some(&env),
        ..Call::CHECKED
    };
    let listed = git.run(&["ls-tree", "-r", "-z", "HEAD"], store, call)?;
    let listed = git::decode(&listed.stdout)?;
    // "<mode> <type> <object>\t<path>"
    let entries: HashMap<&str, (&str, &str)> = listed
        .split_terminator('\0')
        .filter_map(|entry| {
            let (head, path) = entry.split_once('\t')?;
            let mut head = head.split(' ');
            let (mode, object) = (head.next()?, head.nth(1)?);
            Some((path, (mode, object)))
        })
        .collect();
    let files = files(manifest);
    let missing: Vec<&str> = files
        .iter()
        .map(|(path, _)| *path)
        .filter(|path| !entries.contains_key(path))
        .collect();
    if !missing.is_empty() {
        let why = format!(
            "the first commit lacks {}; an ignore rule or a Git hook left them out",
            missing.join(", ")
        );
        return Err(why.into());
    }
    for (path, content) in files {
        let (mode, object) = entries[path];
        if !["100644", "100755"].contains(&mode) {
            let why =
                format!("the first commit holds {path} as something other than a regular file");
            return Err(why.into());
        }
        let blob = git.run(&["cat-file", "blob", object], store, call)?;
        if blob.stdout != content.as_bytes() {
            let why = format!(
                "the first commit holds another {path} than the one written; a Git hook or filter \
                 changed it"
            );
            return Err(why.into());
        }
    }
    Ok(())
}

/// Removes the directory at `path` that this run made, with the identity
/// `made`, if the path still names that one.
fn remove_made(made: &Stat, path: &str) -> std::io::Result<()> {
    if fstat(&Dir::open(path)?)?.same_file(made) {
        fs::remove_dir_all(path)?;
    }
    Ok(())
}

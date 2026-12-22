//! `new`: makes a sidecar from a template beside the main checkout, with
//! its first commit, and links it. It checks what would make
//! it or the link refuse before it writes anything. See "new" and "Where
//! `new` puts the sidecar" under CLI in docs/design.md.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, Write};

use rustix::fs::Mode;

use super::publish::{self, Plan};
use super::template::Template;
use super::{Checkout, Reach, connect, replaces};
use crate::base::posix_path::{basename, dirname, join, realpath};
use crate::base::shlex::quote;
use crate::base::text::nfc;
use crate::connection::gemini::CONFIG_MD;
use crate::fsx::{Component, Dir, Found, Stat, fstat, path_kind, read_regular};
use crate::git::{self, Call, Git, IgnoreRule, SSH_TIMEOUT};
use crate::manifest::{self, MANIFEST_PATH};
use crate::modules::translations;
use crate::ownership::Records;
use crate::prelude::STORE_KEY;
use crate::public::{
    PROVISIONAL_KEY, RepoId, Resolved, matching_remote, parse_public, portable_id,
};
use crate::report::Report;
use crate::rt::interrupt;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const COMMIT_MESSAGE: &str = "chore: initialize sidecar";

/// The rules that the sidecar's root `.gitignore` needs: for the
/// directories that hold per-machine files, and for Python's caches.
const RULES: [&str; 3] = ["/.state/", "/translations/", "__pycache__/"];

pub(super) const GITIGNORE: &str = ".gitignore";

/// The files whose content HEAD and the disk have to hold as written: those
/// the tool reads.
const READ: [&str; 3] = [GITIGNORE, MANIFEST_PATH, CONFIG_MD];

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
    check_first(git, &checkout, &real, provisional.then_some(&public))?;
    let template = match wanted.template {
        Some(name) => Template::load(home, name)?,
        None => Template::builtin(),
    };
    let manifest = template.manifest(&public)?;
    let mut files = template.files;
    files.insert(MANIFEST_PATH.to_owned(), manifest.into_bytes());
    let plan = match wanted.remote {
        true => Some(Plan::confirmed(git, store_name)?),
        false => None,
    };

    let parent = Dir::open(&parent)?;
    let making = interrupt::hold();
    let made = parent.make(component, Mode::from(0o777))?;
    let identity = fstat(&made)?;
    if let Err(why) = build(git, &real, &made, files) {
        drop(made);
        return Err(match remove_made(&identity, &real) {
            Ok(()) => why,
            Err(e) => format!("{why}; could not remove {real}: {e}").into(),
        });
    }
    drop(making);
    report.add(
        "created",
        format!(
            "{real}, from the {} template, with its first commit",
            template.name
        ),
    );
    if let Some(plan) = plan {
        plan.publish(git, &real, report);
    }
    link_first(git, home, &real, top, report)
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
    // One `ssh -G` an alias, however many remotes name it.
    let mut resolved = HashMap::new();
    let mut resolve = |host: &str| -> Resolved {
        let found = resolved.entry(host.to_owned());
        found
            .or_insert_with(|| git.ssh_hostname(host, SSH_TIMEOUT))
            .clone()
    };
    if let Some((given, public)) = public {
        if matching_remote(git, &public, top, &names, &mut resolve)?.is_none() {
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
pub(super) fn check_first(
    git: &Git,
    checkout: &Checkout,
    store: &str,
    provisional: Option<&RepoId>,
) -> Result<()> {
    let top = checkout.top;
    let linked = git.config_get(top, STORE_KEY)?;
    let reached = checkout.reach(git)?;
    let git_dirs = reached.iter().filter_map(|(_, reach)| match reach {
        Reach::Here { git_dir, .. } => Some(git_dir.as_str()),
        _ => None,
    });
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

/// Initializes, commits and checks a sidecar in the empty directory `dir`
/// at `store`, with `files` and the rules its `.gitignore` lacks.
fn build(git: &Git, store: &str, dir: &Dir, mut files: Files) -> Result<()> {
    // Without the user's template directory, whose hooks would run.
    git.run(&["init", "--quiet", "--template="], store, Call::CHECKED)?;
    let mut gitignore = files.remove(GITIGNORE).unwrap_or_default();
    for (path, content) in &files {
        create(dir, path)?.write_all(content)?;
    }
    let mut file = create(dir, GITIGNORE)?;
    file.write_all(&gitignore)?;
    let rules = with_rules(&gitignore, &missing_rules(git, store)?);
    file.write_all(&rules)?;
    drop(file);
    gitignore.extend(rules);
    files.insert(GITIGNORE.to_owned(), gitignore);

    git.run(&["add", "--all"], store, Call::CHECKED)?;
    git.run(
        &["commit", "--quiet", "-m", COMMIT_MESSAGE],
        store,
        Call::CHECKED,
    )?;
    check_commit(git, store, &files)?;
    if let Some(why) = translations::unusable(git, store)? {
        return Err(why.into());
    }
    // After the commit's hooks, at the paths that the tool reads them from.
    for path in READ {
        let found = read_regular(store, path)?;
        if !matches!(found, Found::File(found) if found == files[path]) {
            let why =
                format!("{store}/{path} changed after the first commit; a Git hook changed it");
            return Err(why.into());
        }
    }
    Ok(())
}

/// The files `new` writes, by their path with slashes in the sidecar.
type Files = BTreeMap<String, Vec<u8>>;

/// Makes the new file at `path`, with slashes, below `dir`, and the
/// directories it needs there.
fn create(dir: &Dir, path: &str) -> io::Result<File> {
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
        .create_excl(*name, Mode::from(0o666))
}

/// The rules that the sidecar's root `.gitignore` does not already give:
/// another ignore file is not shared with other clones.
pub(super) fn missing_rules(git: &Git, store: &str) -> Result<Vec<&'static str>> {
    // Each rule's directory, as the path it ignores.
    let found = git.ignore_rules(store, &RULES.map(|rule| rule.trim_start_matches('/')))?;
    let given = |rule: &Option<IgnoreRule>| {
        rule.as_ref()
            .is_some_and(|rule| rule.source == GITIGNORE && !rule.is_negative())
    };
    Ok(RULES
        .into_iter()
        .zip(found)
        .filter(|(_, found)| !given(found))
        .map(|(rule, _)| rule)
        .collect())
}

/// What to append to the `.gitignore` that holds `content` so that `rules`
/// come last, in its own line endings.
pub(super) fn with_rules(content: &[u8], rules: &[&str]) -> Vec<u8> {
    if rules.is_empty() {
        return Vec::new();
    }
    let newline: &[u8] = if content.windows(2).any(|pair| pair == b"\r\n") {
        b"\r\n"
    } else {
        b"\n"
    };
    let mut added = Vec::new();
    if !content.is_empty() && !content.ends_with(b"\n") {
        added.extend_from_slice(newline);
    }
    for rule in rules {
        added.extend_from_slice(rule.as_bytes());
        added.extend_from_slice(newline);
    }
    added
}

/// Checks that HEAD holds every file `new` wrote as a regular file, and
/// those the tool reads with what it wrote, as a clone sees the objects:
/// without replace refs.
fn check_commit(git: &Git, store: &str, files: &Files) -> Result<()> {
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
    // "<mode> <type> <object>\t<path>", by the path in NFC: Git on macOS
    // turns names in NFD into NFC (core.precomposeUnicode).
    let entries: HashMap<String, (&str, &str)> = listed
        .split_terminator('\0')
        .filter_map(|entry| {
            let (head, path) = entry.split_once('\t')?;
            let mut head = head.split(' ');
            let (mode, object) = (head.next()?, head.nth(1)?);
            Some((nfc(path), (mode, object)))
        })
        .collect();
    let (mut missing, mut odd) = (Vec::new(), Vec::new());
    for path in files.keys().map(String::as_str) {
        match entries.get(&nfc(path)) {
            None => missing.push(path),
            Some(("100644" | "100755", _)) => {}
            Some(_) => odd.push(path),
        }
    }
    if !missing.is_empty() {
        let why = format!(
            "the first commit lacks {}; an ignore rule or a Git hook left them out",
            missing.join(", ")
        );
        return Err(why.into());
    }
    if !odd.is_empty() {
        let why = format!(
            "the first commit holds {} as something other than a regular file",
            odd.join(", ")
        );
        return Err(why.into());
    }
    for path in READ {
        let blob = git.run(&["cat-file", "blob", entries[path].1], store, call)?;
        if blob.stdout != files[path] {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::fixture::Fixture;

    #[test]
    fn only_the_root_gitignore_gives_a_rule() {
        let fx = Fixture::repo();
        fs::write(fx.dir.at(".gitignore"), ".state\n!translations/\n").unwrap();
        fs::create_dir_all(fx.dir.at(".git/info")).unwrap();
        fs::write(fx.dir.at(".git/info/exclude"), "__pycache__/\n").unwrap();
        let missing = missing_rules(&fx.git(), fx.path()).unwrap();
        assert_eq!(missing, ["/translations/", "__pycache__/"]);
        fs::write(fx.dir.at(".gitignore"), "").unwrap();
        let missing = missing_rules(&fx.git(), fx.path()).unwrap();
        assert_eq!(missing, RULES);
    }

    #[test]
    fn rules_come_last_in_the_files_line_endings() {
        let rules = ["/a/", "b/"];
        assert_eq!(with_rules(b"", &rules), b"/a/\nb/\n");
        assert_eq!(with_rules(b"x\n", &rules), b"/a/\nb/\n");
        assert_eq!(with_rules(b"x\r\ny", &rules), b"\r\n/a/\r\nb/\r\n");
        // Nothing to add changes nothing, a missing line feed included.
        assert_eq!(with_rules(b"x", &[]), b"");
    }
}

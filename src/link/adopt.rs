//! `adopt`: adds a manifest to a sidecar built by hand, and links it. It
//! checks what would make it or the link refuse before it writes anything.
//! See "Adopting a hand-built sidecar" in docs/design.md.

use super::Checkout;
use super::new::{GITIGNORE, add_rules, check_first, find_public, link_first};
use super::template::{Template, bare_manifest};
use crate::base::posix_path::{join, realpath, split};
use crate::connection::gemini::CONFIG_MD;
use crate::connection::standing;
use crate::fsx::{Component, Dir, Edit, FileType, Mode, path_kind, same_path};
use crate::git::Git;
use crate::manifest::MANIFEST_PATH;
use crate::modules::translations;
use crate::report::Report;
use crate::visibility::{self, State};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// What holds a sidecar's per-machine files.
const PRIVATE: [&str; 2] = [standing::STATE.item, standing::TRANSLATIONS.item];

/// Adds a manifest to the sidecar at `store`, and links the clone of the
/// worktree at `top` to it. `public` is the public ID and `template` the
/// personal template whose modules the manifest turns on, when they are
/// given. `home` is the user's home directory. Returns the roots of the
/// worktrees that the link reached.
///
/// What was done goes to `report`, also before an error stops it. The
/// manifest is written last, so that `adopt` can run again until it is
/// there; after that, `link` resumes. It commits nothing.
pub fn adopt(
    git: &Git,
    home: &str,
    store: &str,
    top: &str,
    public: Option<&str>,
    template: Option<&str>,
    report: &mut Report,
) -> Result<Vec<String>> {
    let store = adoptable(git, store)?;
    let checkout = Checkout::find(git, top)?;
    let (public, provisional) = find_public(git, top, public)?;
    checkout.allows(&store, home)?;
    check_first(git, &checkout, &store, provisional.then_some(&public))?;
    let (manifest, modules) = match template {
        Some(name) => (
            Template::load(home, name)?.manifest(&public)?,
            format!(", with the {name} template's modules"),
        ),
        None => (bare_manifest(&public), String::new()),
    };
    check_visibility(git, &store, report)?;

    let dir = Dir::open(&store)?;
    let path = join(&store, GITIGNORE);
    let edited = dir.edit(Component::of(GITIGNORE), |old| {
        let mut content = old.unwrap_or_default().to_vec();
        let rules = add_rules(&mut content);
        let edit = match rules.is_empty() {
            true => Edit::Keep,
            false => Edit::Write(content),
        };
        (edit, rules)
    });
    let rules = edited.map_err(|e| format!("{path}: {e}"))?;
    if !rules.is_empty() {
        report.add("updated", format!("{path}: {}", rules.join(", ")));
    }
    if let Some(why) = translations::unusable(git, &store)? {
        return Err(why.into());
    }
    let path = join(&store, MANIFEST_PATH);
    write_manifest(&dir, manifest.as_bytes()).map_err(|e| format!("{path}: {e}"))?;
    report.add("created", format!("{path}, for {public}{modules}"));
    // The rules may be from before this run.
    let note = format!(
        "adopt commits nothing; commit the changes to {GITIGNORE} and {MANIFEST_PATH} in {store}"
    );
    report.add("note", note);
    link_first(git, home, &store, top, report)
}

/// The real path of the sidecar at `store`, if `adopt` can add what it
/// lacks: a private repository's root with a `config.md`, no manifest, and
/// nothing in the way of what the tool writes there.
fn adoptable(git: &Git, store: &str) -> Result<String> {
    let real = realpath(store)?;
    if path_kind(&real)? != Some(FileType::Directory) {
        return Err(format!("{store} is not a directory").into());
    }
    let top = git.toplevel(&real)?;
    // As Git spells it, where the file system ignores case: the guard looks
    // for the path that the link names.
    let Some(real) = top.filter(|top| same_path(top, &real).unwrap_or(false)) else {
        return Err(format!("{store} is not the root of a Git working tree").into());
    };
    let (sidecar_dir, _) = manifest_parts();
    for name in [sidecar_dir.as_str()].into_iter().chain(PRIVATE) {
        let path = join(&real, name.trim_end_matches('/'));
        if !matches!(path_kind(&path)?, None | Some(FileType::Directory)) {
            return Err(format!("{path}: not a directory").into());
        }
    }
    // Whatever it is: a symlink that leads nowhere is in the way too.
    if path_kind(&join(&real, MANIFEST_PATH))?.is_some() {
        let name = crate::NAME;
        let why = format!("{real} already has a {MANIFEST_PATH}; run {name} link there");
        return Err(why.into());
    }
    let config = join(&real, CONFIG_MD);
    if path_kind(&config)? != Some(FileType::RegularFile) {
        let why = format!("{config}: adopt needs the sidecar's own {CONFIG_MD}, as a regular file");
        return Err(why.into());
    }
    let gitignore = join(&real, GITIGNORE);
    if !matches!(path_kind(&gitignore)?, None | Some(FileType::RegularFile)) {
        return Err(format!("{gitignore}: not a regular file").into());
    }
    let tracked = git.tracked_among(&real, &PRIVATE)?;
    if !tracked.is_empty() {
        let why = format!(
            "{} tracked in {real}; untrack it first, since it holds per-machine files",
            tracked.join(", ")
        );
        return Err(why.into());
    }
    Ok(real)
}

/// Refuses a sidecar that pushes to a repository known not to be private,
/// and reports what is known of the others.
fn check_visibility(git: &Git, store: &str, report: &mut Report) -> Result<()> {
    let findings = visibility::check(git, store);
    let open: Vec<&str> = findings
        .iter()
        .filter(|finding| finding.state == State::NotPrivate)
        .map(|finding| finding.message.as_str())
        .collect();
    if !open.is_empty() {
        let why = format!("{}; adopt links only a private sidecar", open.join("; "));
        return Err(why.into());
    }
    for finding in findings {
        let state = match finding.state {
            State::Private => "ok",
            _ => "note",
        };
        report.add(state, finding.message);
    }
    Ok(())
}

/// Writes the manifest below the sidecar's root `dir`, complete or not at
/// all, where nothing may be.
fn write_manifest(dir: &Dir, content: &[u8]) -> std::io::Result<()> {
    let (parent, name) = manifest_parts();
    let parent = dir.child(parent, Some(Mode::from(0o777)))?;
    parent.prepare(content, None)?.link_to(name)
}

/// The directory of the manifest in a sidecar, and its name there.
fn manifest_parts() -> (Component<'static>, Component<'static>) {
    let (parent, name) = split(MANIFEST_PATH);
    (Component::of(parent), Component::of(name))
}

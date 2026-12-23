//! Translations of the public Markdown documents, one set per branch, and
//! what `tr status` says of them. From Python's `modules/translations`; see
//! "translations" under Modules in docs/design.md.
//!
//! A set is `translations/<name>/` in the sidecar, with `<name>` derived
//! from the branch's full ref as for handoff notes. Its `.record.json` holds
//! the ref and, for each translation, the SHA-256 of the source it was made
//! for, that of the translation itself, and the `lang` and `suffix` it was
//! made with. Files in the sets and in the worktree are reached through no
//! symlink.
//!
//! What writes the sets is in [`write`], `promote` and `prune`; what the hooks say
//! of them is in `hook::translations`.
//!
//! Unlike Python, an own set that is no directory is reported rather than
//! passed over, and so is an `.untranslated` that is not UTF-8.

mod catalog;
mod promote;
mod prune;
mod record;
pub mod write;

pub use catalog::{
    Catalog, Doc, Error, State, Status, as_listed, catalog, digest, listed, name_key,
    placement_problems,
};
pub use promote::promote;
pub use prune::prune;
pub use record::{is_source, set_dir, set_path};
pub use write::record;

use std::collections::{BTreeMap, HashSet};

use crate::base::posix_path::{below, join};
use crate::base::shlex::quote;
use crate::connection::standing::{STATE, Standing, TRANSLATIONS, each};
use crate::git::{self, Git};
use crate::manifest::Translations;
use crate::modules::handoff;
use crate::report::Report;

/// The sidecar's list of the documents that get no translation.
const UNTRANSLATED: &str = ".untranslated";
const DETACHED: &str = "HEAD is detached, so no set takes a translation here";

/// The translation's path in a set: the source's, with the suffix before
/// `.md`.
pub fn translation_name(source: &str, suffix: &str) -> String {
    let stem = source.strip_suffix(".md").unwrap_or(source);
    format!("{stem}{suffix}.md")
}

/// Why the sidecar `store` takes no translation: its `translations/` or
/// `.state/` is not an ignored, untracked directory there.
pub fn unusable(git: &Git, store: &str) -> Result<Option<String>, git::Error> {
    let dirs = [TRANSLATIONS, STATE];
    let standings = each(git, store, dirs)?;
    let why = "is not an ignored, untracked directory in the sidecar";
    let mut found = dirs.iter().zip(standings);
    let unusable = found.find(|(_, standing)| *standing != Standing::Ignored);
    Ok(unusable.map(|(dir, _)| format!("{store}/{} {why}", dir[0])))
}

/// Why `tr record` would refuse a translation of `source` in the
/// worktree's own set, whatever the translation says: no set takes it, the
/// sidecar takes none (`unusable`), the set's record cannot be used, or
/// something is in the way of its path.
pub fn record_problem(
    catalog: &Catalog,
    store: &str,
    suffix: &str,
    source: &str,
    unusable: Option<&str>,
) -> Option<String> {
    // In this order: no set, the sidecar, the record.
    let own = match (catalog.own_record(), unusable) {
        (Err(None), _) => return Some(DETACHED.to_owned()),
        (_, Some(why)) | (Err(Some(why)), None) => return Some(why.to_owned()),
        (Ok((own, _)), None) => own,
    };
    record::in_the_way(store, own, &translation_name(source, suffix))
}

/// The command that records a translation of `path` made for the version
/// with the SHA-256 `digest`.
pub fn record_command(digest: &str, path: &str) -> String {
    format!(
        "{} tr record --source-sha {digest} -- {}",
        crate::NAME,
        quote(path)
    )
}

/// `tr status` for the worktree at `top`, run in `cwd`: a line for each
/// document, or for each of `wanted`, paths from `top`, when there are any.
pub fn status(
    git: &Git,
    top: &str,
    cwd: &str,
    store: &str,
    settings: &Translations,
    wanted: &[String],
    report: &mut Report,
) -> Result<(), git::Error> {
    let named = (!wanted.is_empty()).then_some(wanted);
    let catalog = match listed(git, top)
        .and_then(|listed| catalog::catalog(git, top, store, settings, &listed, named))
    {
        Ok(catalog) => catalog,
        Err(Error::Git(e)) => return Err(e),
        Err(Error::Unreadable(why)) => {
            report.unchecked("unreadable", why);
            return Ok(());
        }
    };
    report_unknown(&catalog, wanted, report);
    if catalog.own.is_none() {
        let why = "translations are recorded per branch, so none is written here";
        report.add("detached", format!("{top}: HEAD is detached; {why}"));
    }
    report_unread(&catalog, report);
    let shown = Shown {
        catalog: &catalog,
        top,
        cwd,
        store,
        suffix: &settings.suffix,
        named: !wanted.is_empty(),
    };
    for doc in &catalog.docs {
        shown.add(doc, report);
    }
    // Else `tr promote` copies nothing.
    if catalog.sets_read() {
        for doc in &catalog.docs {
            match promote::promotion(&catalog, store, &settings.suffix, doc) {
                Ok(promote::Promotion::Copy { from, own, .. }) => {
                    let source = &doc.source;
                    let command = format!(
                        "{} tr promote -- {}",
                        crate::NAME,
                        quote(&shown.argument(source))
                    );
                    let why = format!(
                        "the translation in {from} matches; {command} copies it into {own}"
                    );
                    report.add("promotable", format!("{source}: {why}"));
                }
                Ok(_) => {}
                Err(why) => report.unchecked("unreadable", why),
            }
        }
    }
    Ok(())
}

/// Reports the sets and the translations that could not be read.
fn report_unread(catalog: &Catalog, report: &mut Report) {
    for (_, record) in &catalog.sets {
        if let Err(why) = record {
            let why = format!("{why}; its translations were not checked");
            report.unchecked("unreadable", why);
        }
    }
    for why in &catalog.unreadable {
        report.unchecked("unreadable", why);
    }
}

/// What `doctor` says of the translations: how many documents of the worktree
/// at `top` need one, and the sets with no name in `live`, those that the
/// clone's branches derive, unless these are not known.
pub fn check(
    git: &Git,
    top: &str,
    store: &str,
    settings: &Translations,
    live: Option<&HashSet<String>>,
    report: &mut Report,
) {
    let catalog = match listed(git, top)
        .and_then(|listed| catalog::catalog(git, top, store, settings, &listed, None))
    {
        Ok(catalog) => catalog,
        Err(Error::Git(e)) => return report.unchecked("unchecked", format!("translations: {e}")),
        Err(Error::Unreadable(why)) => return report.unchecked("unreadable", why),
    };
    report_unread(&catalog, report);
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut read = catalog.sets_read();
    for doc in &catalog.docs {
        match &doc.state {
            State::Unreadable(why) => {
                read = false;
                report.unchecked("unreadable", format!("{}: {why}", doc.source));
            }
            State::Read { status, edited, .. } => {
                if !matches!(status, Status::Matching { .. } | Status::Excluded) {
                    *counts.entry(status.name()).or_default() += 1;
                }
                // Each document once, though `tr status` lists both sets.
                if edited.is_some() && !matches!(status, Status::Modified { .. }) {
                    *counts.entry("modified").or_default() += 1;
                }
            }
        }
    }
    if !counts.is_empty() {
        let counts: Vec<_> = counts
            .iter()
            .map(|(state, n)| format!("{n} {state}"))
            .collect();
        let why = format!(
            "{top}: {}; {} tr status lists them",
            counts.join(", "),
            crate::NAME
        );
        report.problem("translations", why);
    } else if read {
        let why = "every public document has a matching translation or is excluded";
        report.add("ok", format!("{top}: {why}"));
    }
    let Some(live) = live else { return };
    let names: Vec<String> = catalog.sets.iter().map(|(name, _)| name.clone()).collect();
    for name in handoff::unmatched(&names, live, |name| set_dir(store, name)) {
        let why = "no branch of this clone has this set, as after one was renamed or deleted";
        let then = "tr prune removes what other sets keep, and lists the rest";
        let why = format!("{}/: {why}; {} {then}", set_dir(store, name), crate::NAME);
        report.problem("unmatched", why);
    }
}

/// What the lines of `tr status` need besides the document.
struct Shown<'a> {
    catalog: &'a Catalog,
    top: &'a str,
    cwd: &'a str,
    store: &'a str,
    suffix: &'a str,
    /// The command named its documents, whose digests are then shown.
    named: bool,
}

impl Shown<'_> {
    /// Reports the document, and the own set's translation where the state
    /// does not say that it changed.
    fn add(&self, doc: &Doc, report: &mut Report) {
        let source = &doc.source;
        let (digest, status, edited) = match &doc.state {
            State::Unreadable(why) => {
                report.unchecked("unreadable", format!("{source}: {why}"));
                return;
            }
            State::Read {
                digest,
                status,
                edited,
            } => (digest, status, edited),
        };
        // The set that takes a translation, which is none when its record
        // cannot be used: what is written there could not be recorded.
        let own = self.catalog.own_record().ok().map(|(own, _)| own);
        let path = |set: &str| set_path(self.store, set, &translation_name(source, self.suffix));
        let record = || record_command(digest, &self.argument(source));
        let place = |verb: &str| match (own, &self.catalog.own) {
            (Some(own), _) => format!("{verb} {} and run {}", path(own), record()),
            (None, Some(own)) => {
                format!("the set {own} takes no translation until its record can be used")
            }
            (None, None) => DETACHED.to_owned(),
        };
        let mut line = match status {
            Status::Matching { set, .. } => path(set),
            Status::Excluded => format!("listed in {UNTRANSLATED}"),
            Status::Unplaceable(why) => why.clone(),
            Status::Modified { set } => {
                let mut line = format!("{} changed after its record", path(set));
                if own == Some(set) {
                    line += &format!("; once it is right, run {}", record());
                }
                line
            }
            Status::Stale { other } => {
                let why = "translations exist only for another version, language or suffix";
                // The own set's comes first, and is there to be updated.
                let verb = match own {
                    Some(own) if path(own) == *other => "update",
                    _ => "write",
                };
                format!("{why}, such as {other}; {}", place(verb))
            }
            Status::Missing => format!("no translation of source {digest}; {}", place("write")),
        };
        let state = status.name();
        if self.named && !line.contains(digest.as_str()) {
            line += &format!(" (source {digest})");
        }
        let line = format!("{source}: {line}");
        match status {
            Status::Matching { .. } | Status::Excluded => report.add(state, line),
            _ => report.problem(state, line),
        }
        let applies = match status {
            Status::Matching { set, .. } => format!("so the translation in {set} applies"),
            _ => "and no recorded translation applies; keep its changes when you update it"
                .to_owned(),
        };
        if let Some(edited) = edited {
            let line = format!("{source}: {edited} changed after its record, {applies}");
            report.problem("modified", line);
        }
    }

    /// The source as a command run in the working directory takes it,
    /// before it is quoted.
    fn argument(&self, source: &str) -> String {
        let path = join(self.top, source);
        below(&path, self.cwd).unwrap_or(&path).to_owned()
    }
}

/// Reports each of `wanted`, paths from the worktree's root, that is no
/// document of the catalog.
fn report_unknown(catalog: &Catalog, wanted: &[String], report: &mut Report) {
    for source in wanted {
        if !catalog.docs.iter().any(|doc| doc.source == *source) {
            let why = "not a public Markdown document of this worktree";
            report.problem("unknown", format!("{source}: {why}"));
        }
    }
}

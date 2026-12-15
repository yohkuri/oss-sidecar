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
//! What writes the sets comes with the other `tr` commands, and what the
//! hooks say of them with the hooks.
//!
//! Unlike Python, an own set that is no directory is reported rather than
//! passed over, and so is an `.untranslated` that is not UTF-8.

mod catalog;
mod record;

pub use catalog::placement_problems;
use catalog::{Catalog, Doc, Error, State, Status};
use record::set_path;

use crate::base::posix_path::join;
use crate::base::shlex::quote;
use crate::git::{self, Git};
use crate::manifest::Translations;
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
    let catalog = match catalog::catalog(git, top, store, settings, wanted) {
        Ok(catalog) => catalog,
        Err(Error::Git(e)) => return Err(e),
        Err(Error::Unreadable(why)) => {
            report.unchecked("unreadable", why);
            return Ok(());
        }
    };
    for source in wanted {
        if !catalog.docs.iter().any(|doc| doc.source == *source) {
            let why = "not a public Markdown document of this worktree";
            report.problem("unknown", format!("{source}: {why}"));
        }
    }
    if catalog.own.is_none() {
        let why = "translations are recorded per branch, so none is written here";
        report.add("detached", format!("{top}: HEAD is detached; {why}"));
    }
    for (_, record) in &catalog.sets {
        if let Err(why) = record {
            let why = format!("{why}; its translations were not checked");
            report.unchecked("unreadable", why);
        }
    }
    for why in &catalog.unreadable {
        report.unchecked("unreadable", why);
    }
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
    if catalog.complete() {
        for doc in &catalog.docs {
            match promotable(&catalog, store, doc) {
                Ok(Some((from, own))) => {
                    let source = &doc.source;
                    let command =
                        format!("{} tr promote -- {}", crate::NAME, shown.argument(source));
                    let why = format!(
                        "the translation in {from} matches; {command} copies it into {own}"
                    );
                    report.add("promotable", format!("{source}: {why}"));
                }
                Ok(None) => {}
                Err(why) => report.unchecked("unreadable", why),
            }
        }
    }
    Ok(())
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
        let (digest, status) = match &doc.state {
            State::Unreadable(why) => {
                report.unchecked("unreadable", format!("{source}: {why}"));
                return;
            }
            State::Read { digest, status } => (digest, status),
        };
        // The set that takes a translation, which is none when its record
        // cannot be used: what is written there could not be recorded.
        let own = self.catalog.own_record().map(|(own, _)| own);
        let path = |set: &str| set_path(self.store, set, &translation_name(source, self.suffix));
        let record = || {
            format!(
                "{} tr record --source-sha {digest} -- {}",
                crate::NAME,
                self.argument(source)
            )
        };
        let write = || match (own, &self.catalog.own) {
            (Some(own), _) => format!("write {} and run {}", path(own), record()),
            (None, Some(own)) => {
                format!("the set {own} takes no translation until its record can be used")
            }
            (None, None) => DETACHED.to_owned(),
        };
        let (state, mut line) = match status {
            Status::Matching { set, .. } => ("matching", path(set)),
            Status::Excluded => ("excluded", format!("listed in {UNTRANSLATED}")),
            Status::Unplaceable(why) => ("unplaceable", why.clone()),
            Status::Modified { set } => {
                let mut line = format!("{} changed after its record", path(set));
                if own == Some(set) {
                    line += &format!("; once it is right, run {}", record());
                }
                ("modified", line)
            }
            Status::Stale { other } => {
                let why = "translations exist only for another version, language or suffix";
                ("stale", format!("{why}, such as {other}; {}", write()))
            }
            Status::Missing => {
                let line = format!("no translation of source {digest}; {}", write());
                ("missing", line)
            }
        };
        let holds_digest = match status {
            Status::Missing => true,
            Status::Stale { .. } => own.is_some(),
            Status::Modified { set } => own == Some(set),
            _ => false,
        };
        if self.named && !holds_digest {
            line += &format!(" (source {digest})");
        }
        let line = format!("{source}: {line}");
        match status {
            Status::Matching { .. } | Status::Excluded => report.add(state, line),
            _ => report.problem(state, line),
        }
        let applies = match status {
            Status::Modified { set } if own == Some(set) => return,
            Status::Matching { set, .. } => format!("so the translation in {set} applies"),
            _ => "and no recorded translation applies".to_owned(),
        };
        if let Some(edited) = &doc.edited {
            let line = format!("{source}: {edited} changed after its record, {applies}");
            report.problem("modified", line);
        }
    }

    /// The source as a shell command run in the working directory takes it.
    fn argument(&self, source: &str) -> String {
        let path = join(self.top, source);
        let below = path
            .strip_prefix(self.cwd)
            .and_then(|p| p.strip_prefix('/'));
        quote(below.unwrap_or(&path)).into_owned()
    }
}

/// The set whose translation of the document `tr promote` would copy, and
/// the own one it would go into. None when no other set's applies or the own
/// set's would be lost: one that differs and matches no record of it. An
/// error says why the own set's cannot be read.
fn promotable<'c>(
    catalog: &'c Catalog,
    store: &str,
    doc: &'c Doc,
) -> Result<Option<(&'c str, &'c str)>, String> {
    let State::Read { status, .. } = &doc.state else {
        return Ok(None);
    };
    let Status::Matching {
        set,
        unplaceable: None,
    } = status
    else {
        return Ok(None);
    };
    let Some((own, record)) = catalog.own_record().filter(|(own, _)| own != set) else {
        return Ok(None);
    };
    let Some(entry) = catalog.record(set).and_then(|r| r.entries.get(&doc.source)) else {
        return Ok(None);
    };
    let target = translation_name(&doc.source, &entry.suffix);
    let lost = record::digest(store, own, &target)?
        .is_some_and(|there| there != entry.translation_sha256 && !record.holds(&target, &there));
    Ok((!lost).then_some((set, own)))
}

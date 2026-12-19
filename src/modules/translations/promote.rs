//! `tr promote`: copies the translations that match in other sets into the
//! worktree's own one, as a branch that was merged leaves them in its set.
//!
//! A file the own set has at that place is replaced only when it matches
//! an entry of the own record. It is moved aside into the sidecar's
//! `.state/` first, put back when it changed meanwhile, and deleted once
//! the record no longer names it: an editor that still writes to it loses
//! nothing.

use std::io;

use super::catalog::{self, Catalog, Doc, State, Status};
use super::record::{self, DIR, Entry, set_path};
use super::write::{Error, enter, refuse_another_branch, refuse_unusable, writing};
use super::{report_unknown, translation_name};
use crate::base::digest::sha256;
use crate::base::posix_path::below;
use crate::connection::aside::{Aside, Held};
use crate::fsx::{self, Component, Dir, Mode};
use crate::git::Git;
use crate::manifest::Translations;
use crate::report::{Action, Report};

/// The directories a translation needs, before the umask.
const MAKE: Mode = Mode::from_raw_mode(0o777);

/// What `tr promote` does with a document's translation.
pub enum Promotion<'c> {
    /// Nothing: no other set's translation applies, or the own set takes
    /// none.
    None,
    /// The own set's stays, for this reason.
    Kept(String),
    /// The translation in the set `from`, recorded as `entry`, goes to
    /// `target` in the own set `own`, in place of the one there with the
    /// SHA-256 `there`, if any.
    Copy {
        from: &'c str,
        own: &'c str,
        entry: &'c Entry,
        target: String,
        there: Option<String>,
    },
}

/// What `tr promote` would do with the translation of `doc`, as the own
/// set's translation of it is now. An error says why that cannot be read.
pub fn promotion<'c>(
    catalog: &'c Catalog,
    store: &str,
    suffix: &str,
    doc: &'c Doc,
) -> Result<Promotion<'c>, String> {
    let State::Read {
        status: Status::Matching {
            set, unplaceable, ..
        },
        ..
    } = &doc.state
    else {
        return Ok(Promotion::None);
    };
    let Some((own, record)) = catalog.own_record().ok().filter(|(own, _)| own != set) else {
        return Ok(Promotion::None);
    };
    let source = &doc.source;
    if let Some(why) = unplaceable {
        return Ok(Promotion::Kept(format!("{source}: {why}")));
    }
    let entry = catalog
        .sets
        .iter()
        .find(|(name, _)| name == set)
        .and_then(|(_, record)| record.as_ref().ok()?.entries.get(source));
    let Some(entry) = entry else {
        return Ok(Promotion::None);
    };
    let target = translation_name(source, suffix);
    let there = record::digest(store, own, &target)?;
    // Only what a record vouches for may go.
    if let Some(there) = &there
        && *there != entry.translation_sha256
        && !record.holds(&target, there)
    {
        let shown = set_path(store, own, &target);
        let why = "differs from its record or has none; move it aside to promote";
        return Ok(Promotion::Kept(format!("{shown} {why}")));
    }
    Ok(Promotion::Copy {
        from: set,
        own,
        entry,
        target,
        there,
    })
}

/// `tr promote` in the worktree at `top`: copies the translations of the
/// documents `wanted` names, or of all, from the sets where they match
/// into the own one, and records them there. A dry run takes no lock and
/// changes nothing.
///
/// When it stops after it moved former translations aside, the report says
/// where they are kept.
pub fn promote(
    git: &Git,
    top: &str,
    store: &str,
    settings: &Translations,
    wanted: &[String],
    report: &mut Report,
) -> Result<(), Error> {
    let _lock = if report.dry_run {
        refuse_unusable(git, store)?;
        None
    } else {
        Some(writing(git, store)?)
    };
    let listed = super::listed(git, top)?;
    let named = (!wanted.is_empty()).then_some(wanted);
    let catalog = catalog::catalog(git, top, store, settings, &listed, named)?;
    let (own, record) = catalog.own_record().map_err(|why| {
        let detached =
            "HEAD is detached; translations are recorded per branch, so nothing is promoted here";
        Error::Refused(why.unwrap_or(detached).to_owned())
    })?;
    report_unknown(&catalog, wanted, report);
    if let Some(why) = catalog.unread() {
        // Which translation applies is not known.
        let why = format!("{why}; nothing is promoted until it can be read");
        return Err(Error::Refused(why));
    }
    let mut promoting = Promoting {
        store,
        own,
        named: named.is_some(),
        aside: None,
        moved: Vec::new(),
    };
    let done = (|| {
        let ignore_case = git.ignore_case(store)?;
        // The own record with what was copied, once anything was.
        let mut saved = None;
        for doc in &catalog.docs {
            let Some(entry) = promoting.copy(&catalog, top, &settings.suffix, doc, report)? else {
                continue;
            };
            if !report.dry_run {
                let saved = saved.get_or_insert_with(|| record.clone());
                enter(saved, &doc.source, entry.clone(), ignore_case);
            }
        }
        let Some(mut saved) = saved else {
            return Ok(());
        };
        // The record names the branch the catalog was made for.
        saved.full_ref.clone_from(&catalog.full_ref);
        refuse_another_branch(git, top, catalog.full_ref.as_deref())?;
        Ok(record::save(store, own, &saved)?)
    })();
    if let Err(e) = done {
        for moved in &promoting.moved {
            let why = format!(
                "the former {} is kept at {}, since the record was not saved",
                moved.shown, moved.held.path
            );
            report.problem("kept", why);
        }
        return Err(e);
    }
    // The former translations go only once the record no longer names them.
    promoting.delete_moved(report);
    Ok(())
}

/// What `tr promote` does in the own set `own`.
struct Promoting<'s> {
    store: &'s str,
    own: &'s str,
    /// The command named its documents, each of which the report then
    /// tells of.
    named: bool,
    aside: Option<Aside>,
    /// The former translations moved aside so far.
    moved: Vec<Moved>,
}

/// A former translation that another took the place of.
struct Moved {
    held: Held,
    /// Where it was.
    shown: String,
    sha256: String,
}

/// What took the place of a former translation, or why nothing did.
enum Placed {
    Made,
    /// The former one, with its SHA-256, is held aside.
    Replaced {
        held: Held,
        sha256: String,
    },
    Kept(String),
}

impl Promoting<'_> {
    /// Copies the translation of `doc` from the set where it matches, unless
    /// that or the source changed meanwhile, or the own set's must stay;
    /// then the report says why. Returns the entry the own record takes.
    fn copy<'c>(
        &mut self,
        catalog: &'c Catalog,
        top: &str,
        suffix: &str,
        doc: &'c Doc,
        report: &mut Report,
    ) -> Result<Option<&'c Entry>, Error> {
        let source = &doc.source;
        let (from, entry, target, there) = match promotion(catalog, self.store, suffix, doc) {
            Ok(Promotion::Copy {
                from,
                entry,
                target,
                there,
                ..
            }) => (from, entry, target, there),
            Ok(Promotion::None) => {
                if self.named {
                    let state = match &doc.state {
                        State::Unreadable(_) => "unreadable",
                        State::Read { status, .. } => status.name(),
                    };
                    let why = "with no translation in another set to promote";
                    report.add("skipped", format!("{source}: {state}, {why}"));
                }
                return Ok(None);
            }
            Ok(Promotion::Kept(why)) | Err(why) => {
                report.problem("kept", why);
                return Ok(None);
            }
        };
        let copied = set_path(self.store, from, &target);
        let data = match record::read(self.store, from, &target) {
            Ok(data) => data.filter(|data| sha256(data) == entry.translation_sha256),
            Err(why) => {
                report.problem("kept", why);
                return Ok(None);
            }
        };
        let Some(data) = data else {
            report.problem(
                "changed",
                format!("{copied} changed meanwhile; not promoted"),
            );
            return Ok(None);
        };
        // The version the entry was made for, which the catalog read.
        let now = catalog::digest(top, source).and_then(Result::ok);
        if now.as_ref() != Some(&entry.source_sha256) {
            report.problem(
                "changed",
                format!("{source} changed meanwhile; not promoted"),
            );
            return Ok(None);
        }
        let shown = set_path(self.store, self.own, &target);
        if !report.dry_run && there.as_ref() != Some(&entry.translation_sha256) {
            match self.place(&target, &shown, &data, there)? {
                Placed::Made => {}
                Placed::Replaced { held, sha256 } => self.moved.push(Moved {
                    held,
                    shown: shown.clone(),
                    sha256,
                }),
                Placed::Kept(why) => {
                    report.problem("kept", why);
                    return Ok(None);
                }
            }
        }
        report.did(Action::Copied, format!("{copied} to {shown}"));
        Ok(Some(entry))
    }

    /// Puts `data` at `target` in the own set, shown as `shown`: as a new
    /// file when nothing was there, or else in place of the file with the
    /// SHA-256 `there`, which is moved aside first and put back when it
    /// changed meanwhile. Nothing is ever overwritten.
    fn place(
        &mut self,
        target: &str,
        shown: &str,
        data: &[u8],
        there: Option<String>,
    ) -> Result<Placed, Error> {
        let failed = |e: io::Error| Error::Refused(format!("{shown}: {e}"));
        let (dir, name) =
            record::parent(self.store, self.own, target, Some(MAKE)).map_err(failed)?;
        let Some(there) = there else {
            return match dir.prepare(data, None).and_then(|new| new.link_to(name)) {
                Ok(()) => Ok(Placed::Made),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(Placed::Kept(format!(
                    "{shown} appeared meanwhile; not replaced"
                ))),
                Err(e) => Err(failed(e)),
            };
        };
        let mode = dir.stat_nofollow(name).ok().map(|found| found.mode());
        let held = match self.hold(&dir, name) {
            Ok(held) => held,
            Err(e) => {
                let why = format!("{shown}: it could not be moved aside to be replaced: {e}");
                return Ok(Placed::Kept(why));
            }
        };
        if self.digest(&held).as_ref() != Some(&there) {
            let kept = match self.restore(held, &dir) {
                Ok(()) => String::new(),
                Err(path) => format!("; it is kept at {path}"),
            };
            return Ok(Placed::Kept(format!(
                "{shown} changed meanwhile; not replaced{kept}"
            )));
        }
        match dir.prepare(data, mode).and_then(|new| new.link_to(name)) {
            Ok(()) => Ok(Placed::Replaced {
                held,
                sha256: there,
            }),
            Err(e) => Err(match self.restore(held, &dir) {
                Ok(()) => failed(e),
                Err(path) => Error::Refused(format!(
                    "{shown} could not be replaced, and the former translation is kept at {path}: {e}"
                )),
            }),
        }
    }

    /// Moves the file `name` of `dir` into `.state/moved/translations/<own>/`.
    fn hold(&mut self, dir: &Dir, name: Component) -> io::Result<Held> {
        let aside = match &mut self.aside {
            Some(aside) => aside,
            none => none.insert(Aside::under(self.store, &[DIR, self.own])?),
        };
        aside.hold(dir, name)
    }

    /// Puts what was held back into `dir`, unless something is there now;
    /// else returns where it is kept.
    fn restore(&self, held: Held, dir: &Dir) -> Result<(), String> {
        let name = held.name();
        if held.dir.link(name, dir, name).is_err() {
            return Err(held.path);
        }
        let _ = held.dir.unlink(name);
        self.clear(held);
        Ok(())
    }

    /// Deletes the former translations moved aside, unless they changed
    /// since, which the report then says.
    fn delete_moved(&mut self, report: &mut Report) {
        for moved in std::mem::take(&mut self.moved) {
            let shown = &moved.shown;
            let path = &moved.held.path;
            if self.digest(&moved.held).as_ref() != Some(&moved.sha256) {
                let why = format!(
                    "{shown}: the former translation changed after it was moved aside, and is kept at {path}"
                );
                report.problem("kept", why);
            } else if let Err(e) = moved.held.dir.unlink(moved.held.name()) {
                let why = format!("{shown}: the former translation is kept at {path}: {e}");
                report.problem("kept", why);
            } else {
                self.clear(moved.held);
            }
        }
    }

    /// The SHA-256 of what was held, None when it is no longer a file there
    /// or changed while it was read: an editor may still write to it.
    fn digest(&self, held: &Held) -> Option<String> {
        let path = below(&held.path, self.store)?;
        fsx::read_settled(self.store, path).map(|data| sha256(&data))
    }

    /// Removes the directory of what was held, which is empty now.
    fn clear(&self, held: Held) {
        if let Some(aside) = &self.aside {
            let _ = aside.clear(held);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::base::testdir::{TestDir, names};

    const TARGET: &str = "docs/guide-ja.md";

    /// A sidecar whose set `main` holds `former` as the guide's translation.
    fn sidecar(former: &str) -> TestDir {
        let dir = TestDir::new();
        fs::create_dir_all(dir.at("translations/main/docs")).unwrap();
        fs::write(target(&dir), former).unwrap();
        dir
    }

    /// Where the guide's translation is in the set `main`.
    fn target(dir: &TestDir) -> String {
        set_path(dir.path(), "main", TARGET)
    }

    fn promoting(store: &str) -> Promoting<'_> {
        Promoting {
            store,
            own: "main",
            named: false,
            aside: None,
            moved: Vec::new(),
        }
    }

    #[test]
    fn a_translation_that_changed_before_its_move_is_put_back() {
        let dir = sidecar("edited");
        let mut promoting = promoting(dir.path());
        let recorded = sha256(b"recorded");
        let shown = target(&dir);
        let placed = promoting
            .place(TARGET, &shown, b"new", Some(recorded))
            .unwrap();
        let Placed::Kept(why) = placed else {
            panic!("replaced");
        };
        assert!(why.ends_with("changed meanwhile; not replaced"), "{why}");
        assert_eq!(fs::read_to_string(&shown).unwrap(), "edited");
        assert!(names(&dir.at(".state/moved/translations/main")).is_empty());
    }

    #[test]
    fn a_translation_that_cannot_be_put_back_stays_where_it_was_moved() {
        let dir = sidecar("former");
        let mut promoting = promoting(dir.path());
        let (from, name) = record::parent(dir.path(), "main", TARGET, None).unwrap();
        let held = promoting.hold(&from, name).unwrap();
        let target = target(&dir);
        fs::write(&target, "another").unwrap();
        let kept = promoting.restore(held, &from).unwrap_err();
        assert_eq!(kept, dir.at(".state/moved/translations/main/1/guide-ja.md"));
        assert_eq!(fs::read_to_string(&kept).unwrap(), "former");
        assert_eq!(fs::read_to_string(&target).unwrap(), "another");
    }
}

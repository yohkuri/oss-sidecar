//! The `tr` commands that write the sets, run in a linked checkout whose
//! sidecar keeps translations into Japanese.

mod support;

use std::fs;
use std::process::Command;

use oss_sidecar::base::digest::sha256;
use serde_json::Value;
use support::linked::{put, told};
use support::translated::{GUIDE, TRANSLATIONS, Translated, entry, lines, to_record};

const DOC: &str = "# Title\n\nText.\n\n```sh\necho hi\n```\n\n## Part\n";
const DOC_JA: &str = "# タイトル\n\n本文。\n\n```sh\necho hi\n```\n\n## 部\n";

impl Translated {
    /// The command `tr record` of the document at `path`, run in `cwd`, as
    /// made for the source `text`.
    fn record_command(&self, cwd: &str, path: &str, text: &str) -> Command {
        let digest = sha256(text.as_bytes());
        self.0
            .command(cwd, &["tr", "record", "--source-sha", &digest, "--", path])
    }

    /// `tr record` of the document at `path`, run in `cwd`, as made for the
    /// source `text`.
    fn record_in(&self, cwd: &str, path: &str, text: &str) -> (Option<i32>, String, String) {
        told(&mut self.record_command(cwd, path, text))
    }

    /// `tr record` of the document at `path` in the checkout, as it is now.
    fn record_now(&self, path: &str) -> (Option<i32>, String, String) {
        let text = fs::read_to_string(self.0.at(&format!("foo/{path}"))).unwrap();
        self.record_in("foo", path, &text)
    }

    /// Asserts that `tr record` of the document at `path` as it is now
    /// refuses, as `why` says among other things.
    fn refused(&self, path: &str, why: &str) {
        let (code, out, err) = self.record_now(path);
        assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
        assert!(err.starts_with("oss-sidecar tr: "), "{err}");
        assert!(err.contains(why), "{err}");
    }

    /// Asserts that `tr status` lists no document as promotable.
    fn not_promotable(&self) {
        let (_, lines) = self.status(&[]);
        let promotable = |line: &String| line.starts_with("promotable");
        assert!(!lines.iter().any(promotable), "{lines:?}");
    }

    fn saved(&self, set: &str) -> Value {
        let data = fs::read(self.set(set, ".record.json")).unwrap();
        serde_json::from_slice(&data).unwrap()
    }

    /// Asserts that the set's record has entries for `sources`, in order.
    fn holds(&self, set: &str, sources: &[&str]) {
        let saved = self.saved(set);
        let found: Vec<_> = saved["translations"].as_object().unwrap().keys().collect();
        assert_eq!(found, sources);
    }
}

/// The fixture with `docs/guide.md` holding [`DOC`], committed.
fn with_doc() -> Translated {
    let fx = Translated::new();
    fx.write("docs/guide.md", DOC);
    fx.commit();
    fx
}

#[test]
fn tr_record_records_the_translation_for_the_source_it_was_made_for() {
    let fx = with_doc();
    let target = fx.set("main", "docs/guide-ja.md");
    put(&target, DOC_JA);
    let (code, out, err) = fx.record_now("docs/guide.md");
    let digest = sha256(DOC.as_bytes());
    let line = format!("recorded {target} for docs/guide.md at {digest}");
    assert_eq!((code, lines(&out), err.as_str()), (Some(0), vec![line], ""));
    let entry = |source: &str, text: &str, translation: &str| {
        format!(
            r#"    "{source}": {{
      "lang": "ja",
      "source_sha256": "{}",
      "suffix": "-ja",
      "translation_sha256": "{}"
    }}"#,
            sha256(text.as_bytes()),
            sha256(translation.as_bytes())
        )
    };
    let holds = |entries: &str| {
        let text = fs::read_to_string(fx.set("main", ".record.json")).unwrap();
        let want = format!(
            r#"{{
  "ref": "refs/heads/main",
  "translations": {{
{entries}
  }},
  "version": 1
}}
"#
        );
        assert_eq!(text, want);
    };
    let guide = entry("docs/guide.md", DOC, DOC_JA);
    holds(&guide);
    fx.says(0, &[&format!("matching docs/guide.md: {target}")]);

    // Another one goes in its place by name, from a directory below, as not
    // yet added.
    fx.write("docs/added.md", "# New\n");
    put(&fx.set("main", "docs/added-ja.md"), "# 新\n");
    let (code, _, err) = fx.record_in("foo/docs", "added.md", "# New\n");
    assert_eq!(code, Some(0), "{err}");
    let added = entry("docs/added.md", "# New\n", "# 新\n");
    holds(&format!("{added},\n{guide}"));
}

#[test]
fn tr_record_refuses_what_it_cannot_vouch_for() {
    let fx = with_doc();
    fx.refused("docs/guide.md", "-ja.md: no translation there");
    let target = fx.set("main", "docs/guide-ja.md");
    put(&target, "# タイトル\n");
    fx.refused(
        "docs/guide.md",
        &format!("{target}: the headings and fenced blocks differ from docs/guide.md: "),
    );
    put(&target, DOC_JA);
    // Not the version translated.
    let (code, _, err) = fx.record_in("foo", "docs/guide.md", GUIDE);
    assert_eq!(code, Some(2));
    let now = sha256(DOC.as_bytes());
    assert!(
        err.contains(&format!(
            "the source changed since; its SHA-256 is now {now}"
        )),
        "{err}"
    );
    let args = ["tr", "record", "--source-sha", "ABC", "--", "docs/guide.md"];
    let (code, _, err) = fx.0.run("foo", &args);
    assert_eq!(code, Some(2));
    assert!(err.contains("--source-sha ABC: not a SHA-256"), "{err}");
    // As from the wrong directory.
    let (code, _, err) = fx.record_in("foo/docs", "docs/guide.md", DOC);
    assert_eq!(code, Some(2));
    let from = fx.0.at("foo/docs");
    let why = format!("docs/guide.md: no such document, as seen from {from}");
    assert!(err.contains(&why), "{err}");
    let (code, _, err) = fx.record_in("foo", "nope.md", "");
    assert_eq!(code, Some(2));
    assert!(err.contains("nope.md: not a public document"), "{err}");
    assert!(fs::metadata(fx.set("main", ".record.json")).is_err());

    fx.git(&["switch", "-q", "--detach"]);
    fx.refused("docs/guide.md", "HEAD is detached");
    fx.git(&["switch", "-q", "main"]);

    put(&fx.0.at("foo-local/.gitignore"), ".state/\n");
    fx.refused(
        "docs/guide.md",
        "translations/ is not an ignored, untracked directory",
    );
    put(&fx.0.at("foo-local/.gitignore"), "translations/\n");
    fx.refused(
        "docs/guide.md",
        ".state/ is not an ignored, untracked directory",
    );
}

#[test]
fn tr_record_tells_of_a_translation_left_as_it_was() {
    let fx = with_doc();
    let target = fx.set("main", "docs/guide-ja.md");
    let recorded = |text: &str| {
        fx.write("docs/guide.md", text);
        let (code, out, err) = fx.record_now("docs/guide.md");
        assert_eq!(code, Some(0), "{err}");
        let digest = sha256(text.as_bytes());
        let line = format!("recorded {target} for docs/guide.md at {digest}");
        lines(&out)[0].strip_prefix(&line).unwrap().to_owned()
    };
    put(&target, DOC_JA);
    assert_eq!(recorded(DOC), "");
    assert_eq!(recorded(DOC), "");
    // Which is recorded all the same: the change may need none.
    let same = "; the translation is unchanged since it was recorded for another version, \
                language or suffix";
    assert_eq!(recorded(DOC_NEW), same);
    fx.guide_is("matching");
    fx.manifest("[translations]\nlang = \"fr\"\nsuffix = \"-ja\"\n");
    assert_eq!(recorded(DOC_NEW), same);
    assert_eq!(recorded(DOC_NEW), "");
    fx.manifest("[translations]\nlang = \"fr\"\nsuffix = \"-fr\"\n");
    fs::copy(&target, fx.set("main", "docs/guide-fr.md")).unwrap();
    assert!(fx.record_now("docs/guide.md").1.trim_end().ends_with(same));
    fx.manifest(TRANSLATIONS);
    fx.write("docs/guide.md", DOC);
    put(&target, DOC_JA_NEW);
    assert_eq!(recorded(DOC), "");
}

#[test]
fn tr_record_refuses_an_empty_translation() {
    let fx = Translated::new();
    fx.write("plain.md", "Text.\n");
    let target = fx.set("main", "plain-ja.md");
    for text in ["", "\u{3000}\n"] {
        put(&target, text);
        fx.refused("plain.md", &format!("{target}: the translation is empty"));
    }
    put(&target, "本文。\n");
    assert_eq!(fx.record_now("plain.md").0, Some(0));
    // Of an empty document it is right.
    fx.write("plain.md", "\u{3000}\n");
    put(&target, "");
    assert_eq!(fx.record_now("plain.md").0, Some(0));
}

#[test]
fn the_hint_of_tr_status_runs_as_it_is() {
    let fx = Translated::new();
    fx.write("-a b.md", "# x\n");
    put(&fx.set("main", "-a b-ja.md"), "# y\n");
    let (_, status) = fx.status(&["--", "-a b.md"]);
    let hint = status[0].split("once it is right, run ").nth(1).unwrap();
    assert!(hint.ends_with(" -- '-a b.md'"), "{hint}");
    let (code, out, err) = fx.0.shell("foo", hint);
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(fx.status(&[]).1[0].starts_with("matching -a b.md: "));
}

#[test]
fn tr_record_takes_a_named_document_that_untranslated_lists() {
    let fx = with_doc();
    put(&fx.0.at("foo-local/.untranslated"), "docs/guide.md\n");
    put(&fx.set("main", "docs/guide-ja.md"), DOC_JA);
    assert_eq!(fx.record_now("docs/guide.md").0, Some(0));
}

#[test]
fn tr_record_leaves_a_record_it_cannot_read_as_it_is() {
    let fx = with_doc();
    put(&fx.set("main", "docs/guide-ja.md"), DOC_JA);
    let record = fx.set("main", ".record.json");
    put(&record, "{");
    fx.refused("docs/guide.md", "not JSON");
    fx.refused(
        "docs/guide.md",
        "; remove it and record its translations again on its branch",
    );
    assert_eq!(fs::read_to_string(&record).unwrap(), "{");
    fs::remove_file(&record).unwrap();
    let elsewhere = fx.0.at("elsewhere.json");
    put(&elsewhere, "{}");
    std::os::unix::fs::symlink(&elsewhere, &record).unwrap();
    fx.refused("docs/guide.md", "no regular file");
    assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "{}");
    assert!(fs::symlink_metadata(&record).unwrap().is_symlink());
}

#[test]
fn tr_record_finds_the_worktree_from_the_document() {
    let fx = with_doc();
    put(&fx.set("main", "docs/guide-ja.md"), DOC_JA);
    let guide = fx.0.at("foo/docs/guide.md");
    // From the sidecar, by the full path, and from elsewhere, by a path from
    // there.
    let (code, _, err) = fx.record_in("foo-local", &guide, DOC);
    assert_eq!(code, Some(0), "{err}");
    let (code, _, err) = fx.record_in("home", "../foo/docs/guide.md", DOC);
    assert_eq!(code, Some(0), "{err}");
    fx.holds("main", &["docs/guide.md"]);
    // From another worktree of the clone, on another branch: the document's
    // branch picks the set.
    fx.git(&["worktree", "add", "-q", "-b", "topic", "../topic"]);
    fs::remove_file(fx.set("main", ".record.json")).unwrap();
    let (code, _, err) = fx.record_in("topic", &guide, DOC);
    assert_eq!(code, Some(0), "{err}");
    fx.holds("main", &["docs/guide.md"]);
    assert!(fs::metadata(fx.set("topic", ".record.json")).is_err());
    // A file in the sidecar is no document.
    let (code, _, err) = fx.record_in("foo", &fx.set("main", "docs/guide-ja.md"), DOC_JA);
    assert_eq!(code, Some(2));
    assert!(
        err.contains("is in a sidecar; tr reads the public documents of a linked checkout"),
        "{err}"
    );
    // A document in no linked checkout is told by where it is.
    put(&fx.0.at("home/x.md"), DOC);
    let (code, _, err) = fx.record_in("foo", &fx.0.at("home/x.md"), DOC);
    assert_eq!(code, Some(2));
    let home = fx.0.at("home");
    assert!(
        err.contains(&format!(
            "{home} is neither a sidecar nor a linked checkout"
        )),
        "{err}"
    );
}

/// The guide with a line more, as `feature` has it.
const DOC_NEW: &str = "# Title\n\nText.\n\n```sh\necho hi\n```\n\n## Part\nNew.\n";
const DOC_JA_NEW: &str = "# タイトル\n\n本文。\n\n```sh\necho hi\n```\n\n## 部\n新。\n";

impl Translated {
    /// `tr promote` with `args`, in the checkout.
    fn promote(&self, args: &[&str]) -> (Option<i32>, String, String) {
        self.0.run("foo", &[&["tr", "promote"], args].concat())
    }
}

/// The fixture after `feature`, whose set recorded a translation of the
/// guide with a line more, was merged into `main`; with `stale`, `main`'s
/// set recorded one of the guide before.
fn merged(stale: bool) -> Translated {
    let fx = with_doc();
    if stale {
        fx.record("main", DOC, DOC_JA);
    }
    fx.git(&["switch", "-q", "-c", "feature"]);
    fx.write("docs/guide.md", DOC_NEW);
    fx.record("feature", DOC_NEW, DOC_JA_NEW);
    fx.commit();
    fx.git(&["switch", "-q", "main"]);
    fx.git(&["merge", "-q", "--ff-only", "feature"]);
    fx
}

#[test]
fn tr_promote_copies_into_the_branchs_set() {
    let fx = merged(false);
    let (from, to) = (
        fx.set("feature", "docs/guide-ja.md"),
        fx.set("main", "docs/guide-ja.md"),
    );
    let copied = format!("{from} to {to}");
    // A dry run takes no lock, and makes nothing.
    let (code, out, err) = fx.promote(&["--dry-run"]);
    let line = format!("would-copy {copied}");
    assert_eq!((code, lines(&out), err.as_str()), (Some(0), vec![line], ""));
    assert!(fs::symlink_metadata(&to).is_err());
    assert!(fs::symlink_metadata(fx.0.at("foo-local/.state")).is_err());

    let (code, out, err) = fx.promote(&[]);
    let line = format!("copied {copied}");
    assert_eq!((code, lines(&out), err.as_str()), (Some(0), vec![line], ""));
    assert_eq!(fs::read_to_string(&to).unwrap(), DOC_JA_NEW);
    assert_eq!(fs::read_to_string(&from).unwrap(), DOC_JA_NEW);
    assert_eq!(fx.saved("main")["ref"], "refs/heads/main");
    fx.holds("main", &["docs/guide.md"]);
    fx.says(0, &[&format!("matching docs/guide.md: {to}")]);

    // A named document tells why it is not copied.
    let (code, out, _) = fx.promote(&["docs/guide.md", "nope.md"]);
    let skipped = "docs/guide.md: matching, with no translation in another set to promote";
    let unknown = "nope.md: not a public Markdown document of this worktree";
    let want = [format!("unknown {unknown}"), format!("skipped {skipped}")];
    assert_eq!((code, lines(&out)), (Some(1), want.to_vec()));
}

#[test]
fn tr_promote_says_why_it_copies_nothing() {
    use std::os::unix::fs::PermissionsExt;

    // Another set has another translation of the same version.
    let fx = merged(false);
    let own = fx.record("main", DOC_NEW, DOC_JA_NEW);
    let better = format!("{DOC_JA_NEW}手直し。\n");
    let theirs = fx.record("feature", DOC_NEW, &better);
    let (code, out, _) = fx.promote(&["docs/guide.md"]);
    let run = to_record(DOC_NEW, &fx.0.at("foo/docs/guide.md"));
    let why = format!(
        "skipped docs/guide.md: matching, but {theirs} is another translation of this version; \
         to use it, copy it to {own}, then run {run}"
    );
    assert_eq!((code, lines(&out)), (Some(0), vec![why]));
    assert_eq!(fs::read_to_string(&own).unwrap(), DOC_JA_NEW);

    put(&fx.0.at("foo-local/.untranslated"), "docs/guide.md\n");
    let (code, out, _) = fx.promote(&["docs/guide.md"]);
    let why = "skipped docs/guide.md: listed in .untranslated".to_owned();
    assert_eq!((code, lines(&out)), (Some(0), vec![why]));

    // A document that cannot be read is told of, named or not.
    let guide = fx.0.at("foo/docs/guide.md");
    let mode = |mode| fs::set_permissions(&guide, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o000);
    if fs::read(&guide).is_ok() {
        return; // Root reads anyway.
    }
    for args in [&[][..], &["docs/guide.md"]] {
        let (code, out, _) = fx.promote(args);
        assert_eq!(code, Some(2), "{out}");
        let told = &lines(&out)[0];
        assert!(told.starts_with("unreadable docs/guide.md: "), "{out}");
    }
    mode(0o644);
}

#[test]
fn tr_promote_replaces_a_stale_translation_and_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;

    let fx = merged(true);
    let target = fx.set("main", "docs/guide-ja.md");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    let (code, out, err) = fx.promote(&[]);
    assert_eq!(code, Some(0), "{out}{err}");
    assert_eq!(fs::read_to_string(&target).unwrap(), DOC_JA_NEW);
    let mode = fs::metadata(&target).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let digest = sha256(DOC_NEW.as_bytes());
    assert_eq!(
        fx.saved("main")["translations"]["docs/guide.md"]["source_sha256"],
        digest.as_str()
    );
}

#[test]
fn tr_promote_run_again_records_what_an_earlier_run_only_copied() {
    use std::os::unix::fs::PermissionsExt;

    let fx = merged(true);
    // The record cannot be replaced, while the translation below can.
    let set = fx.set("main", "");
    let mode = |mode| fs::set_permissions(&set, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o555);
    if fs::write(fx.set("main", "x"), "").is_ok() {
        return; // Root writes anyway.
    }
    let (code, _, err) = fx.promote(&[]);
    mode(0o755);
    assert_eq!(code, Some(2), "{err}");
    let target = fx.set("main", "docs/guide-ja.md");
    assert_eq!(fs::read_to_string(&target).unwrap(), DOC_JA_NEW);
    let (code, out, err) = fx.promote(&[]);
    assert_eq!(code, Some(0), "{out}{err}");
    fx.says(0, &[&format!("matching docs/guide.md: {target}")]);
}

#[test]
fn tr_promote_keeps_a_translation_no_record_vouches_for() {
    let kept = |fx: &Translated, args: &[&str], target: &str, text: &str| {
        let (code, out, err) = fx.promote(args);
        let why =
            format!("kept {target} differs from its record or has none; move it aside to promote");
        assert_eq!((code, lines(&out), err.as_str()), (Some(1), vec![why], ""));
        assert_eq!(fs::read_to_string(target).unwrap(), text);
    };
    // Edited after its record.
    let fx = merged(true);
    let target = fx.set("main", "docs/guide-ja.md");
    let edited = format!("{DOC_JA}手直し。\n");
    put(&target, &edited);
    kept(&fx, &[], &target, &edited);

    // With no record.
    let fx = merged(false);
    let target = fx.set("main", "docs/guide-ja.md");
    put(&target, "手で書いた訳\n");
    kept(&fx, &[], &target, "手で書いた訳\n");

    // The own set's, edited beside a match elsewhere, which applies.
    let fx = with_doc();
    fx.record("main", DOC, DOC_JA);
    fx.git(&["switch", "-q", "-c", "feature"]);
    let own = fx.record("feature", DOC, DOC_JA);
    let edited = format!("{DOC_JA}追記。\n");
    put(&own, &edited);
    fx.not_promotable();
    kept(&fx, &["--dry-run"], &own, &edited);
}

#[test]
fn tr_promote_copies_nothing_while_a_record_cannot_be_used() {
    let fx = merged(false);
    let target = fx.set("main", "docs/guide-ja.md");
    put(&fx.set("zzz", ".record.json"), "{");
    let (code, out, err) = fx.promote(&[]);
    assert_eq!((code, out.as_str()), (Some(2), ""));
    assert!(err.contains("not JSON"), "{err}");
    assert!(
        err.contains("nothing is promoted until it can be read"),
        "{err}"
    );
    assert!(fs::symlink_metadata(&target).is_err());
}

/// How `tr prune` says what to do with what it keeps.
const BY_HAND: &str = "remove it by hand if you do not need it";
const UNSHARED: &str = "no other set keeps this translation; to keep it, try oss-sidecar tr promote \
                        with its document named, on a branch whose source it matches, or copy it \
                        out of translations/ if there is none";
const ONLY: &str = "# only\n";
const ONLY_JA: &str = "# 唯一\n";

impl Translated {
    /// `tr prune` with `args`, in the checkout.
    fn prune(&self, args: &[&str]) -> (Option<i32>, String, String) {
        self.0.run("foo", &[&["tr", "prune"], args].concat())
    }

    /// Gives the set `set`, of no branch, the guide's translation and one of
    /// `only.md` that no other set has, both recorded.
    fn unmatched(&self, set: &str) {
        put(&self.set(set, "docs/guide-ja.md"), DOC_JA);
        put(&self.set(set, "only-ja.md"), ONLY_JA);
        let entries = [
            entry("docs/guide.md", DOC, DOC_JA),
            entry("only.md", ONLY, ONLY_JA),
        ];
        self.write_record(set, &entries.join(","));
    }

    /// Whether anything is at the path in the set.
    fn has(&self, set: &str, path: &str) -> bool {
        fs::symlink_metadata(self.set(set, path)).is_ok()
    }
}

/// The fixture whose branch `main` recorded the guide's translation, beside
/// the set `gone` that [`Translated::unmatched`] makes.
fn pruned() -> Translated {
    let fx = with_doc();
    fx.record("main", DOC, DOC_JA);
    fx.unmatched("gone");
    fx
}

/// The directories and files below `root` but a `.git`, with what the files
/// hold.
fn snapshot(root: &str) -> Vec<(String, Vec<u8>)> {
    fn walk(dir: &std::path::Path, found: &mut Vec<(String, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if path.ends_with(".git") {
                continue;
            } else if meta.is_dir() {
                found.push((format!("{}/", path.display()), Vec::new()));
                walk(&path, found);
            } else {
                found.push((
                    path.display().to_string(),
                    fs::read(&path).unwrap_or_default(),
                ));
            }
        }
    }
    let mut found = Vec::new();
    walk(std::path::Path::new(root), &mut found);
    found.sort();
    found
}

#[test]
fn tr_prune_removes_what_another_set_keeps_and_lists_the_rest() {
    let fx = pruned();
    let guide = fx.set("gone", "docs/guide-ja.md");
    let only = fx.set("gone", "only-ja.md");
    let removed = format!("{guide}, which main keeps");
    let kept = format!("kept {only}: {UNSHARED}; {BY_HAND}");
    // A dry run takes no lock, and changes nothing, not even the empty
    // directories that a run removes.
    fs::create_dir_all(fx.set("gone", "empty/inner")).unwrap();
    let sidecar = fx.0.at("foo-local");
    let before = snapshot(&sidecar);
    let (code, out, err) = fx.prune(&["--dry-run"]);
    let want = vec![format!("would-remove {removed}"), kept.clone()];
    assert_eq!((code, lines(&out), err.as_str()), (Some(1), want, ""));
    assert_eq!(snapshot(&sidecar), before);
    assert!(fs::symlink_metadata(fx.0.at("foo-local/.state")).is_err());

    let (code, out, err) = fx.prune(&[]);
    let want = vec![format!("removed {removed}"), kept];
    assert_eq!((code, lines(&out), err.as_str()), (Some(1), want, ""));
    assert!(!fx.has("gone", "docs") && !fx.has("gone", "empty"));
    assert_eq!(fs::read_to_string(&only).unwrap(), ONLY_JA);
    assert_eq!(
        fs::read_to_string(fx.set("main", "docs/guide-ja.md")).unwrap(),
        DOC_JA
    );
    fx.holds("gone", &["only.md"]);

    // A branch that only a remote has keeps its set.
    let head = fx.0.git(&["-C", "foo", "rev-parse", "HEAD"]);
    fx.git(&["update-ref", "refs/remotes/origin/gone", head.trim()]);
    let (code, out, _) = fx.prune(&[]);
    let sets = fx.0.at("foo-local/translations");
    let ok = format!("ok {sets}/: every set belongs to a branch of this clone");
    assert_eq!((code, lines(&out)), (Some(0), vec![ok]));
}

#[test]
fn tr_prune_removes_a_set_once_nothing_is_left() {
    let fx = pruned();
    fs::remove_file(fx.set("gone", "only-ja.md")).unwrap();
    let set = fx.set("gone", "");
    let dropped = format!(
        "{}: gone; its entry in the set's record is dropped",
        fx.set("gone", "only-ja.md")
    );
    let removed = format!("{}, which main keeps", fx.set("gone", "docs/guide-ja.md"));
    let (code, out, err) = fx.prune(&["--dry-run"]);
    let want = vec![
        format!("would-remove {removed}"),
        format!("would-drop {dropped}"),
        format!("would-remove {set}"),
    ];
    assert_eq!((code, lines(&out), err.as_str()), (Some(0), want, ""));
    assert!(fx.has("gone", "docs/guide-ja.md"));

    let (code, out, _) = fx.prune(&[]);
    let want = vec![
        format!("removed {removed}"),
        format!("dropped {dropped}"),
        format!("removed {set}"),
    ];
    assert_eq!((code, lines(&out)), (Some(0), want));
    assert!(!fx.has("gone", ""));
}

#[test]
fn tr_prune_removes_a_translation_of_a_former_version() {
    // `gone` has the guide before a line was added, and `main` the one after.
    let fx = with_doc();
    fx.write("docs/guide.md", DOC_NEW);
    fx.record("main", DOC_NEW, DOC_JA_NEW);
    // `zz` has the same, which a dry run does not take for kept by `gone`.
    for (args, did) in [(&["--dry-run"][..], "would-remove"), (&[], "removed")] {
        let mut want = Vec::new();
        for set in ["gone", "zz"] {
            let former = fx.record(set, DOC, DOC_JA);
            want.push(format!(
                "{did} {former}, since main has the current version's"
            ));
            want.push(format!("{did} {}", fx.set(set, "")));
        }
        let (code, out, err) = fx.prune(args);
        assert_eq!((code, lines(&out), err.as_str()), (Some(0), want, ""));
    }

    // One stays that is for the current version but another text, or while no
    // other set has the current version's, or the document is gone.
    let kept = |path: &str, text: &str, why: &str| {
        let (code, out, _) = fx.prune(&[]);
        let why = format!("kept {path}: {why}; {BY_HAND}");
        assert_eq!((code, lines(&out)), (Some(1), vec![why]));
        assert_eq!(fs::read_to_string(path).unwrap(), text);
    };
    // `tr promote` would not copy one in another language.
    fx.manifest("[translations]\nlang = \"fr\"\nsuffix = \"-ja\"\n");
    let path = fx.record("gone", DOC, DOC_JA);
    let another = "no other set keeps this translation; to keep it, copy it out of translations/, \
                   since it has another language or suffix than the manifest";
    kept(&path, DOC_JA, another);
    fx.manifest(TRANSLATIONS);
    let other = format!("{DOC_JA_NEW}手直し。\n");
    let path = fx.record("gone", DOC_NEW, &other);
    kept(&path, &other, UNSHARED);
    let path = fx.record("gone", DOC, DOC_JA);
    fx.write("docs/guide.md", "# Newer\n");
    kept(&path, DOC_JA, UNSHARED);
    fs::remove_file(fx.0.at("foo/docs/guide.md")).unwrap();
    kept(&path, DOC_JA, UNSHARED);
}

#[test]
fn tr_prune_counts_no_copy_of_a_set_whose_record_cannot_be_used() {
    let fx = pruned();
    put(&fx.set("main", ".record.json"), "{");
    let guide = fx.set("gone", "docs/guide-ja.md");
    let (code, out, _) = fx.prune(&[]);
    assert_eq!(code, Some(2), "{out}");
    assert!(
        out.contains("; its translations do not count as kept copies"),
        "{out}"
    );
    assert_eq!(fs::read_to_string(&guide).unwrap(), DOC_JA);
}

#[test]
fn tr_prune_keeps_the_first_of_two_pruned_sets() {
    let fx = pruned();
    fx.unmatched("zz");
    let (code, out, _) = fx.prune(&[]);
    assert_eq!(code, Some(1), "{out}");
    let removed = format!("removed {}, which gone keeps", fx.set("zz", "only-ja.md"));
    assert!(lines(&out).contains(&removed), "{out}");
    assert_eq!(
        fs::read_to_string(fx.set("gone", "only-ja.md")).unwrap(),
        ONLY_JA
    );
    assert!(!fx.has("zz", "only-ja.md"));
}

#[test]
fn tr_prune_keeps_what_it_cannot_vouch_for() {
    use std::os::unix::fs::PermissionsExt;

    // Edited after its record.
    let fx = pruned();
    let guide = fx.set("gone", "docs/guide-ja.md");
    put(&guide, "edited\n");
    let (_, out, _) = fx.prune(&[]);
    assert!(
        lines(&out).contains(&format!(
            "kept {guide}: changed after its record; {BY_HAND}"
        )),
        "{out}"
    );
    assert_eq!(fs::read_to_string(&guide).unwrap(), "edited\n");

    // A file the record does not name, and a set whose record cannot be read.
    let fx = pruned();
    let extra = fx.set("gone", "extra-ja.md");
    put(&extra, "extra\n");
    fx.unmatched("zz");
    put(&fx.set("zz", ".record.json"), "{");
    let zz = fx.set("zz", "");
    let before = snapshot(&zz);
    let (code, out, _) = fx.prune(&[]);
    assert_eq!(code, Some(2), "{out}");
    let out = lines(&out);
    assert!(
        out.contains(&format!("kept {extra}: not in the set's record; {BY_HAND}")),
        "{out:?}"
    );
    let unread =
        |line: &String| line.starts_with("unreadable ") && line.ends_with("; the set is kept");
    assert!(out.iter().any(unread), "{out:?}");
    assert_eq!(snapshot(&zz), before);
    assert_eq!(fs::read_to_string(&extra).unwrap(), "extra\n");

    // The copy that would be kept cannot be read, so it does not count.
    let fx = pruned();
    let guide = fx.set("gone", "docs/guide-ja.md");
    let kept = fx.set("main", "docs/guide-ja.md");
    fs::set_permissions(&kept, fs::Permissions::from_mode(0o000)).unwrap();
    let (code, out, _) = fx.prune(&[]);
    fs::set_permissions(&kept, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(code, Some(1));
    assert!(
        lines(&out).contains(&format!("kept {guide}: {UNSHARED}; {BY_HAND}")),
        "{out}"
    );
    assert_eq!(fs::read_to_string(&guide).unwrap(), DOC_JA);

    // Nor does one that changed after its record, or is gone.
    for text in [Some("edited\n"), None] {
        let fx = pruned();
        let guide = fx.set("gone", "docs/guide-ja.md");
        let kept = fx.set("main", "docs/guide-ja.md");
        match text {
            Some(text) => put(&kept, text),
            None => fs::remove_file(&kept).unwrap(),
        }
        assert_eq!(fx.prune(&[]).0, Some(1));
        assert_eq!(fs::read_to_string(&guide).unwrap(), DOC_JA);
    }

    // A directory of the set is a symlink, which is not followed.
    let fx = pruned();
    let outside = fx.0.at("outside");
    put(&format!("{outside}/guide-ja.md"), DOC_JA);
    fs::remove_dir_all(fx.set("gone", "docs")).unwrap();
    std::os::unix::fs::symlink(&outside, fx.set("gone", "docs")).unwrap();
    let (_, out, _) = fx.prune(&[]);
    let odd = format!(
        "kept {}: not a regular file or directory, or could not be read; {BY_HAND}",
        fx.set("gone", "docs")
    );
    assert!(lines(&out).contains(&odd), "{out}");
    assert_eq!(
        fs::read_to_string(format!("{outside}/guide-ja.md")).unwrap(),
        DOC_JA
    );
}

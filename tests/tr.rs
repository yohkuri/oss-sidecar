//! The `tr` commands that write the sets, run in a linked checkout whose
//! sidecar keeps translations into Japanese.

mod support;

use std::fs;
use std::process::Command;

use oss_sidecar::base::digest::sha256;
use serde_json::{Value, json};
use support::linked::{put, told};
use support::translated::{GUIDE, TRANSLATIONS, Translated, lines};

const DOC: &str = "# Title\n\nText.\n\n```sh\necho hi\n```\n\n## Part\n";
const DOC_JA: &str = "# タイトル\n\n本文。\n\n```sh\necho hi\n```\n\n## 部\n";
/// Why `docs/guide-ja.md/x.md` gets no translation beside that of the guide.
const NEEDS_DIRECTORY: &str =
    "its translation needs a directory docs/guide-ja.md/ where the translation of docs/guide.md is";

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

    /// `tr record` of `docs/guide.md` as it is now, with a Git that first
    /// runs the shell line `then` as [`Translated::meanwhile`] says.
    fn record_meanwhile(&self, when: &str, nth: u32, then: &str) -> (Option<i32>, String, String) {
        let text = fs::read_to_string(self.0.at("foo/docs/guide.md")).unwrap();
        let command = self.record_command("foo", "docs/guide.md", &text);
        self.meanwhile(command, when, nth, then)
    }

    /// Runs `command` with a Git that first runs the shell line `then` at its
    /// `nth` call whose arguments hold `when`. Only Git is on the PATH: the
    /// line uses builtins, or the Git at [`Translated::real_git`].
    fn meanwhile(
        &self,
        mut command: Command,
        when: &str,
        nth: u32,
        then: &str,
    ) -> (Option<i32>, String, String) {
        let count = self.0.at("calls");
        let first = format!(
            "case \"$*\" in *'{when}'*) n=0; [ -f '{count}' ] && read n < '{count}'; \
             n=$((n + 1)); echo $n > '{count}'; [ $n = {nth} ] && {{ {then}; }};; esac"
        );
        let dir = self.0.git_after(
            &format!("meanwhile-{nth}-{}", sha256(then.as_bytes())),
            &first,
        );
        let _ = fs::remove_file(&count);
        told(command.env("PATH", format!("{dir}:{}", self.0.at("bin"))))
    }

    /// The Git that the one of [`Translated::meanwhile`] runs.
    fn real_git(&self) -> String {
        self.0.at("bin/git")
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
    let entry = json!({
        "source_sha256": digest,
        "translation_sha256": sha256(DOC_JA.as_bytes()),
        "lang": "ja",
        "suffix": "-ja",
    });
    let want = json!({
        "version": 1, "ref": "refs/heads/main", "translations": {"docs/guide.md": entry},
    });
    let text = fs::read_to_string(fx.set("main", ".record.json")).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), want);
    assert!(
        text.starts_with("{\n  \"") && text.ends_with("}\n"),
        "{text}"
    );
    fx.says(0, &[&format!("matching docs/guide.md: {target}")]);

    // Another one goes beside it, from a directory below, as not yet added.
    fx.write("docs/new.md", "# New\n");
    put(&fx.set("main", "docs/new-ja.md"), "# 新\n");
    let (code, _, err) = fx.record_in("foo/docs", "new.md", "# New\n");
    assert_eq!(code, Some(0), "{err}");
    fx.holds("main", &["docs/guide.md", "docs/new.md"]);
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
    let (code, _, err) = fx.record_in("foo", "nope.md", "");
    assert_eq!(code, Some(2));
    assert!(err.contains("nope.md: not a public document"), "{err}");
    fx.write("docs/guide-ja.md/x.md", "# x\n");
    fx.refused(
        "docs/guide-ja.md/x.md",
        &format!("docs/guide-ja.md/x.md: {NEEDS_DIRECTORY}"),
    );
    fs::remove_dir_all(fx.0.at("foo/docs/guide-ja.md")).unwrap();
    assert!(fs::metadata(fx.set("main", ".record.json")).is_err());

    fx.git(&["switch", "-q", "--detach"]);
    fx.refused("docs/guide.md", "HEAD is detached");
    fx.git(&["switch", "-q", "main"]);
    fx.write_record("main", "other", "");
    fx.refused(
        "docs/guide.md",
        "names refs/heads/other, not refs/heads/main",
    );
    fs::remove_file(fx.set("main", ".record.json")).unwrap();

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
fn tr_record_tells_one_file_with_two_names_from_a_symlink() {
    let fx = with_doc();
    fx.write("docs/other.md", "# Other\n");
    let target = fx.set("main", "docs/guide-ja.md");
    put(&target, DOC_JA);
    let other = fx.set("main", "docs/other-ja.md");
    std::os::unix::fs::symlink("guide-ja.md", &other).unwrap();
    assert_eq!(fx.record_now("docs/guide.md").0, Some(0));
    fs::remove_file(&other).unwrap();
    fs::hard_link(&target, &other).unwrap();
    fx.refused(
        "docs/guide.md",
        &format!("{target} is the same file as {other} on disk"),
    );
}

#[test]
fn tr_record_drops_another_sources_entry_for_the_same_file() {
    let fx = Translated::new();
    fx.write("a.md", "# a\n");
    fx.write("a-old.md", "# b\n");
    // With the suffix -old-ja, the translation of a.md is a-old-ja.md.
    fx.manifest("[translations]\nlang = \"ja\"\nsuffix = \"-old-ja\"\n");
    put(&fx.set("main", "a-old-ja.md"), "# い\n");
    assert_eq!(fx.record_now("a.md").0, Some(0));
    fx.manifest(TRANSLATIONS);
    put(&fx.set("main", "a-old-ja.md"), "# う\n");
    assert_eq!(fx.record_now("a-old.md").0, Some(0));
    fx.holds("main", &["a-old.md"]);
}

#[test]
fn the_hint_of_tr_status_runs_as_it_is() {
    let fx = Translated::new();
    fx.write("-a b.md", "# x\n");
    put(&fx.set("main", "-a b-ja.md"), "# y\n");
    let (_, status) = fx.status(&["--", "-a b.md"]);
    let hint = status[0].split(" and run ").nth(1).unwrap();
    assert!(hint.ends_with(" -- '-a b.md'"), "{hint}");
    let (code, out, err) = fx.0.shell("foo", hint);
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(fx.status(&[]).1[0].starts_with("matching -a b.md: "));
}

#[test]
fn tr_record_checks_again_what_may_change_meanwhile() {
    let fx = with_doc();
    let target = fx.set("main", "docs/guide-ja.md");
    let record = fx.set("main", ".record.json");
    let guide = fx.0.at("foo/docs/guide.md");
    // The second question for the branch is the last check's first.
    let cases = [
        (
            format!("printf x >> '{guide}'"),
            "docs/guide.md: the source changed since",
        ),
        (
            format!("printf x >> '{target}'"),
            "changed meanwhile; run the command again",
        ),
        (
            format!(
                "'{}' -C '{}' switch -q -c other",
                fx.0.at("bin/git"),
                fx.0.at("foo")
            ),
            "the branch changed meanwhile",
        ),
    ];
    // The branch changes last: nothing switches back.
    let unchanged = r#"{"version": 1, "ref": "refs/heads/main", "translations": {}}"#;
    for (then, why) in cases {
        put(&target, DOC_JA);
        put(&guide, DOC);
        put(&record, unchanged);
        let (code, _, err) = fx.record_meanwhile("symbolic-ref", 2, &then);
        assert_eq!(code, Some(2), "{then}: {err}");
        assert!(err.contains(why), "{then}: {err}");
        assert_eq!(fs::read_to_string(&record).unwrap(), unchanged);
    }
}

#[test]
fn tr_record_checks_the_sidecar_again_once_it_holds_the_lock() {
    let fx = with_doc();
    put(&fx.set("main", "docs/guide-ja.md"), DOC_JA);
    // The first check passes; the sidecar stops ignoring translations/ before
    // the second.
    let gitignore = fx.0.at("foo-local/.gitignore");
    let then = format!("printf '.state/\\n' > '{gitignore}'");
    let (code, _, err) = fx.record_meanwhile("check-ignore", 2, &then);
    assert_eq!(code, Some(2), "{err}");
    assert!(
        err.contains("translations/ is not an ignored, untracked directory"),
        "{err}"
    );
    assert!(fs::metadata(fx.set("main", ".record.json")).is_err());
}

#[test]
fn tr_record_takes_a_named_document_that_untranslated_lists() {
    let fx = with_doc();
    put(
        &fx.0.at("foo-local/.untranslated"),
        "docs/guide.md\ndocs/guide-ja.md/x.md\n",
    );
    put(&fx.set("main", "docs/guide-ja.md"), DOC_JA);
    assert_eq!(fx.record_now("docs/guide.md").0, Some(0));
    // Named, it still meets the documents that are not listed.
    put(
        &fx.0.at("foo-local/.untranslated"),
        "docs/guide-ja.md/x.md\n",
    );
    fx.write("docs/guide-ja.md/x.md", "# x\n");
    fx.refused("docs/guide-ja.md/x.md", NEEDS_DIRECTORY);
}

#[test]
fn tr_record_leaves_a_record_it_cannot_read_as_it_is() {
    let fx = with_doc();
    put(&fx.set("main", "docs/guide-ja.md"), DOC_JA);
    let record = fx.set("main", ".record.json");
    put(&record, "{");
    fx.refused("docs/guide.md", "not JSON");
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
fn tr_record_takes_another_spelling_of_a_document_as_git_lists_it() {
    let fx = with_doc();
    // Only where the file system takes it for the same file.
    if fs::metadata(fx.0.at("foo/docs/GUIDE.md")).is_err() {
        return;
    }
    put(&fx.set("main", "docs/guide-ja.md"), DOC_JA);
    let (code, out, err) = fx.record_in("foo", "docs/GUIDE.md", DOC);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains(" for docs/guide.md at "), "{out}");
    assert!(fx.saved("main")["translations"]["docs/guide.md"].is_object());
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
/// What a set's translation of the guide is kept at once moved aside.
const HELD: &str = "foo-local/.state/moved/translations/main/1/guide-ja.md";

impl Translated {
    /// `tr promote` with `args`, in the checkout.
    fn promote(&self, args: &[&str]) -> (Option<i32>, String, String) {
        self.0.run("foo", &[&["tr", "promote"], args].concat())
    }

    /// `tr promote` with a Git that first runs the shell line `then` as the
    /// branch is asked for the second time, just before the record is saved.
    fn promote_meanwhile(&self, then: &str) -> (Option<i32>, String, String) {
        let command = self.0.command("foo", &["tr", "promote"]);
        self.meanwhile(command, "symbolic-ref", 2, then)
    }

    /// `tr promote` with a Git that first runs the shell line `then` once
    /// the catalog is made, before anything is copied.
    fn promote_after_the_catalog(&self, then: &str) -> (Option<i32>, String, String) {
        let command = self.0.command("foo", &["tr", "promote"]);
        self.meanwhile(command, "core.ignorecase", 2, then)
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
    // Nothing was moved aside.
    assert!(fs::symlink_metadata(fx.0.at("foo-local/.state/moved")).is_err());

    // A named document tells why it is not copied.
    let (code, out, _) = fx.promote(&["docs/guide.md", "nope.md"]);
    let skipped = "docs/guide.md: matching, with no translation in another set to promote";
    let unknown = "nope.md: not a public Markdown document of this worktree";
    let want = [format!("unknown {unknown}"), format!("skipped {skipped}")];
    assert_eq!((code, lines(&out)), (Some(1), want.to_vec()));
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
    // The former one is gone, with the directory it was moved into.
    let aside = fx.0.at("foo-local/.state/moved/translations/main");
    assert_eq!(fs::read_dir(aside).unwrap().count(), 0);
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
    let (_, lines) = fx.status(&[]);
    assert!(
        !lines.iter().any(|line| line.starts_with("promotable")),
        "{lines:?}"
    );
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

    // The own set's record, by another name of it, names another branch.
    let fx = merged(false);
    fx.write_record("MAIN", "other", "");
    if fs::symlink_metadata(fx.set("main", ".record.json")).is_err() {
        return; // The file system tells case apart.
    }
    let (_, lines) = fx.status(&[]);
    assert!(
        !lines.iter().any(|line| line.starts_with("promotable")),
        "{lines:?}"
    );
    let (code, _, err) = fx.promote(&[]);
    assert_eq!(code, Some(2));
    assert!(
        err.contains("names refs/heads/other, not refs/heads/main"),
        "{err}"
    );
}

#[test]
fn tr_promote_keeps_the_former_translation_when_the_record_is_not_saved() {
    let fx = merged(true);
    let target = fx.set("main", "docs/guide-ja.md");
    let switch = format!(
        "'{}' -C '{}' switch -q -c other",
        fx.real_git(),
        fx.0.at("foo")
    );
    let (code, out, err) = fx.promote_meanwhile(&switch);
    assert_eq!(code, Some(2), "{out}{err}");
    assert!(err.contains("the branch changed meanwhile"), "{err}");
    let held = fx.0.at(HELD);
    let why = format!("kept the former {target} is kept at {held}, since the record was not saved");
    let copied = format!(
        "copied {} to {target}",
        fx.set("feature", "docs/guide-ja.md")
    );
    assert_eq!(lines(&out), [copied, why]);
    assert_eq!(fs::read_to_string(&held).unwrap(), DOC_JA);
    let digest = sha256(DOC.as_bytes());
    assert_eq!(
        fx.saved("main")["translations"]["docs/guide.md"]["source_sha256"],
        digest.as_str()
    );
}

#[test]
fn tr_promote_keeps_a_former_translation_edited_after_its_move() {
    let fx = merged(true);
    let target = fx.set("main", "docs/guide-ja.md");
    let held = fx.0.at(HELD);
    let (code, out, err) = fx.promote_meanwhile(&format!("printf 'edited\\n' > '{held}'"));
    assert_eq!(code, Some(1), "{out}{err}");
    let why = format!(
        "kept {target}: the former translation changed after it was moved aside, and is kept at {held}"
    );
    assert!(lines(&out).contains(&why), "{out}");
    assert_eq!(fs::read_to_string(&held).unwrap(), "edited\n");
    assert_eq!(fs::read_to_string(&target).unwrap(), DOC_JA_NEW);
    fx.holds("main", &["docs/guide.md"]);
    fx.says(0, &[&format!("matching docs/guide.md: {target}")]);
}

#[test]
fn tr_promote_copies_nothing_that_changed_after_the_catalog() {
    // Each file that changes, and how the report names it.
    type Named = fn(&Translated) -> String;
    let from: Named = |fx| fx.set("feature", "docs/guide-ja.md");
    let cases: [(Named, Named); 2] = [
        (from, from),
        (
            |fx| fx.0.at("foo/docs/guide.md"),
            |_| "docs/guide.md".to_owned(),
        ),
    ];
    for (path, shown) in cases {
        let fx = merged(true);
        let changed = path(&fx);
        let why = format!("changed {} changed meanwhile; not promoted", shown(&fx));
        let target = fx.set("main", "docs/guide-ja.md");
        let record = fs::read_to_string(fx.set("main", ".record.json")).unwrap();
        let (code, out, err) = fx.promote_after_the_catalog(&format!("echo more >> '{changed}'"));
        assert_eq!((code, lines(&out), err.as_str()), (Some(1), vec![why], ""));
        assert_eq!(fs::read_to_string(&target).unwrap(), DOC_JA);
        let now = fs::read_to_string(fx.set("main", ".record.json")).unwrap();
        assert_eq!(now, record);
        assert!(fs::symlink_metadata(fx.0.at("foo-local/.state/moved")).is_err());
    }
}

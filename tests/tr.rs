//! The `tr` commands that write the sets, run in a linked checkout whose
//! sidecar keeps translations into Japanese.

mod support;

use std::fs;

use oss_sidecar::base::digest::sha256;
use serde_json::{Value, json};
use support::linked::put;
use support::translated::{GUIDE, Translated, lines};

const DOC: &str = "# Title\n\nText.\n\n```sh\necho hi\n```\n\n## Part\n";
const DOC_JA: &str = "# タイトル\n\n本文。\n\n```sh\necho hi\n```\n\n## 部\n";

impl Translated {
    /// `tr record` of the document at `path`, run in `cwd`, as made for the
    /// source `text`.
    fn record_in(&self, cwd: &str, path: &str, text: &str) -> (Option<i32>, String, String) {
        let digest = sha256(text.as_bytes());
        let args = ["tr", "record", "--source-sha", &digest, "--", path];
        self.0.run(cwd, &args)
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

    fn saved(&self, set: &str) -> Value {
        let data = fs::read(self.set(set, ".record.json")).unwrap();
        serde_json::from_slice(&data).unwrap()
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
    assert_eq!(fx.saved("main"), want);
    let text = fs::read_to_string(fx.set("main", ".record.json")).unwrap();
    assert!(
        text.starts_with("{\n  \"") && text.ends_with("}\n"),
        "{text}"
    );
    let (code, status) = fx.status(&[]);
    assert_eq!(code, Some(0));
    assert_eq!(status, [format!("matching docs/guide.md: {target}")]);

    // Another one goes beside it, from a directory below, as not yet added.
    fx.write("docs/new.md", "# New\n");
    put(&fx.set("main", "docs/new-ja.md"), "# 新\n");
    let (code, _, err) = fx.record_in("foo/docs", "new.md", "# New\n");
    assert_eq!(code, Some(0), "{err}");
    let saved = fx.saved("main");
    let sources: Vec<_> = saved["translations"].as_object().unwrap().keys().collect();
    assert_eq!(sources, ["docs/guide.md", "docs/new.md"]);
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
    let why = "its translation needs a directory docs/guide-ja.md/ where the translation of docs/guide.md is";
    fx.refused(
        "docs/guide-ja.md/x.md",
        &format!("docs/guide-ja.md/x.md: {why}"),
    );
    fs::remove_dir_all(fx.0.at("foo/docs/guide-ja.md")).unwrap();
    assert!(fs::metadata(fx.set("main", ".record.json")).is_err());

    fx.git(&["switch", "-q", "--detach"]);
    fx.refused("docs/guide.md", "HEAD is detached");
    fx.git(&["switch", "-q", "main"]);
    let other = json!({"version": 1, "ref": "refs/heads/other", "translations": {}});
    put(&fx.set("main", ".record.json"), other.to_string());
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
    fx.manifest("[translations]\nlang = \"ja\"\nsuffix = \"-ja\"\n");
    put(&fx.set("main", "a-old-ja.md"), "# う\n");
    assert_eq!(fx.record_now("a-old.md").0, Some(0));
    let saved = fx.saved("main");
    let sources: Vec<_> = saved["translations"].as_object().unwrap().keys().collect();
    assert_eq!(sources, ["a-old.md"]);
}

#[test]
fn the_hint_of_tr_status_runs_as_it_is() {
    let fx = Translated::new();
    fx.write("-a b.md", "# x\n");
    put(&fx.set("main", "-a b-ja.md"), "# y\n");
    let (_, status) = fx.status(&["--", "-a b.md"]);
    let hint = status[0].split(" and run ").nth(1).unwrap();
    assert!(hint.ends_with(" -- '-a b.md'"), "{hint}");
    // Run by a shell in the checkout, with only this command on its PATH.
    let bin = fx.0.at("bin");
    fs::copy(
        env!("CARGO_BIN_EXE_oss-sidecar"),
        format!("{bin}/oss-sidecar"),
    )
    .unwrap();
    let mut shell = fx.0.isolated(std::process::Command::new("/bin/sh"));
    let (code, out, err) =
        support::linked::told(shell.args(["-c", hint]).current_dir(fx.0.at("foo")));
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(fx.status(&[]).1[0].starts_with("matching -a b.md: "));
}

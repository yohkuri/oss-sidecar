//! The repair that hooks run in a linked worktree, called as the library,
//! with the real Git, and without a hook.

mod support;

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::symlink;

use oss_sidecar::git::Git;
use oss_sidecar::hook::repair::{self, Found, When};
use oss_sidecar::link::{self, Linked};
use oss_sidecar::ownership;
use oss_sidecar::rt::Deadline;
use serde_json::json;
use support::fresh::{Fresh, SETTINGS, item};
use support::linked::put;
use support::names;

const WT_RECORD: &str = "foo/.git/worktrees/wt/oss-sidecar/owned.json";

/// The environment the commands of these tests get, with Git from `path`.
fn env(fx: &Fresh, path: &str) -> Vec<(OsString, OsString)> {
    let env = fx.env(path).into_iter();
    env.map(|(key, value)| (key.into(), value.into())).collect()
}

/// The link of the worktree `worktree`, as a hook checks it first.
fn linked(fx: &Fresh, worktree: &str) -> Linked {
    let env = env(fx, &fx.at("bin"));
    let deadline = Deadline::unarmed();
    let git = Git::new(&deadline, &env);
    let top = fx.at(worktree);
    link::resolve_linked(&git, &fx.at("home"), &fx.at("foo-local"), &top).unwrap()
}

/// Repairs `worktree` at `when` toward `linked`, with `home` as the home
/// directory and Git from `path`.
fn run_repair(
    fx: &Fresh,
    linked: &Linked,
    worktree: &str,
    when: When,
    home: &str,
    path: &str,
) -> Option<Found> {
    let env = env(fx, path);
    let deadline = Deadline::unarmed();
    let git = Git::new(&deadline, &env);
    repair::run(&git, home, linked, &fx.at(worktree), when)
}

fn repair_with(fx: &Fresh, worktree: &str, when: When, home: &str, path: &str) -> Option<Found> {
    run_repair(fx, &linked(fx, worktree), worktree, when, home, path)
}

fn repair(fx: &Fresh, worktree: &str, when: When) -> Found {
    repair_with(fx, worktree, when, &fx.at("home"), &fx.at("bin")).expect("looked")
}

/// What `repair` said, each line with the paths cut to the fixture's.
fn lines(fx: &Fresh, lines: &[String]) -> Vec<String> {
    let root = fx.at("");
    let root = root.trim_end_matches('/');
    lines.iter().map(|line| line.replace(root, "")).collect()
}

/// Linked, with the worktree `wt` added afterwards, which has none of the
/// items yet.
fn new_worktree() -> Fresh {
    let fx = Fresh::linked();
    fx.worktree("wt");
    fx
}

/// The worktree `wt` repaired once, so that it holds the tool's items.
fn repaired() -> Fresh {
    let fx = new_worktree();
    let found = repair(&fx, "wt", When::SessionStart);
    assert_eq!(found.done.len(), 2, "{found:?}");
    fx
}

/// Takes the deny out of the main worktree's settings, and returns them as
/// they were.
fn without_deny(fx: &Fresh) -> String {
    let path = fx.at(&format!("foo/{SETTINGS}"));
    let before = fs::read_to_string(&path).unwrap();
    let mut settings: serde_json::Value = serde_json::from_str(&before).unwrap();
    settings["permissions"]["deny"] = json!([]);
    put(&path, settings.to_string());
    before
}

/// Changes the item at `path` in the record of `wt` as `edit` does.
fn edit_item(fx: &Fresh, path: &str, edit: impl FnOnce(&mut serde_json::Value)) {
    let mut record = fx.json(WT_RECORD);
    let items = record["items"].as_array_mut().unwrap();
    edit(items.iter_mut().find(|item| item["path"] == path).unwrap());
    put(&fx.at(WT_RECORD), record.to_string());
}

/// Counts the calls to Git while `f` runs with Git from the directory it is
/// given.
fn git_calls(fx: &Fresh, f: impl FnOnce(&str)) -> usize {
    let log = fx.at("spy.log");
    let spy = fx.git_after("spy", &format!("echo x >> '{log}'"));
    f(&spy);
    fs::remove_dir_all(&spy).unwrap();
    fs::read_to_string(&log).map_or(0, |calls| calls.lines().count())
}

#[test]
fn a_new_worktree_gets_its_items_at_session_start() {
    let fx = new_worktree();
    let found = repair(&fx, "wt", When::SessionStart);
    assert_eq!(
        lines(&fx, &found.done),
        [
            "created /wt/GEMINI.md -> /foo-local/config.md; Antigravity reads it from its next session.",
            "created /wt/.codex/config.toml; Codex reads it from its next session.",
        ]
    );
    assert!(
        found.problems.is_empty() && found.start_problems.is_empty(),
        "{found:?}"
    );
    fx.connected("wt", "foo-local");
    let record = fx.json(WT_RECORD);
    let states: Vec<_> = record["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| &item["state"])
        .collect();
    assert_eq!(states, ["done", "done"]);
}

#[test]
fn after_a_tool_nothing_missing_is_made() {
    let fx = new_worktree();
    assert_eq!(repair(&fx, "wt", When::AfterTool), Found::default());
    assert_eq!(names(&fx.at("wt")), [".git"]);
}

#[test]
fn a_settled_worktree_starts_no_git_and_takes_no_lock() {
    let fx = repaired();
    let _lock = ownership::lock(&fx.at("foo/.git")).unwrap();
    let calls = git_calls(&fx, |git| {
        let found = repair_with(&fx, "wt", When::SessionStart, &fx.at("home"), git);
        assert_eq!(found, Some(Found::default()));
    });
    assert_eq!(calls, 0);
}

#[test]
fn a_busy_lock_skips_repair() {
    let fx = new_worktree();
    let _lock = ownership::lock(&fx.at("foo/.git")).unwrap();
    let found = repair_with(&fx, "wt", When::SessionStart, &fx.at("home"), &fx.at("bin"));
    assert_eq!(found, None);
    assert_eq!(names(&fx.at("wt")), [".git"]);
}

#[test]
fn no_codex_is_made_without_the_deny() {
    let fx = new_worktree();
    let settings = without_deny(&fx);
    let found = repair(&fx, "wt", When::SessionStart);
    assert_eq!(found.done.len(), 1, "{found:?}");
    assert_eq!(
        lines(&fx, &found.start_problems),
        [
            "/wt/.codex/ was not created, since /foo/.claude/settings.local.json lacks Edit(/.codex/**); run `oss-sidecar link`."
        ]
    );
    assert!(!fx.exists("wt/.codex"));
    // Once the deny is back, the next session start makes it.
    put(&fx.at(&format!("foo/{SETTINGS}")), settings);
    let found = repair(&fx, "wt", When::SessionStart);
    assert_eq!(
        lines(&fx, &found.done),
        ["created /wt/.codex/config.toml; Codex reads it from its next session."]
    );
}

#[test]
fn no_codex_is_made_where_settings_are_kept_per_working_directory() {
    let fx = new_worktree();
    let found = repair_with(&fx, "wt", When::SessionStart, &fx.at("foo"), &fx.at("bin")).unwrap();
    assert_eq!(
        lines(&fx, &found.start_problems),
        [
            "/wt/.codex/ was not created, since the hook cannot tell which settings.local.json Claude Code reads here; run `oss-sidecar link`."
        ]
    );
    assert!(fx.exists("wt/GEMINI.md") && !fx.exists("wt/.codex"));
}

#[test]
fn nothing_is_repaired_toward_a_sidecar_the_record_does_not_name() {
    let fx = new_worktree();
    let mut record = fx.record();
    record["store"] = json!(fx.at("elsewhere"));
    fx.set_record(&record);
    assert_eq!(
        repair_with(&fx, "wt", When::SessionStart, &fx.at("home"), &fx.at("bin")),
        None
    );
    assert_eq!(names(&fx.at("wt")), [".git"]);
}

/// Repairs `wt` with the link checked before `change` runs, as when
/// something happens between the check and the lock.
fn repair_after(fx: &Fresh, change: impl FnOnce()) -> Option<Found> {
    let linked = linked(fx, "wt");
    change();
    let (home, bin) = (fx.at("home"), fx.at("bin"));
    run_repair(fx, &linked, "wt", When::SessionStart, &home, &bin)
}

#[test]
fn nothing_is_repaired_once_the_link_changed() {
    let fx = new_worktree();
    let found = repair_after(&fx, || {
        fs::create_dir(fx.at("other-local")).unwrap();
        support::linked::Linked::link(&fx, &fx.at("other-local"));
    });
    assert_eq!(found, None);
    assert_eq!(names(&fx.at("wt")), [".git"]);
}

#[test]
fn nothing_is_repaired_once_the_manifest_is_newer() {
    let fx = new_worktree();
    assert_eq!(repair_after(&fx, || fx.manifest(2, "")), None);
    assert_eq!(names(&fx.at("wt")), [".git"]);
}

#[test]
fn nothing_is_repaired_once_the_worktree_is_gone() {
    let fx = new_worktree();
    let found = repair_after(&fx, || fs::remove_dir_all(fx.at("wt")).unwrap());
    assert_eq!(found, None);
    assert!(!fx.exists("wt"));
}

#[test]
fn no_codex_is_made_where_settings_do_not_read() {
    let fx = new_worktree();
    put(&fx.at(&format!("foo/{SETTINGS}")), "{");
    let found = repair(&fx, "wt", When::SessionStart);
    let told = lines(&fx, &found.start_problems);
    assert_eq!(told.len(), 1, "{found:?}");
    let told = &told[0];
    assert!(told.starts_with("/wt/.codex/ was not created, since the hook cannot read the settings (/foo/.claude/settings.local.json: "), "{told}");
    // `link` would make it before it found the settings unreadable.
    assert!(told.ends_with("; run `oss-sidecar doctor`."), "{told}");
    assert!(!fx.exists("wt/.codex"));
}

#[test]
fn settings_that_do_not_read_are_told_with_where_to_look() {
    let fx = repaired();
    put(&fx.at(&format!("foo/{SETTINGS}")), "{");
    let found = repair(&fx, "wt", When::SessionStart);
    let told = lines(&fx, &found.start_problems);
    assert_eq!(told.len(), 1, "{found:?}");
    assert!(
        told[0]
            .starts_with("the hook cannot read the settings (/foo/.claude/settings.local.json: "),
        "{told:?}"
    );
    assert!(
        told[0].ends_with(
            "to see that Claude Code may not edit the tool's /wt/.codex/; run `oss-sidecar doctor`."
        ),
        "{told:?}"
    );
}

#[test]
fn nothing_is_repaired_for_a_newer_manifest() {
    let fx = new_worktree();
    fx.manifest(2, "");
    assert_eq!(
        repair_with(&fx, "wt", When::SessionStart, &fx.at("home"), &fx.at("bin")),
        None
    );
    assert_eq!(names(&fx.at("wt")), [".git"]);
}

#[test]
fn a_changed_config_is_moved_aside_and_restored_after_a_tool() {
    let fx = repaired();
    put(&fx.at("wt/.codex/config.toml"), "model = \"x\"\n");
    assert!(repair::codex_drifted(&fx.at("wt"), None));
    let found = repair(&fx, "wt", When::AfterTool);
    let done = lines(&fx, &found.done);
    assert_eq!(done.len(), 2, "{found:?}");
    let moved = done[0]
        .strip_prefix("moved /wt/.codex/config.toml, which is not what the tool writes, to ")
        .unwrap();
    let moved = moved.strip_suffix('.').unwrap();
    assert_eq!(fx.read(moved.trim_start_matches('/')), "model = \"x\"\n");
    assert!(moved.starts_with("/foo-local/.state/moved/"), "{moved}");
    assert_eq!(done[1], "restored /wt/.codex/config.toml.");
    fx.connected("wt", "foo-local");
    assert!(!repair::codex_drifted(
        &fx.at("wt"),
        Some(&fx.at("foo-local"))
    ));
}

#[test]
fn a_missing_config_is_written_again() {
    let fx = repaired();
    fs::remove_file(fx.at("wt/.codex/config.toml")).unwrap();
    let found = repair(&fx, "wt", When::AfterTool);
    assert_eq!(
        lines(&fx, &found.done),
        ["restored /wt/.codex/config.toml."]
    );
    fx.connected("wt", "foo-local");
}

#[test]
fn the_main_worktree_is_restored_too() {
    let fx = Fresh::linked();
    put(&fx.at("foo/.codex/config.toml"), "model = \"x\"\n");
    let found = repair(&fx, "foo", When::AfterTool);
    assert_eq!(found.done.len(), 2, "{found:?}");
    assert_eq!(
        fx.read("foo/.codex/config.toml"),
        fx.codex(&fx.at("foo-local"))
    );
}

#[test]
fn a_changed_config_stays_where_the_sidecar_does_not_ignore_its_state() {
    let fx = repaired();
    put(&fx.at("foo-local/.gitignore"), "");
    put(&fx.at("wt/.codex/config.toml"), "model = \"x\"\n");
    let found = repair(&fx, "wt", When::AfterTool);
    assert!(found.done.is_empty(), "{found:?}");
    assert_eq!(
        lines(&fx, &found.problems),
        [
            "/wt/.codex/config.toml is not what the tool writes, and cannot be moved aside: the sidecar /foo-local does not ignore /.state/; add that to its .gitignore."
        ]
    );
    assert_eq!(fx.read("wt/.codex/config.toml"), "model = \"x\"\n");
}

#[test]
fn a_config_toml_directory_is_moved_aside_too() {
    let fx = repaired();
    fs::remove_file(fx.at("wt/.codex/config.toml")).unwrap();
    put(&fx.at("wt/.codex/config.toml/kept"), "mine\n");
    let found = repair(&fx, "wt", When::AfterTool);
    assert_eq!(found.done.len(), 2, "{found:?}");
    fx.connected("wt", "foo-local");
}

#[test]
fn other_files_are_left_for_link() {
    let fx = repaired();
    put(&fx.at("wt/.codex/extra.toml"), "mine\n");
    let found = repair(&fx, "wt", When::SessionStart);
    assert_eq!(
        lines(&fx, &found.problems),
        ["/wt/.codex/extra.toml was not written by the tool; `oss-sidecar link` moves it aside."]
    );
    assert_eq!(fx.read("wt/.codex/extra.toml"), "mine\n");
}

#[test]
fn a_deny_that_link_does_not_write_is_not_asked_for() {
    let fx = new_worktree();
    without_deny(&fx);
    fx.git(&["-C", "foo/.claude", "init", "-q"]);
    let found = repair(&fx, "wt", When::SessionStart);
    assert_eq!(
        lines(&fx, &found.start_problems),
        [
            "/wt/.codex/ was not created, since /foo/.claude/settings.local.json lacks Edit(/.codex/**), and is in a repository of its own, where the tool writes nothing; run `oss-sidecar link`."
        ]
    );
    // As that says, and from then on nothing is left to say.
    fx.link("foo", &[]);
    assert!(fx.exists("wt/.codex/config.toml"));
    let found = repair(&fx, "wt", When::SessionStart);
    assert!(found.start_problems.is_empty(), "{found:?}");
}

#[test]
fn a_missing_deny_is_told_where_the_tool_owns_codex() {
    let fx = repaired();
    without_deny(&fx);
    let found = repair(&fx, "wt", When::SessionStart);
    assert_eq!(
        lines(&fx, &found.start_problems),
        [
            "/foo/.claude/settings.local.json lacks Edit(/.codex/**) for the tool's /wt/.codex/; `oss-sidecar link` adds it."
        ]
    );
}

#[test]
fn items_the_tool_made_and_lost_are_told_not_made_again() {
    let fx = repaired();
    fs::remove_file(fx.at("wt/GEMINI.md")).unwrap();
    fs::remove_dir_all(fx.at("wt/.codex")).unwrap();
    let found = repair(&fx, "wt", When::SessionStart);
    assert!(found.done.is_empty(), "{found:?}");
    assert_eq!(
        lines(&fx, &found.start_problems),
        ["/wt/GEMINI.md, which the tool made, is gone; `oss-sidecar link` makes it again."]
    );
    assert_eq!(
        lines(&fx, &found.problems),
        ["/wt/.codex/, which the tool made, is gone; `oss-sidecar link` makes it again."]
    );
    assert_eq!(names(&fx.at("wt")), [".git"]);
}

#[test]
fn a_stale_gemini_is_told() {
    let fx = repaired();
    let old = fx.at("old/config.md");
    fs::remove_file(fx.at("wt/GEMINI.md")).unwrap();
    symlink(&old, fx.at("wt/GEMINI.md")).unwrap();
    edit_item(&fx, "GEMINI.md", |item| item["target"] = json!(old));
    let found = repair(&fx, "wt", When::SessionStart);
    assert_eq!(
        lines(&fx, &found.start_problems),
        [
            "/wt/GEMINI.md points at /old/config.md, not at this sidecar; `oss-sidecar link` replaces it."
        ]
    );
}

#[test]
fn a_changed_gemini_is_left_alone() {
    let fx = repaired();
    fs::remove_file(fx.at("wt/GEMINI.md")).unwrap();
    put(&fx.at("wt/GEMINI.md"), "mine\n");
    let found = repair(&fx, "wt", When::SessionStart);
    assert_eq!(
        lines(&fx, &found.start_problems),
        [
            "/wt/GEMINI.md was changed after the tool made it, and is left alone; run `oss-sidecar doctor`."
        ]
    );
    assert_eq!(fx.read("wt/GEMINI.md"), "mine\n");
}

#[test]
fn a_foreign_codex_is_told_and_left_alone() {
    let fx = new_worktree();
    put(&fx.at("wt/.codex/config.toml"), "mine\n");
    let found = repair(&fx, "wt", When::SessionStart);
    assert_eq!(
        lines(&fx, &found.problems),
        [
            "/wt/.codex/ holds content the tool did not write, and Codex loads it; left alone. Run `oss-sidecar doctor`."
        ]
    );
    assert_eq!(fx.read("wt/.codex/config.toml"), "mine\n");
}

#[test]
fn a_replaced_codex_is_told_not_restored() {
    let fx = repaired();
    fs::rename(fx.at("wt/.codex"), fx.at("codex-was")).unwrap();
    put(&fx.at("wt/.codex/config.toml"), "mine\n");
    let found = repair(&fx, "wt", When::AfterTool);
    assert_eq!(
        lines(&fx, &found.problems),
        [
            "/wt/.codex/ is no longer the directory the tool made, and Codex loads it; left alone. Run `oss-sidecar doctor`."
        ]
    );
    assert_eq!(fx.read("wt/.codex/config.toml"), "mine\n");
}

#[test]
fn a_symlinked_codex_is_told() {
    let fx = new_worktree();
    fs::create_dir(fx.at("elsewhere")).unwrap();
    symlink(fx.at("elsewhere"), fx.at("wt/.codex")).unwrap();
    let found = repair(&fx, "wt", When::SessionStart);
    assert_eq!(
        lines(&fx, &found.problems),
        [
            "/wt/.codex/ is not a directory the tool made, and Codex loads what it leads to; left alone."
        ]
    );
    assert!(names(&fx.at("elsewhere")).is_empty());
}

#[test]
fn what_git_shows_is_neither_made_nor_restored() {
    let fx = repaired();
    put(
        &fx.at("wt/.gitignore"),
        "!/GEMINI.md\n!/.codex/config.toml\n",
    );
    fs::remove_file(fx.at("wt/GEMINI.md")).unwrap();
    fs::remove_file(fx.at("wt/.codex/config.toml")).unwrap();
    for when in [When::SessionStart, When::AfterTool] {
        let found = repair(&fx, "wt", when);
        assert!(found.done.is_empty(), "{found:?}");
    }
    assert!(names(&fx.at("wt/.codex")).is_empty());
    assert!(!names(&fx.at("wt")).contains(&"GEMINI.md".to_owned()));
}

#[test]
fn a_tracked_codex_is_left_alone() {
    let fx = new_worktree();
    put(&fx.at("wt/.codex/config.toml"), "theirs\n");
    fx.git(&["-C", "wt", "add", "-f", ".codex/config.toml"]);
    let found = repair(&fx, "wt", When::SessionStart);
    assert!(found.problems.is_empty(), "{found:?}");
    assert_eq!(fx.read("wt/.codex/config.toml"), "theirs\n");
}

#[test]
fn a_made_but_unrecorded_gemini_is_recorded() {
    let fx = repaired();
    edit_item(&fx, "GEMINI.md", |item| item["state"] = json!("pending"));
    let found = repair(&fx, "wt", When::SessionStart);
    assert_eq!(found, Found::default());
    assert_eq!(item(&fx.json(WT_RECORD), "GEMINI.md")["state"], "done");
    // Settled from then on.
    let calls = git_calls(&fx, |git| {
        repair_with(&fx, "wt", When::SessionStart, &fx.at("home"), git);
    });
    assert_eq!(calls, 0);
}

#[test]
fn an_unfinished_codex_is_completed_only_behind_the_deny() {
    let fx = repaired();
    // As a `link` cut off while it wrote the file leaves it.
    edit_item(&fx, ".codex", |item| {
        item["state"] = json!("pending");
        item.as_object_mut().unwrap().remove("sha256");
    });
    put(&fx.at("wt/.codex/config.toml"), "[sandbox_wo");
    put(&fx.at("wt/.codex/rules"), "mine\n");
    let settings = without_deny(&fx);
    for when in [When::SessionStart, When::AfterTool] {
        let found = repair(&fx, "wt", when);
        assert_eq!(
            lines(&fx, &found.problems),
            [
                "/wt/.codex/rules was not written by the tool; `oss-sidecar link` moves it aside.",
                "/wt/.codex/ was left unfinished, and is not completed, since /foo/.claude/settings.local.json lacks Edit(/.codex/**); run `oss-sidecar link`.",
            ]
        );
        assert_eq!(fx.read("wt/.codex/config.toml"), "[sandbox_wo");
    }
    fs::remove_file(fx.at("wt/.codex/rules")).unwrap();
    put(&fx.at(&format!("foo/{SETTINGS}")), settings);
    let found = repair(&fx, "wt", When::AfterTool);
    assert_eq!(
        lines(&fx, &found.done)[1],
        "restored /wt/.codex/config.toml."
    );
    assert_eq!(item(&fx.json(WT_RECORD), ".codex")["state"], "done");
    fx.connected("wt", "foo-local");
}

#[test]
fn a_written_but_unrecorded_config_is_recorded() {
    let fx = repaired();
    edit_item(&fx, ".codex", |item| {
        item["state"] = json!("pending");
        item.as_object_mut().unwrap().remove("sha256");
    });
    let found = repair(&fx, "wt", When::SessionStart);
    assert_eq!(found, Found::default());
    let record = fx.json(WT_RECORD);
    let codex = item(&record, ".codex");
    assert_eq!(codex["state"], "done");
    assert!(codex["ino"].is_number());
}

#[test]
fn drift_is_told_from_the_record_and_the_directory() {
    let fx = repaired();
    let (wt, store) = (fx.at("wt"), fx.at("foo-local"));
    assert!(!repair::codex_drifted(&wt, None));
    assert!(!repair::codex_drifted(&wt, Some(&store)));
    // Written for another sidecar, as by a relink cut off.
    assert!(repair::codex_drifted(&wt, Some(&fx.at("other-local"))));
    put(&fx.at("wt/.codex/extra.toml"), "mine\n");
    assert!(repair::codex_drifted(&wt, None));
    // No record of .codex/, nothing of the tool's to drift.
    assert!(!repair::codex_drifted(&fx.at("home"), None));
}

#[test]
fn a_failure_while_repairing_still_tells_what_was_done() {
    let fx = repaired();
    if fx.as_root() {
        return; // Root writes all the same.
    }
    let mut record = fx.json(WT_RECORD);
    record["items"]
        .as_array_mut()
        .unwrap()
        .retain(|item| item["path"] != "GEMINI.md");
    put(&fx.at(WT_RECORD), record.to_string());
    fs::remove_file(fx.at("wt/GEMINI.md")).unwrap();
    fs::remove_file(fx.at("wt/.codex/config.toml")).unwrap();
    fx.chmod("wt/.codex", 0o555);
    let found = repair(&fx, "wt", When::SessionStart);
    fx.chmod("wt/.codex", 0o755);
    assert_eq!(found.done.len(), 1, "{found:?}");
    assert!(found.done[0].starts_with("created "), "{found:?}");
    let problems = lines(&fx, &found.problems);
    assert_eq!(problems.len(), 1, "{found:?}");
    assert!(
        problems[0].starts_with("the hook could not finish repairing /wt ("),
        "{found:?}"
    );
    assert!(
        problems[0].ends_with("; run `oss-sidecar doctor`."),
        "{found:?}"
    );
}

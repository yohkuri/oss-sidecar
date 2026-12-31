//! `unlink` on a real clone and its sidecar: what it takes away, what it
//! leaves, and how it goes on after it was cut off.

mod support;

use std::fs;
use std::os::unix::fs::symlink;

use oss_sidecar::connection::aside::moved;
use serde_json::json;
use support::fifo;
use support::fresh::{DENY, Fresh, Ran, SETTINGS, before_writing, cut_at, cut_off_everywhere};
use support::linked::{IDENTITY, put};

const BEGIN: &str = "# >>> oss-sidecar: connection files >>>";

impl Fresh {
    fn has_record(&self) -> bool {
        self.exists("foo/.git/oss-sidecar/owned.json")
    }

    /// Stages a file that names the sidecar's path `store`.
    fn leak(&self, store: &str) {
        put(&self.at("foo/leak"), format!("see {store}\n"));
        self.git(&["-C", "foo", "add", "leak"]);
    }

    /// The exit status of the guard on what is staged.
    fn guard(&self) -> Option<i32> {
        self.run("foo", &["guard", "pre-commit"]).0
    }

    /// Commits the connection file at `path`, which is ignored.
    fn commit_item(&self, path: &str) {
        self.git(&["-C", "foo", "add", "-f", path]);
        self.commit("leak");
    }
}

/// Asserts that no record and no mark in the exclude file is left, and that
/// another `unlink` finds nothing to do.
fn over(fx: &Fresh) {
    assert!(!fx.has_record());
    assert!(!fx.exists("foo/.git/worktrees/wt/oss-sidecar/owned.json"));
    let exclude = fx.read("foo/.git/info/exclude");
    assert!(!exclude.contains("oss-sidecar"), "{exclude}");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(messages(&ran, |state| state == "left"), [""; 0]);
}

/// The messages of the findings whose state is `wanted`, in order.
fn messages(ran: &Ran, wanted: impl Fn(&str) -> bool) -> Vec<&str> {
    let lines = ran.lines.iter().filter(|(state, _)| wanted(state));
    let mut messages: Vec<&str> = lines.map(|(_, message)| message.as_str()).collect();
    messages.sort_unstable();
    messages
}

// --- ordinary use -------------------------------------------------------------

#[test]
fn it_takes_away_what_link_made_in_every_worktree() {
    let fx = Fresh::new();
    let exclude = fx.read("foo/.git/info/exclude");
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    fx.worktree("wt");
    fx.worktree("locked");
    fx.git(&["-C", "foo", "worktree", "lock", "../locked"]);
    put(&fx.at("foo/.git/worktrees/.DS_Store"), "");
    assert_eq!(fx.link("wt", &[]).code, Some(0));
    assert!(fx.exists("foo/.git/worktrees/wt/oss-sidecar/owned.json"));

    // From any worktree.
    let ran = fx.unlink("wt", &[]);
    assert_eq!((ran.code, ran.err.as_str()), (Some(0), ""), "{ran:?}");
    for worktree in ["foo", "wt", "locked"] {
        fx.clean(worktree);
    }
    assert_eq!(fx.read("foo/.git/info/exclude"), exclude);
    assert_eq!(fx.config(), "");
    assert!(!fx.has_record());
    assert!(!fx.exists("foo/.git/worktrees/wt/oss-sidecar/owned.json"));
    let again = fx.unlink("foo", &[]);
    assert_eq!((again.code, again.states()), (Some(0), vec!["note"]));
    again.says("note", &[&fx.at("foo"), "not linked"]);
}

#[test]
fn a_worktree_recorded_by_a_relative_path_is_reached() {
    let fx = Fresh::linked();
    let args = [
        "-C",
        "foo",
        "worktree",
        "add",
        "-q",
        "--orphan",
        "--relative-paths",
        "../wt",
    ];
    let mut git = fx.isolated(std::process::Command::new(fx.at("bin/git")));
    assert!(git.args(args).status().unwrap().success());
    fx.link("foo", &[]);
    assert!(fx.exists("wt/GEMINI.md"));
    let ran = fx.unlink("wt", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.clean("wt");
}

#[test]
fn every_key_of_the_tool_goes() {
    let fx = Fresh::new();
    fx.git(&["-C", "foo", "remote", "remove", "origin"]);
    let ran = fx.link("foo-local", &["../foo"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.git(&["-C", "foo", "config", "oss-sidecar.my sidecar.skip", "true"]);
    assert_eq!(fx.config().lines().count(), 3, "{}", fx.config());
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("unset", &["oss-sidecar.my sidecar.skip"]);
    ran.says("unset", &["oss-sidecar.public"]);
    assert_eq!(fx.config(), "");
}

#[test]
fn a_dry_run_tells_what_unlink_does_and_changes_nothing() {
    let fx = Fresh::new();
    assert_eq!(fx.unlink("foo", &["--dry-run"]).code, Some(0));
    assert_eq!(fx.unlink("foo", &[]).code, Some(0));
    // Not even the lock's file, which a dry run does not make either.
    assert!(!fx.exists("foo/.git/oss-sidecar"));
    fx.link("foo-local", &["../foo"]);
    let files = ["foo/.git/info/exclude", "foo/.git/oss-sidecar/owned.json"];
    let snapshot = || {
        let mut all: Vec<String> = files.iter().map(|path| fx.read(path)).collect();
        all.push(fx.read(&format!("foo/{SETTINGS}")));
        all.push(fx.read("foo/.codex/config.toml"));
        all.push(fx.config());
        all
    };
    let before = snapshot();
    let planned = fx.unlink("foo", &["--dry-run"]);
    assert_eq!(planned.code, Some(0), "{planned:?}");
    assert_eq!(snapshot(), before);
    assert!(fx.exists("foo/GEMINI.md"));

    let done = fx.unlink("foo", &[]);
    let would = messages(&planned, |state| state.starts_with("would-"));
    let did = messages(&done, |state| {
        matches!(state, "unset" | "removed" | "dropped")
    });
    assert_eq!(would, did);
}

#[test]
fn a_worktree_removed_with_git_holds_nothing_open() {
    let fx = Fresh::linked_per_worktree();
    assert!(fx.exists(&format!("wt/{SETTINGS}")));
    fx.git(&["-C", "foo", "worktree", "remove", "--force", "../wt"]);
    let planned = fx.per_worktree("foo", &["unlink", "--dry-run"]);
    assert_eq!(planned.code, Some(0), "{planned:?}");
    let ran = fx.per_worktree("foo", &["unlink"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(!fx.has_record());
}

#[test]
fn the_settings_of_a_worktree_that_moved_are_found() {
    let fx = Fresh::linked_per_worktree();
    fx.git(&["-C", "foo", "worktree", "move", "../wt", "../moved"]);
    let ran = fx.per_worktree("foo", &["unlink"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.clean("moved");
}

#[test]
fn the_exclude_file_is_named_where_the_checkout_is_now() {
    let fx = Fresh::linked();
    fs::rename(fx.at("foo"), fx.at("bar")).unwrap();
    let ran = fx.unlink("bar", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let exclude = format!("from {}", fx.at("bar/.git/info/exclude"));
    ran.says("dropped", &["/GEMINI.md", &exclude]);
    fx.clean("bar");
}

// --- what is left ---------------------------------------------------------------

#[test]
fn what_changed_stays_and_a_later_unlink_takes_the_rest() {
    let fx = Fresh::linked();
    put(&fx.at("foo/.codex/config.toml"), "changed = true\n");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("changed", &[".codex/config.toml", "left alone"]);
    assert!(!fx.exists("foo/GEMINI.md"));
    // The deny guards the .codex/ that stays, and the patterns hide both.
    assert_eq!(fx.settings(), json!({"permissions": {"deny": [DENY]}}));
    let mut excluded = fx.excluded();
    excluded.sort();
    assert_eq!(
        excluded,
        ["/.claude/settings.local.json", "/.codex/config.toml"]
    );
    let record = fx.record();
    assert_eq!(record["store"], json!(fx.at("foo-local")));
    assert_eq!(fx.recorded(), [".codex"]);
    // The link is gone, so only unlink goes on.
    assert_eq!(fx.link("foo", &[]).code, Some(2));
    fs::remove_file(fx.at("foo/.codex/config.toml")).unwrap();
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.clean("foo");
    assert!(!fx.has_record());
}

#[test]
fn files_of_others_in_the_codex_keep_it_but_not_the_grant() {
    let fx = Fresh::linked();
    let exclude = fx.read("foo/.git/info/exclude");
    let theirs = exclude.replace(BEGIN, &format!("{BEGIN}\n/notes/"));
    put(&fx.at("foo/.git/info/exclude"), theirs);
    put(&fx.at("foo/.codex/extra"), "x");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("removed", &[".codex/config.toml"]);
    ran.says("kept", &[".codex/", "(extra)"]);
    assert!(!fx.exists("foo/.codex/config.toml"));
    assert_eq!(fx.settings(), json!({"permissions": {"deny": [DENY]}}));
    // The marks stay as long as something does.
    let exclude = fx.read("foo/.git/info/exclude");
    assert!(
        exclude.contains(&format!("{BEGIN}\n/notes/\n")),
        "{exclude}"
    );

    fs::remove_file(fx.at("foo/.codex/extra")).unwrap();
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.clean("foo");
    // The user's line stays, as theirs, without the marks.
    let exclude = fx.read("foo/.git/info/exclude");
    assert!(!exclude.contains("oss-sidecar") && exclude.contains("/notes/\n"));
    assert!(!fx.has_record());
}

#[test]
fn a_pattern_that_hides_a_file_left_behind_is_handed_over() {
    let fx = Fresh::linked();
    let mut settings = fx.settings();
    settings["permissions"]["allow"] = json!(["Bash(ls)"]);
    put(&fx.at(&format!("foo/{SETTINGS}")), settings.to_string());
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says(
        "note",
        &[
            "/.claude/settings.local.json stays in",
            "outside the tool's block",
        ],
    );
    let exclude = fx.read("foo/.git/info/exclude");
    assert!(exclude.contains("/.claude/settings.local.json\n"));
    assert!(!exclude.contains("oss-sidecar"));
    assert_eq!(fx.git(&["-C", "foo", "status", "--porcelain"]), "");
    assert!(!fx.has_record());
}

#[test]
fn a_config_that_leads_to_the_sidecar_stays_hidden_beside_the_projects_files() {
    let fx = Fresh::new();
    fx.worktree("wt");
    put(&fx.at("foo/.codex/skills/a"), "theirs\n");
    fx.git(&["-C", "foo", "add", ".codex"]);
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    // Made by hand: unlink leaves it, and the guard no longer stops it.
    let config = fx.codex(&fx.at("foo-local")) + "# mine\n";
    put(&fx.at("foo/.codex/config.toml"), config);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("left", &["foo/.codex/config.toml", "do not add it to Git"]);
    ran.says("note", &["/.codex/config.toml stays in"]);
    assert_eq!(fx.untracked("foo"), "");
    assert!(!fx.has_record());
}

#[test]
fn a_config_that_git_tracks_is_told_while_it_holds_the_sidecars_path() {
    // Added by hand beside the project's files, or the project's own.
    for own in [false, true] {
        let fx = Fresh::new();
        let config = "foo/.codex/config.toml";
        put(&fx.at("foo/.codex/skills/a"), "theirs\n");
        if own {
            put(&fx.at(config), "model = 'x'\n");
        }
        fx.git(&["-C", "foo", "add", ".codex"]);
        fx.commit("theirs");
        assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
        put(&fx.at(config), fx.codex(&fx.at("foo-local")) + "# mine\n");
        if !own {
            // Staged, where the guard is what stops it.
            fx.git(&["-C", "foo", "add", ".codex"]);
            let ran = fx.unlink("foo", &[]);
            assert_eq!(ran.code, Some(1), "{ran:?}");
            ran.says("tracked", &[&fx.at(config), "the index or HEAD holds"]);
            ran.says("kept", &["nothing was changed"]);
            fx.git(&["-C", "foo", "rm", "-q", "--cached", ".codex/config.toml"]);
            fx.git(&["-C", "foo", "add", "-N", ".codex/config.toml"]);
        }
        let ran = fx.unlink("foo", &[]);
        assert_eq!(ran.code, Some(0), "{ran:?}");
        ran.says("left", &[&fx.at(config), "before you commit it"]);
        assert!(!fx.read("foo/.git/info/exclude").contains(".codex"));
    }
}

/// Linked where the project tracks a `GEMINI.md` of its own, which is gone from
/// the checkout.
fn tracked_gemini() -> Fresh {
    let fx = Fresh::new();
    put(&fx.at("foo/GEMINI.md"), "theirs\n");
    fx.commit_item("GEMINI.md");
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    fx
}

#[test]
fn a_symlink_in_place_of_the_projects_file_is_told() {
    let fx = tracked_gemini();
    symlink(fx.at("foo-local/config.md"), fx.at("foo/GEMINI.md")).unwrap();
    let ran = fx.unlink("foo", &[]);
    ran.says("left", &["GEMINI.md", "before you commit it"]);
}

#[test]
fn a_symlink_that_says_the_sidecars_path_is_told_wherever_it_ends() {
    let fx = tracked_gemini();
    let config = fx.at("foo-local/config.md");
    fs::rename(&config, fx.at("rules.md")).unwrap();
    symlink(fx.at("rules.md"), &config).unwrap();
    symlink(&config, fx.at("foo/GEMINI.md")).unwrap();
    let ran = fx.unlink("foo", &[]);
    ran.says("left", &["GEMINI.md", "before you commit it"]);
}

#[test]
fn a_copy_in_place_of_the_projects_file_is_told_as_one() {
    let fx = tracked_gemini();
    fs::copy(fx.at("foo-local/config.md"), fx.at("foo/GEMINI.md")).unwrap();
    let ran = fx.unlink("foo", &[]);
    ran.says("left", &["GEMINI.md", "a copy of its config.md"]);
}

#[test]
fn a_copy_of_a_private_file_in_the_checkout_stays_hidden() {
    let fx = Fresh::new();
    let (config, gemini) = (fx.at("foo-local/config.md"), fx.at("foo/GEMINI.md"));
    fx.stage(".gitignore", "/CLAUDE.local.md\n");
    fx.commit("a");
    fs::rename(&config, fx.at("foo/CLAUDE.local.md")).unwrap();
    symlink("../foo/CLAUDE.local.md", &config).unwrap();
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    fs::remove_file(&gemini).unwrap();
    // As a hard link, too, it is not the file that config.md leads to.
    fs::hard_link(fx.at("foo/CLAUDE.local.md"), &gemini).unwrap();
    let ran = fx.unlink("foo", &["--dry-run"]);
    ran.says("left", &["GEMINI.md", "do not add it to Git"]);
    fs::remove_file(&gemini).unwrap();
    fs::copy(&config, &gemini).unwrap();
    let ran = fx.unlink("foo", &[]);
    ran.says("left", &["GEMINI.md", "do not add it to Git"]);
    assert_eq!(fx.untracked("foo"), "");
}

#[test]
fn the_projects_file_is_no_copy_in_a_checkout_without_a_remote() {
    let fx = Fresh::new();
    fx.git(&["-C", "foo", "remote", "remove", "origin"]);
    let config = fx.at("foo-local/config.md");
    fx.stage("AGENTS.md", "theirs\n");
    fx.stage("GEMINI.md", "theirs\n");
    fx.commit("a");
    fs::remove_file(&config).unwrap();
    symlink("../foo/AGENTS.md", &config).unwrap();
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    let ran = fx.unlink("foo", &[]);
    assert!(
        !ran.lines.iter().any(|(state, _)| state == "left"),
        "{ran:?}"
    );
}

#[test]
fn a_copy_that_git_holds_in_the_projects_file_stops_it() {
    let fx = tracked_gemini();
    let gemini = fx.at("foo/GEMINI.md");
    fx.stage("GEMINI.md", fx.read("foo-local/config.md"));
    put(&gemini, "theirs\n");
    let (config, record) = (fx.config(), fx.record());
    let stops = || {
        let ran = fx.unlink("foo", &[]);
        assert_eq!(ran.code, Some(1), "{ran:?}");
        ran.says("tracked", &[&gemini, "a copy of its config.md"]);
        ran.says("kept", &["nothing was changed"]);
        assert_eq!((fx.config(), fx.record()), (config.clone(), record.clone()));
    };
    stops();
    assert_eq!(fx.guard(), Some(1));
    // At HEAD alone.
    fx.commit("copy");
    fx.stage("GEMINI.md", "theirs\n");
    stops();
    fx.commit("theirs");
    assert_eq!(fx.unlink("foo", &[]).code, Some(0));
    assert!(!fx.has_record());
}

#[test]
fn a_copy_that_git_holds_in_another_items_place_stops_it() {
    for item in [".codex/config.toml", SETTINGS] {
        let fx = Fresh::linked();
        fx.stage(item, fx.read("foo-local/config.md"));
        let ran = fx.unlink("foo", &[]);
        assert_eq!(ran.code, Some(1), "{ran:?}");
        ran.says("tracked", &[item, "a copy of its config.md"]);
        ran.says("kept", &["nothing was changed"]);
    }
}

#[test]
fn a_config_that_is_a_fifo_is_not_waited_for() {
    let fx = Fresh::linked();
    let (config, gemini) = (fx.at("foo-local/config.md"), fx.at("foo/GEMINI.md"));
    for path in [&config, &gemini] {
        fs::remove_file(path).unwrap();
    }
    fifo(&config);
    put(&gemini, "mine\n");
    // With something of the user's, so that the file stays.
    let mut settings = fx.settings();
    settings["model"] = json!("x");
    put(&fx.at(&format!("foo/{SETTINGS}")), settings.to_string());
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
}

#[test]
fn what_someone_puts_back_during_it_is_told_and_stays_hidden() {
    let fx = Fresh::linked();
    let (config, gemini) = (fx.at("foo-local/config.md"), fx.at("foo/GEMINI.md"));
    let back = format!("ln -s '{config}' '{gemini}'");
    let ran = fx.unlink_with("foo", &before_writing(".codex/config.toml", &back));
    ran.says("removed", &["GEMINI.md"]);
    ran.says("left", &["GEMINI.md", "do not add it to Git"]);
    assert_eq!(fx.untracked("foo"), "");
}

#[test]
fn a_pattern_that_git_said_nothing_of_goes_with_a_later_unlink() {
    let fx = Fresh::linked();
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    put(&fx.at("foo/GEMINI.md"), "mine\n");
    // Only the last look at what is left asks for that alone.
    let fails = "case \"$*\" in *'ls-files -z'*')GEMINI.md') echo no >&2; exit 128;; esac";
    let ran = fx.unlink_with("foo", fails);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert_eq!(fx.excluded(), ["/GEMINI.md"]);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(!fx.read("foo/.git/info/exclude").contains("GEMINI.md"));
    assert!(!fx.has_record());
}

#[test]
fn settings_that_the_project_tracks_need_not_be_json() {
    let fx = Fresh::linked();
    put(&fx.at(&format!("foo/{SETTINGS}")), "// theirs\n{}\n");
    fx.commit_item(SETTINGS);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(!fx.has_record());
}

/// The record lets go of an item on the branch that is checked out, and not
/// all of the clone's branches need to be as clean.
#[test]
fn a_leak_that_no_record_lists_any_more_stops_it_before_any_change() {
    for (leaked, record) in [(".codex/config.toml", ".codex"), ("GEMINI.md", "GEMINI.md")] {
        let fx = Fresh::linked();
        put(&fx.at("foo/a"), "a\n");
        fx.git(&["-C", "foo", "add", "a"]);
        fx.commit("a");
        fx.git(&["-C", "foo", "branch", "clean"]);
        fx.git(&["-C", "foo", "checkout", "-q", "-b", "leak"]);
        fx.git(&["-C", "foo", "add", "-f", leaked]);
        fx.commit("leak");
        fx.git(&["-C", "foo", "checkout", "-q", "main"]);
        fx.git(&[
            "-C",
            "foo",
            "rm",
            "-q",
            "--cached",
            "--ignore-unmatch",
            leaked,
        ]);
        put(&fx.at(&format!("foo/{leaked}")), "theirs\n");
        fx.git(&["-C", "foo", "add", "-f", leaked]);
        fx.commit("theirs");
        assert_eq!(fx.link("foo", &[]).code, Some(0));
        assert!(!fx.recorded().contains(&record.to_owned()));

        fx.git(&["-C", "foo", "checkout", "-q", "leak"]);
        let before = fx.read("foo/.git/config");
        let exclude = fx.read("foo/.git/info/exclude");
        for args in [&["--dry-run"][..], &[]] {
            let ran = fx.unlink("foo", args);
            assert_eq!(ran.code, Some(1), "{ran:?}");
            ran.says("tracked", &[&fx.at(&format!("foo/{leaked}"))]);
            ran.says("kept", &["the guard still checks the clone"]);
        }
        assert_eq!(fx.read("foo/.git/config"), before);
        assert_eq!(fx.read("foo/.git/info/exclude"), exclude);

        fx.git(&["-C", "foo", "checkout", "-q", "clean"]);
        assert_eq!(fx.unlink("foo", &[]).code, Some(0));
        assert!(!fx.has_record());
    }
}

#[test]
fn a_leak_beside_what_the_records_list_stops_it_too() {
    // A copy of the tool's file, where the record let go of the `.codex/`.
    let fx = Fresh::linked();
    let copy = "foo/.codex/config.toml.bak";
    let config = fx.read("foo/.codex/config.toml");
    put(&fx.at("foo/.codex/config.toml"), "model = 'x'\n");
    fx.git(&["-C", "foo", "add", "-f", ".codex"]);
    assert_eq!(fx.link("foo", &[]).code, Some(0));
    put(&fx.at(copy), config);
    fx.git(&["-C", "foo", "add", "-f", ".codex"]);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("tracked", &[&fx.at(copy)]);

    // The settings, copied to a worktree where no record lists them.
    let fx = Fresh::new();
    fx.worktree("wt");
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    let copy = fx.at(&format!("wt/{SETTINGS}"));
    put(&copy, fx.read(&format!("foo/{SETTINGS}")));
    fx.git(&["-C", "wt", "add", "-f", SETTINGS]);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("tracked", &[&copy]);
    ran.says("kept", &["nothing was changed"]);
    fx.git(&["-C", "wt", "rm", "-q", "--cached", SETTINGS]);
    assert_eq!(fx.unlink("foo", &[]).code, Some(0));
}

#[test]
fn a_draft_in_a_codex_left_behind_needs_no_pattern() {
    let fx = Fresh::new();
    fx.worktree("wt");
    put(&fx.at("foo/.codex/skills/a"), "draft\n");
    fx.link("foo-local", &["../foo"]);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("left", &[&fx.at("foo/.codex/"), "not the tool's"]);
    assert!(!fx.read("foo/.git/info/exclude").contains(".codex"));
}

#[test]
fn a_line_that_is_gone_already_is_not_handed_over() {
    let fx = Fresh::linked();
    let exclude = fx.read("foo/.git/info/exclude");
    put(
        &fx.at("foo/.git/info/exclude"),
        exclude.replace("/GEMINI.md\n", ""),
    );
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    put(&fx.at("foo/GEMINI.md"), "mine\n");
    let ran = fx.unlink("foo", &[]);
    let told = ran
        .lines
        .iter()
        .any(|(_, message)| message.contains("stays in"));
    assert!(!told, "{ran:?}");
}

#[test]
fn what_the_project_tracks_leaves_no_block_behind() {
    let fx = Fresh::new();
    put(&fx.at("foo/GEMINI.md"), "project rules\n");
    fx.git(&["-C", "foo", "add", "GEMINI.md"]);
    fx.commit("track");
    fx.link("foo-local", &["../foo"]);
    assert!(!fx.excluded().contains(&"/GEMINI.md".to_owned()));
    let ran = fx.unlink("foo", &[]);
    assert!(!ran.states().contains(&"left"), "{ran:?}");
    assert!(!fx.read("foo/.git/info/exclude").contains("oss-sidecar"));
}

#[test]
fn items_of_others_are_left_alone() {
    let fx = Fresh::new();
    put(&fx.at("foo/.git/info/exclude"), "/GEMINI.md\n/.codex/\n");
    put(&fx.at("foo/GEMINI.md"), "mine\n");
    put(&fx.at("foo/.codex/config.toml"), "model = 'x'\n");
    let ran = fx.link("foo-local", &["../foo"]);
    assert_eq!(ran.states().iter().filter(|s| **s == "foreign").count(), 2);
    let ran = fx.unlink("foo", &[]);
    ran.says("left", &["GEMINI.md", "not the tool's"]);
    assert_eq!(fx.read("foo/GEMINI.md"), "mine\n");
    assert_eq!(fx.read("foo/.codex/config.toml"), "model = 'x'\n");
    assert!(fx.read("foo/.git/info/exclude").contains("/GEMINI.md"));
}

#[test]
fn what_is_as_the_tool_makes_it_but_was_not_made_by_it_stays() {
    let fx = Fresh::new();
    put(&fx.at("foo/.git/info/exclude"), "/GEMINI.md\n");
    symlink(fx.at("foo-local/config.md"), fx.at("foo/GEMINI.md")).unwrap();
    assert!(fx.link("foo-local", &["../foo"]).states().contains(&"used"));
    fx.unlink("foo", &[]);
    assert!(fs::read_link(fx.at("foo/GEMINI.md")).is_ok());

    // So too where the user pointed it at the sidecar's new place.
    let fx = Fresh::linked();
    let store = fx.move_sidecar("elsewhere");
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    symlink(format!("{store}/config.md"), fx.at("foo/GEMINI.md")).unwrap();
    assert!(fx.link("elsewhere", &["../foo"]).states().contains(&"used"));
    let ran = fx.unlink("foo", &[]);
    assert!(!ran.states().contains(&"changed"), "{ran:?}");
    assert!(fs::read_link(fx.at("foo/GEMINI.md")).is_ok());
}

#[test]
fn settings_entries_that_were_there_before_stay() {
    let fx = Fresh::new();
    let theirs = json!({
        "permissions": {"allow": ["Bash(ls)"], "additionalDirectories": [fx.at("foo-local")]},
        "model": "x",
    });
    put(&fx.at(&format!("foo/{SETTINGS}")), theirs.to_string());
    fx.link("foo-local", &["../foo"]);
    assert_eq!(fx.settings()["permissions"]["deny"], json!([DENY]));
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("left", &[SETTINGS, "it leads to the sidecar"]);
    assert_eq!(fx.settings(), theirs);
}

#[test]
fn each_worktrees_deny_stays_with_its_own_codex() {
    let fx = Fresh::linked_per_worktree();
    put(&fx.at("foo/.codex/config.toml"), "changed = 1\n");
    assert_eq!(fx.per_worktree("foo", &["unlink"]).code, Some(1));
    fx.clean("wt");
    assert_eq!(fx.settings(), json!({"permissions": {"deny": [DENY]}}));
}

#[test]
fn what_the_project_took_over_is_let_go() {
    let fx = Fresh::linked();
    fx.take_over("foo");
    let status = fx.git(&["-C", "foo", "status", "--porcelain"]);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(fx.read("foo/GEMINI.md"), "# theirs\n");
    assert_eq!(fx.read("foo/.codex/config.toml"), "# theirs\n");
    // Nor does the deny stay for it.
    assert!(!fx.exists("foo/.claude"));
    assert!(!fx.has_record());
    assert!(!fx.read("foo/.git/info/exclude").contains("oss-sidecar"));
    assert_eq!(fx.git(&["-C", "foo", "status", "--porcelain"]), status);
}

#[test]
fn beside_files_of_the_projects_the_tools_config_goes() {
    let fx = Fresh::linked();
    put(&fx.at("foo/.codex/skills/x/SKILL.md"), "theirs\n");
    fx.git(&["-C", "foo", "add", "-f", ".codex/skills"]);
    let planned = fx.unlink("foo", &["--dry-run"]);
    planned.says("would-remove", &[".codex/config.toml"]);
    assert!(!planned.states().contains(&"left"), "{planned:?}");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("removed", &[".codex/config.toml"]);
    assert_eq!(support::names(&fx.at("foo/.codex")), ["skills"]);
    assert!(!fx.exists("foo/.claude") && !fx.has_record());
}

#[test]
fn a_copy_of_the_tools_codex_goes() {
    let fx = Fresh::linked();
    let config = fx.read("foo/.codex/config.toml");
    fs::rename(fx.at("foo/.codex"), fx.at("codex")).unwrap();
    put(&fx.at("foo/.codex/config.toml"), config);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.clean("foo");
}

#[test]
fn where_git_holds_the_sidecars_path_the_record_and_the_guard_stay() {
    for path in ["GEMINI.md", ".codex/config.toml", SETTINGS] {
        let fx = Fresh::linked();
        fx.commit_item(path);
        // What is in the worktree by now does not say.
        fs::remove_file(fx.at(&format!("foo/{path}"))).unwrap();
        for content in [None, Some("{}\n")] {
            if let Some(content) = content {
                put(&fx.at(&format!("foo/{path}")), content);
            }
            let ran = fx.unlink("foo", &[]);
            assert_eq!(ran.code, Some(1), "{path}: {ran:?}");
            ran.says("tracked", &[path, "git rm --cached"]);
            ran.says("kept", &["then unlink again"]);
            assert!(fx.has_record(), "{path}");
        }
        fx.leak(&fx.at("foo-local"));
        assert_eq!(fx.guard(), Some(1), "{path}");
        fx.git(&["-C", "foo", "reset", "-q", "leak"]);

        // As it says, out of the commit itself.
        fx.git(&["-C", "foo", "rm", "-q", "--cached", path]);
        let amend = ["commit", "-q", "--amend", "--allow-empty", "-m", "none"];
        fx.git(&[&IDENTITY[..], &["-C", "foo"], &amend].concat());
        fs::remove_file(fx.at(&format!("foo/{path}"))).unwrap();
        let ran = fx.unlink("foo", &[]);
        assert_eq!(ran.code, Some(0), "{path}: {ran:?}");
        assert!(!fx.has_record(), "{path}");
    }
}

#[test]
fn settings_of_the_projects_without_the_sidecars_path_are_let_go() {
    for theirs in [json!({"permissions": {"deny": [DENY]}}), json!({})] {
        let fx = Fresh::linked();
        put(&fx.at(&format!("foo/{SETTINGS}")), theirs.to_string());
        fx.commit_item(SETTINGS);
        let ran = fx.unlink("foo", &[]);
        assert_eq!(ran.code, Some(0), "{ran:?}");
        assert_eq!(fx.settings(), theirs);
        assert!(!fx.has_record());
    }

    // But not where the worktree has the path in place of those.
    let fx = Fresh::linked();
    let path = fx.at(&format!("foo/{SETTINGS}"));
    let store = fx.at("foo-local");
    let mut mixed = fx.settings();
    put(&path, "{}\n");
    fx.commit_item(SETTINGS);
    // Entries of the user's among them, of which one has the path, too.
    let rules = [json!("Bash(mine)"), json!(format!("Read({store}/**)"))];
    mixed["permissions"]["allow"] = json!(rules);
    for directories in [json!([store]), json!([])] {
        mixed["permissions"]["additionalDirectories"] = directories;
        put(&path, mixed.to_string());
        let ran = fx.unlink("foo", &[]);
        assert_eq!(ran.code, Some(1), "{ran:?}");
        ran.says("kept", &[SETTINGS, "leave your own entries"]);
        assert_eq!(fx.settings(), mixed);
        assert!(fx.has_record());
    }
    mixed["permissions"]["allow"] = json!(["Bash(mine)"]);
    put(&path, mixed.to_string());
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(fx.settings(), mixed);
}

#[test]
fn what_leads_to_the_sidecar_and_stays_is_told() {
    let fx = Fresh::new();
    let config = fx.codex(&fx.at("foo-local")) + "# mine\n";
    put(&fx.at("foo/.codex/config.toml"), &config);
    put(&fx.at("foo/.codex/.DS_Store"), "");
    symlink("../foo-local/config.md", fx.at("foo/GEMINI.md")).unwrap();
    fx.link("foo-local", &["../foo"]);
    let ran = fx.unlink("foo", &[]);
    let told = "do not add it to Git";
    ran.says("left", &[".codex/: ", told]);
    ran.says("left", &["GEMINI.md: ", told]);
    assert_eq!(fx.untracked("foo"), ".codex/.DS_Store");
    assert_eq!(fx.read("foo/.codex/config.toml"), config);

    // Also beside files of the project's.
    fx.git(&["-C", "foo", "add", "-f", ".codex/.DS_Store"]);
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(1));
    fx.unlink("foo", &[])
        .says("left", &[".codex/config.toml: ", told]);
}

/// Git, asked to add everything once the guard is gone, must not take these.
#[test]
fn what_leads_to_the_sidecar_stays_hidden_however_it_does() {
    let store = |fx: &Fresh| fx.at("foo-local");
    let made: [&dyn Fn(&Fresh); 4] = [
        &|fx| symlink(store(fx) + "/config.md", fx.at("foo/GEMINI.md")).unwrap(),
        &|fx| symlink("../foo-local/config.md", fx.at("foo/GEMINI.md")).unwrap(),
        &|fx| {
            put(
                &fx.at("foo/GEMINI.md"),
                format!("@{}/config.md\n", store(fx)),
            )
        },
        &|fx| {
            fs::create_dir(fx.at("foo/.codex")).unwrap();
            symlink(store(fx) + "/x.toml", fx.at("foo/.codex/config.toml")).unwrap();
        },
    ];
    for (n, make) in made.iter().enumerate() {
        for gone in [false, true] {
            let fx = Fresh::new();
            put(&fx.at("foo-local/x.toml"), "");
            make(&fx);
            fx.link("foo-local", &["../foo"]);
            if gone {
                fs::rename(store(&fx), fx.at("away")).unwrap();
            }
            let ran = fx.unlink("foo", &[]);
            assert_eq!(ran.code, Some(0), "{n} {gone}: {ran:?}");
            ran.says("left", &["do not add it to Git"]);
            assert_eq!(fx.untracked("foo"), "", "{n} {gone}");
        }
    }
}

#[test]
fn a_sidecar_from_before_a_move_that_git_holds_keeps_the_record_too() {
    let fx = Fresh::linked();
    fx.commit_item("GEMINI.md");
    fx.move_sidecar("elsewhere");
    fx.link("elsewhere", &["../foo"]);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("tracked", &["GEMINI.md"]);
    assert_eq!(fx.recorded(), [".codex", "GEMINI.md"]);
}

#[test]
fn what_no_record_lists_is_named_for_the_user() {
    let fx = Fresh::linked();
    // As the error of a broken record says.
    put(&fx.at("foo/.git/oss-sidecar/owned.json"), "{");
    let ran = fx.link("foo", &[]);
    for left in ["GEMINI.md", ".codex/", SETTINGS] {
        assert!(ran.err.contains(left), "{left}: {}", ran.err);
    }
    fs::remove_file(fx.at("foo/.git/oss-sidecar/owned.json")).unwrap();
    let excluded = fx.excluded();
    // Also after a link, whose record does not say what was there before.
    for relink in [false, true] {
        if relink {
            assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
        }
        // The link still says what each item leads to.
        let ran = fx.unlink("foo", &[]);
        assert_eq!(ran.code, Some(0), "{ran:?}");
        for left in ["GEMINI.md", ".codex/", SETTINGS] {
            ran.says("left", &[left, "it leads to the sidecar"]);
        }
        ran.says("left", &["info/exclude", SETTINGS, "no record"]);
        assert!(!fx.has_record());
        // Without it, nothing does.
        let ran = fx.unlink("foo", &[]);
        assert_eq!(ran.code, Some(0), "{ran:?}");
        assert_eq!(ran.states(), ["left"]);
        ran.says("left", &["info/exclude", SETTINGS, "no record"]);
        assert_eq!(fx.excluded(), excluded);
    }
}

#[test]
fn what_a_lost_record_cannot_tell_of_stays_hidden() {
    // In a main worktree that is not known from the one it runs in.
    let fx = Fresh::separate_git_dir();
    fx.worktree("wt");
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    fs::remove_file(fx.at("meta/oss-sidecar/owned.json")).unwrap();
    let unlinked = |worktree: &str, fx: &Fresh| {
        let ran = fx.unlink(worktree, &[]);
        assert_eq!(ran.code, Some(0), "{ran:?}");
        ran.says("unset", &["oss-sidecar.store"]);
        ran.says("left", &["info/exclude", "no record"]);
    };
    unlinked("wt", &fx);
    assert!(fx.exists("foo/GEMINI.md"));
    assert_eq!(fx.untracked("foo"), "");

    let fx = Fresh::linked();
    if fx.as_root() {
        return; // Root writes and reads it all the same.
    }
    // What could not follow a sidecar that moved.
    let old = fx.at("foo-local/config.md");
    let store = fx.move_sidecar("elsewhere");
    fx.chmod("foo", 0o555);
    fx.link("elsewhere", &["../foo"]);
    fx.chmod("foo", 0o755);
    fs::remove_file(fx.at("foo/.git/oss-sidecar/owned.json")).unwrap();
    let linked = fx.git(&["-C", "foo", "config", "oss-sidecar.store"]);
    assert_eq!(linked.trim(), store);
    unlinked("foo", &fx);
    let left = fs::read_link(fx.at("foo/GEMINI.md")).unwrap();
    assert_eq!(left.to_str(), Some(old.as_str()));
    assert_eq!(fx.untracked("foo"), "");

    // What cannot be read.
    let fx = Fresh::linked();
    fs::remove_file(fx.at("foo/.git/oss-sidecar/owned.json")).unwrap();
    fx.chmod("foo/.codex/config.toml", 0);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    ran.says("error", &[".codex/"]);
    fx.chmod("foo/.codex/config.toml", 0o600);
    assert_eq!(fx.untracked("foo"), "");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("left", &["info/exclude", "no record"]);
    assert_eq!(fx.untracked("foo"), "");

    // Nothing is written then, so it need not be possible.
    let fx = Fresh::linked();
    let exclude = fx.read("foo/.git/info/exclude");
    let lines = exclude.lines().filter(|line| !line.starts_with('/'));
    let theirs = lines.collect::<Vec<_>>().join("\n") + "\n";
    let theirs = theirs.replace(BEGIN, &format!("{BEGIN}\n/notes/"));
    put(&fx.at("foo/.git/info/exclude"), &theirs);
    fs::remove_file(fx.at("foo/.git/oss-sidecar/owned.json")).unwrap();
    fx.chmod("foo/.git/info", 0o555);
    unlinked("foo", &fx);
    fx.chmod("foo/.git/info", 0o755);
    assert_eq!(fx.read("foo/.git/info/exclude"), theirs);
}

#[test]
fn a_pattern_that_comes_back_after_unlink_took_it_is_not_the_tools() {
    let fx = Fresh::separate_git_dir();
    if fx.as_root() {
        return; // Root writes it all the same.
    }
    fx.worktree("wt");
    // The main worktree is not known from this one.
    fx.link("foo-local", &["../wt"])
        .says("created", &["wt/GEMINI.md"]);
    let exclude = fx.read("meta/info/exclude");
    // Only the GEMINI.md cannot go.
    fs::remove_dir_all(fx.at("wt/.codex")).unwrap();
    fx.chmod("wt", 0o555);
    assert_eq!(fx.unlink("wt", &[]).code, Some(2));
    fx.chmod("wt", 0o755);
    let record = fx.json("meta/oss-sidecar/owned.json");
    assert_eq!(record["exclude"], json!(["/GEMINI.md"]));
    put(&fx.at("meta/info/exclude"), &exclude);
    let config = fx.codex(&fx.at("foo-local"));
    put(&fx.at("foo/.codex/config.toml"), config);
    assert_eq!(fx.unlink("wt", &[]).code, Some(0));
    assert_eq!(fx.untracked("foo"), "");
}

#[test]
fn a_block_that_comes_back_after_its_marks_went_is_not_the_tools() {
    let fx = Fresh::separate_git_dir();
    if fx.as_root() {
        return; // Root writes it all the same.
    }
    fx.worktree("wt");
    // The main worktree is not known from this one.
    fx.link("foo-local", &["../wt"]);
    let exclude = fx.read("meta/info/exclude");
    // Only the GEMINI.md cannot go, and its line is gone before.
    put(
        &fx.at("meta/info/exclude"),
        exclude.replace("/GEMINI.md\n", ""),
    );
    fs::remove_dir_all(fx.at("wt/.codex")).unwrap();
    fx.chmod("wt", 0o555);
    assert_eq!(fx.unlink("wt", &[]).code, Some(2));
    fx.chmod("wt", 0o755);
    assert!(!fx.read("meta/info/exclude").contains(BEGIN));
    put(&fx.at("meta/info/exclude"), &exclude);
    symlink(fx.at("foo-local/config.md"), fx.at("foo/GEMINI.md")).unwrap();
    assert_eq!(fx.unlink("wt", &[]).code, Some(0));
    assert_eq!(fx.untracked("foo"), "");
}

#[test]
fn a_block_that_comes_back_during_a_link_is_not_the_tools() {
    let fx = Fresh::linked();
    let exclude = fx.at("foo/.git/info/exclude");
    fs::remove_file(fx.at("foo/.git/oss-sidecar/owned.json")).unwrap();
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    // One of the user's beside the project's, which link asks Git about
    // between reading the file and adding to it.
    put(&fx.at("foo/.codex/rules"), "theirs\n");
    fx.git(&["-C", "foo", "add", ".codex/rules"]);
    put(&fx.at("foo/.codex/config.toml"), "theirs = true\n");
    fs::rename(&exclude, fx.at("away")).unwrap();
    let back = format!("cp {} {exclude}", fx.at("away"));
    let back = before_writing(".codex/config.toml", &back);
    fx.link_with("foo-local", &["../foo"], &back);
    assert_eq!(fx.record()["exclude"], json!([]));
}

#[test]
fn a_pattern_added_after_the_record_was_lost_goes() {
    let fx = Fresh::new();
    put(&fx.at("foo/GEMINI.md"), "mine\n");
    fx.link("foo-local", &["../foo"]);
    let before = fx.excluded();
    assert!(!before.contains(&"/GEMINI.md".to_owned()));
    fs::remove_file(fx.at("foo/.git/oss-sidecar/owned.json")).unwrap();
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    assert!(fx.excluded().contains(&"/GEMINI.md".to_owned()));
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    put(&fx.at("foo/GEMINI.md"), "draft\n");
    let ran = fx.unlink("foo", &[]);
    // Git would overwrite, as on a pull, a draft that it ignores.
    assert_eq!(fx.untracked("foo"), "GEMINI.md");
    let exclude = fx.read("foo/.git/info/exclude");
    for pattern in &before {
        assert!(exclude.lines().any(|line| line == pattern), "{exclude}");
        ran.says("note", &[pattern, "stays in"]);
    }
    assert!(!exclude.contains("oss-sidecar"), "{exclude}");
    // Nor is the draft named for removal.
    let told = |(_, line): &(String, String)| line.contains("for you to remove");
    assert!(!ran.lines.iter().any(told), "{ran:?}");
}

#[test]
fn a_dry_run_knows_the_sidecar_that_only_the_link_names() {
    let fx = Fresh::linked();
    put(&fx.at("foo/.codex/rules"), "theirs\n");
    fx.git(&["-C", "foo", "add", ".codex/rules"]);
    fx.commit("track");
    // As a link that was cut off before it recorded the new place.
    let store = fx.move_sidecar("elsewhere");
    fx.git(&["-C", "foo", "config", "oss-sidecar.store", &store]);
    put(&fx.at("foo/.codex/config.toml"), format!("# {store}\n"));
    for args in [&["--dry-run"][..], &[]] {
        let ran = fx.unlink("foo", args);
        assert_eq!(ran.code, Some(1), "{ran:?}");
        ran.says("kept", &[".codex/config.toml", "it leads to the sidecar"]);
    }
    // What guards and hides it stays.
    assert_eq!(fx.settings()["permissions"]["deny"], json!([DENY]));
    assert_eq!(fx.untracked("foo"), "");
}

#[test]
fn a_leak_stops_it_also_where_the_record_is_gone() {
    let fx = Fresh::linked();
    fx.git(&["-C", "foo", "add", "-f", "GEMINI.md"]);
    fs::remove_file(fx.at("foo/.git/oss-sidecar/owned.json")).unwrap();
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("tracked", &["GEMINI.md"]);
    assert_eq!(fx.guard(), Some(1));
}

#[test]
fn a_checkout_whose_git_directory_is_elsewhere_is_linked_and_unlinked() {
    let fx = Fresh::new();
    fs::create_dir(fx.at("apart")).unwrap();
    fs::rename(fx.at("foo/.git"), fx.at("apart/.git")).unwrap();
    put(
        &fx.at("foo/.git"),
        format!("gitdir: {}\n", fx.at("apart/.git")),
    );
    let root = fx.at("foo");
    fx.git(&["-C", "foo", "config", "core.worktree", &root]);
    let ran = fx.link("foo-local", &["../foo"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.connected("foo", "foo-local");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.clean("foo");
}

#[test]
fn what_someone_put_in_an_items_place_is_let_go() {
    let fx = Fresh::linked();
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    put(&fx.at("foo/GEMINI.md"), "mine\n");
    fs::rename(fx.at("foo/.codex"), fx.at("codex")).unwrap();
    put(&fx.at("foo/.codex/config.toml"), "model = 'x'\n");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("left", &["GEMINI.md", "not the tool's"]);
    ran.says("left", &[".codex/", "not the tool's"]);
    // Git, which would overwrite them unasked while it ignored them, shows them.
    assert_eq!(fx.untracked("foo").lines().count(), 2);
    assert_eq!(fx.read("foo/GEMINI.md"), "mine\n");
    assert!(!fx.exists("foo/.claude") && !fx.has_record());
}

#[test]
fn what_git_no_longer_ignores_goes_too() {
    let fx = Fresh::linked();
    let shown = format!("/.gitignore\n!/GEMINI.md\n!/.codex/config.toml\n!/{SETTINGS}\n");
    put(&fx.at("foo/.gitignore"), shown);
    let untracked = fx.untracked("foo");
    assert_eq!(untracked.lines().count(), 3, "{untracked}");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.clean("foo");
    assert!(!fx.has_record());
}

#[test]
fn only_what_is_still_moved_aside_is_told() {
    let fx = Fresh::linked();
    for name in ["a", "b"] {
        put(&fx.at(&format!("foo/.codex/{name}")), "x");
    }
    fx.link("foo", &[]);
    // Where the sidecar is by then.
    let store = fx.move_sidecar("elsewhere");
    fx.link("elsewhere", &["../foo"]);
    let [gone, there] = &moved(&store).unwrap()[..] else {
        panic!("not both are there");
    };
    fs::remove_file(gone).unwrap();
    let ran = fx.unlink("foo", &[]);
    ran.says("note", &["still in the sidecar", there]);
    let told = |path: &str| {
        let lines = ran.lines.iter();
        lines.filter(|(_, line)| line.contains(path)).count()
    };
    assert_eq!((told(gone), told(there)), (0, 1), "{ran:?}");
}

// --- what is not the tool's to touch --------------------------------------------

#[test]
fn settings_that_the_project_tracks_now_are_not_touched() {
    let fx = Fresh::linked();
    fx.git(&["-C", "foo", "add", "-f", SETTINGS]);
    fx.commit("track");
    let before = fx.settings();
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("tracked", &[SETTINGS]);
    ran.says("kept", &["nothing was changed"]);
    assert_eq!(fx.settings(), before);
}

#[test]
fn git_is_asked_right_before_each_removal() {
    let fx = Fresh::linked();
    // Staged while unlink is busy with another item.
    let (git, foo) = (fx.at("bin/git"), fx.at("foo"));
    let first = before_writing(
        "GEMINI.md",
        &format!("'{git}' -C '{foo}' add -f {SETTINGS}"),
    );
    let before = fx.settings();
    let ran = fx.unlink_with("foo", &first);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("removed", &["GEMINI.md"]);
    ran.says("kept", &[SETTINGS]);
    assert_eq!(fx.settings(), before);
}

#[test]
fn a_codex_that_the_project_tracks_now_stays() {
    let fx = Fresh::linked();
    fx.git(&["-C", "foo", "add", "-f", ".codex/config.toml"]);
    fx.commit("track");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("kept", &["nothing was changed"]);
    fx.connected("foo", "foo-local");
}

#[test]
fn a_file_put_in_place_of_the_symlink_meanwhile_stays() {
    let fx = Fresh::linked();
    let swap = format!("rm '{0}'; echo mine > '{0}'", fx.at("foo/GEMINI.md"));
    let ran = fx.unlink_with("foo", &before_writing("GEMINI.md", &swap));
    assert_eq!(ran.code, Some(2), "{ran:?}");
    ran.says("error", &["GEMINI.md", "changed just now"]);
    assert_eq!(fx.read("foo/GEMINI.md"), "mine\n");
}

#[test]
fn settings_that_cannot_be_looked_at_keep_their_pattern() {
    let fx = Fresh::linked();
    if fx.as_root() {
        return; // Root looks at them all the same.
    }
    fx.chmod("foo/.claude", 0o000);
    let ran = fx.unlink("foo", &[]);
    fx.chmod("foo/.claude", 0o755);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert_eq!(fx.excluded(), ["/.claude/settings.local.json"]);
    assert_eq!(fx.git(&["-C", "foo", "status", "--porcelain"]), "");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.clean("foo");
    assert!(!fx.has_record());
}

#[test]
fn what_cannot_be_looked_at_keeps_its_pattern_for_a_later_unlink() {
    let fx = Fresh::new();
    if fx.as_root() {
        return;
    }
    fx.worktree("wt");
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    // Which the record of that worktree does not list.
    put(&fx.at(&format!("wt/{SETTINGS}")), "{}\n");
    fx.chmod("wt/.claude", 0o000);
    let ran = fx.unlink("foo", &[]);
    fx.chmod("wt/.claude", 0o755);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert_eq!(fx.excluded(), ["/.claude/settings.local.json"]);
    fs::remove_dir_all(fx.at("wt/.claude")).unwrap();
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(!fx.read("foo/.git/info/exclude").contains("settings"));
    assert!(!fx.has_record());
}

#[test]
fn settings_that_the_project_tracks_and_that_do_not_read_stay_in_the_record() {
    let fx = Fresh::linked();
    if fx.as_root() {
        return;
    }
    let settings = fx.settings();
    put(&fx.at(&format!("foo/{SETTINGS}")), "{}\n");
    fx.commit_item(SETTINGS);
    put(&fx.at(&format!("foo/{SETTINGS}")), settings.to_string());
    fx.chmod(&format!("foo/{SETTINGS}"), 0o000);
    let ran = fx.unlink("foo", &[]);
    fx.chmod(&format!("foo/{SETTINGS}"), 0o644);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    ran.says("error", &[SETTINGS]);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("kept", &[SETTINGS, "it holds the sidecar's path"]);
}

#[test]
fn settings_that_git_says_nothing_of_stay_in_the_record() {
    let fx = Fresh::linked();
    let settings = fx.settings();
    let fails = "case \"$*\" in *'check-ignore -- .claude/'*) echo no >&2; exit 128;; esac";
    let ran = fx.unlink_with("foo", fails);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    ran.says("error", &[SETTINGS]);
    assert_eq!(fx.settings(), settings);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.clean("foo");
    assert!(!fx.has_record());
}

#[test]
fn a_pattern_that_could_not_be_taken_out_is_not_told_as_dropped() {
    let fx = Fresh::linked();
    if fx.as_root() {
        return;
    }
    fx.chmod("foo/.git/info", 0o555);
    let ran = fx.unlink("foo", &[]);
    fx.chmod("foo/.git/info", 0o755);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    let told = |(state, message): &(String, String)| {
        state == "dropped" && message.contains("info/exclude")
    };
    assert!(!ran.lines.iter().any(told), "{ran:?}");
    assert!(fx.read("foo/.git/info/exclude").contains("/GEMINI.md"));
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(!fx.read("foo/.git/info/exclude").contains("oss-sidecar"));
}

#[test]
fn a_claude_that_is_a_file_is_told_once() {
    let fx = Fresh::linked();
    fs::remove_dir_all(fx.at("foo/.claude")).unwrap();
    put(&fx.at("foo/.claude"), "x");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("skipped", &[".claude", "not a directory"]);
    assert!(!ran.states().contains(&"error"), "{ran:?}");
}

#[test]
fn a_symlinked_claude_directory_is_not_gone_through() {
    let fx = Fresh::linked();
    fs::rename(fx.at("foo/.claude"), fx.at("elsewhere")).unwrap();
    symlink(fx.at("elsewhere"), fx.at("foo/.claude")).unwrap();
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    let left = fx.json("elsewhere/settings.local.json");
    assert_eq!(left["permissions"]["deny"], json!([DENY]));
}

#[test]
fn stash_entries_that_would_bring_a_connection_file_back_are_told() {
    let fx = Fresh::linked();
    fx.commit("a");
    fx.git(&["-C", "foo", "add", "-f", "GEMINI.md"]);
    fx.git(&["-C", "foo", "stash", "-q"]);
    fx.git(&["-C", "foo", "stash", "push", "--all", "-q"]);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says(
        "stash",
        &["stash@{1} holds GEMINI.md", "popping it brings them back"],
    );
    ran.says("stash", &["stash@{0}", ".codex/config.toml", SETTINGS]);
}

#[test]
fn a_stash_of_a_symlink_in_place_of_codex_is_told() {
    let fx = Fresh::linked();
    fx.commit("a");
    fs::remove_dir_all(fx.at("foo/.codex")).unwrap();
    symlink(fx.at("foo-local"), fx.at("foo/.codex")).unwrap();
    fx.git(&["-C", "foo", "stash", "push", "--all", "-q"]);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("stash", &["stash@{0} holds", ".codex"]);
}

#[test]
fn a_stash_of_the_projects_own_file_is_not_told() {
    let fx = Fresh::new();
    put(&fx.at("foo/GEMINI.md"), "theirs\n");
    fx.git(&["-C", "foo", "add", "GEMINI.md"]);
    fx.commit("track");
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    put(&fx.at("foo/GEMINI.md"), "changed\n");
    fx.git(&["-C", "foo", "stash", "-q"]);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
}

#[test]
fn a_record_that_does_not_read_stops_it_before_it_changes_anything() {
    let fx = Fresh::linked();
    put(&fx.at("foo/.git/oss-sidecar/owned.json"), "{");
    let ran = fx.unlink("foo", &[]);
    assert_eq!((ran.code, ran.lines.len()), (Some(2), 0), "{ran:?}");
    assert!(ran.err.contains("owned.json"), "{}", ran.err);
    assert_eq!(
        fx.config(),
        format!("oss-sidecar.store={}", fx.at("foo-local"))
    );
    assert!(fx.exists("foo/GEMINI.md"));
}

// --- after something was cut off --------------------------------------------------

#[test]
fn what_a_link_cut_off_left_pending_is_the_tools() {
    let fx = Fresh::linked();
    let mut record = fx.record();
    record["codex"].as_object_mut().unwrap().remove("sha256");
    fx.set_record(&record);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.clean("foo");
    assert!(!fx.has_record());
}

#[test]
fn a_replacement_cut_off_before_the_rename_is_still_the_tools() {
    let fx = Fresh::linked();
    let old = fs::read_link(fx.at("foo/GEMINI.md")).unwrap();
    let store = fx.move_sidecar("elsewhere");
    let mut record = fx.record();
    let target = format!("{store}/config.md");
    record["gemini"] = json!({"target": target, "previous": old.to_str().unwrap()});
    fx.set_record(&record);
    let planned = fx.unlink("foo", &["--dry-run"]);
    assert_eq!(planned.code, Some(0), "{planned:?}");
    planned.says("would-remove", &["GEMINI.md"]);
    let ran = fx.link("elsewhere", &["../foo"]);
    assert!(ran.states().contains(&"replaced"), "{ran:?}");
    fx.connected("foo", "elsewhere");
}

#[test]
fn a_worktree_out_of_reach_keeps_its_items_and_the_guard() {
    let fx = Fresh::linked();
    fx.worktree("wt");
    fx.link("wt", &[]);
    // As on a disk that is away.
    fs::rename(fx.at("wt"), fx.at("away")).unwrap();
    fx.leak(&fx.at("foo-local"));
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says(
        "kept",
        &["worktrees/wt", "git worktree prune", "its record"],
    );
    assert!(!fx.exists("foo/GEMINI.md"));
    // What guards it and hides it stays.
    assert_eq!(fx.settings()["permissions"]["deny"], json!([DENY]));
    assert!(fx.read("foo/.git/info/exclude").contains(BEGIN));
    assert_eq!(fx.guard(), Some(1));

    fs::rename(fx.at("away"), fx.at("wt")).unwrap();
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    for worktree in ["foo", "wt"] {
        fx.clean(worktree);
    }
    assert!(!fx.has_record());
    assert_eq!(fx.guard(), Some(0));
}

#[test]
fn a_sidecar_that_only_the_link_named_stays_known() {
    let fx = Fresh::linked();
    fx.worktree("wt");
    fx.link("wt", &[]);
    fs::remove_file(fx.at("foo/.git/oss-sidecar/owned.json")).unwrap();
    fs::rename(fx.at("wt"), fx.at("away")).unwrap();
    assert_eq!(fx.unlink("foo", &[]).code, Some(1));
    // The link is gone by now, but not what the worktree's items lead to.
    assert_eq!(fx.record()["earlier"], json!([fx.at("foo-local")]));
    fs::rename(fx.at("away"), fx.at("wt")).unwrap();
    fx.git(&["-C", "wt", "add", "-f", "GEMINI.md"]);
    fx.unlink("foo", &[]).says("tracked", &["wt/GEMINI.md"]);
}

#[test]
fn a_worktree_out_of_reach_may_hold_an_item_that_is_not_the_tools() {
    let fx = Fresh::linked();
    fx.worktree("wt");
    symlink(fx.at("foo-local/config.md"), fx.at("wt/GEMINI.md")).unwrap();
    fx.link("wt", &[]);
    let excluded = fx.excluded();
    fs::rename(fx.at("wt"), fx.at("away")).unwrap();
    assert_eq!(fx.unlink("foo", &[]).code, Some(1));
    assert_eq!(fx.excluded(), excluded);
    fs::rename(fx.at("away"), fx.at("wt")).unwrap();
    fx.unlink("foo", &[]).says("left", &["wt/GEMINI.md"]);
    assert_eq!(fx.untracked("wt"), "");
}

#[test]
fn settings_out_of_reach_do_not_hide_a_draft() {
    let fx = Fresh::new();
    fx.worktree("wt");
    // The project has both items there, so only the settings are the tool's.
    put(&fx.at("wt/GEMINI.md"), "theirs\n");
    put(&fx.at("wt/.codex/rules"), "theirs\n");
    fx.git(&["-C", "wt", "add", "GEMINI.md", ".codex/rules"]);
    let ran = fx.per_worktree("foo-local", &["link", "../foo"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fs::rename(fx.at("wt"), fx.at("away")).unwrap();
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    put(&fx.at("foo/GEMINI.md"), "draft\n");
    let ran = fx.per_worktree("foo", &["unlink"]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("kept", &["worktrees/wt"]);
    // Git would overwrite, as on a pull, a draft that it ignores.
    assert_eq!(fx.untracked("foo"), "GEMINI.md");
    assert_eq!(fx.excluded(), ["/.claude/settings.local.json"]);
}

#[test]
fn the_main_worktree_of_a_separate_git_directory_is_unlinked_from_itself() {
    let fx = Fresh::separate_git_dir();
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    fx.worktree("wt");
    fx.link("wt", &[]);
    let ran = fx.unlink("wt", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says(
        "kept",
        &[
            "the main worktree is not known from here",
            "run unlink there",
        ],
    );
    fx.clean("wt");
    assert!(fx.exists("foo/GEMINI.md"));
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.clean("foo");
    assert!(!fx.exists("meta/oss-sidecar/owned.json"));
}

#[test]
fn a_sidecar_that_a_first_link_was_cut_off_writing_for_stays_known() {
    let fx = Fresh::new();
    fx.link_cut_before_settings("foo-local", &["../foo"]);
    assert!(fx.exists("foo/GEMINI.md"));
    assert_eq!(fx.record()["earlier"], json!([fx.at("foo-local")]));
    // An unlink that cannot take what Git now tracks.
    fx.git(&["-C", "foo", "add", "-f", "GEMINI.md"]);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("tracked", &["GEMINI.md"]);
    let old = fx.at("foo-local");
    fx.move_sidecar("elsewhere");
    fx.link("elsewhere", &["../foo"]);
    fx.git(&["-C", "foo", "rm", "-q", "--cached", "GEMINI.md"]);
    fx.leak(&old);
    let (code, _, err) = fx.run("foo", &["guard", "pre-commit"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(
        err.contains(&format!("the sidecar's earlier path '{old}'")),
        "{err}"
    );
}

#[test]
fn the_earlier_sidecar_stays_while_another_worktree_keeps_an_item() {
    let fx = Fresh::new();
    fx.worktree("wt");
    fx.link_cut_before_settings("foo-local", &["../foo"]);
    put(&fx.at("wt/.codex/extra"), "mine\n");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    fx.clean("foo");
    let old = fx.at("foo-local");
    assert_eq!(fx.record()["earlier"], json!([old]));
    // Nor does a link to another lose it, while Git holds it there.
    put(&fx.at("wt/.codex/extra"), &old);
    fx.git(&["-C", "wt", "add", "-f", ".codex/extra"]);
    fx.move_sidecar("elsewhere");
    assert_eq!(fx.link("elsewhere", &["../foo"]).code, Some(1));
    fx.leak(&old);
    let (code, _, err) = fx.run("foo", &["guard", "pre-commit"]);
    assert_eq!(code, Some(1), "{err}");
    let why = format!("the sidecar's earlier path '{old}'");
    assert!(err.contains(&why), "{err}");
}

/// Cuts unlink off at every call to Git that is `first` or every `step`-th
/// after it, and links again after each. Returns how many calls there were
/// to cut off at.
fn cut_off(first: usize, step: usize) -> usize {
    let fx = Fresh::new();
    let exclude = fx.read("foo/.git/info/exclude");
    fx.worktree("wt");
    let store = fx.at("foo-local");
    let mut at = first;
    loop {
        assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
        fx.leak(&store);
        let ran = fx.unlink_with("foo", &cut_at(at));
        if ran.code.is_some() {
            assert_eq!(ran.code, Some(0), "{ran:?}");
            return at;
        }
        // While anything of the tool's is left, the guard knows the path.
        if fx.has_record() {
            assert_eq!(fx.guard(), Some(1), "cut off at {at}");
        }
        fx.git(&["-C", "foo", "rm", "-q", "-f", "leak"]);
        let again = fx.unlink("foo", &[]);
        assert_eq!(again.code, Some(0), "cut off at {at}: {again:?}");
        for worktree in ["foo", "wt"] {
            fx.clean(worktree);
        }
        assert!(!fx.has_record(), "cut off at {at}");
        assert_eq!(fx.read("foo/.git/info/exclude"), exclude, "cut off at {at}");
        assert_eq!(fx.config(), "");
        at += step;
    }
}

#[test]
fn cut_off_anywhere_it_goes_on_and_the_guard_watches_meanwhile() {
    cut_off_everywhere(cut_off, 10);
}

#[test]
fn it_needs_a_git_working_tree() {
    let fx = Fresh::new();
    fs::create_dir(fx.at("plain")).unwrap();
    let ran = fx.unlink("foo-local/.sidecar", &[]);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    let why = "foo-local is a sidecar, not a checkout; run oss-sidecar unlink in the checkout";
    assert!(ran.err.contains(why), "{}", ran.err);
    let ran = fx.unlink("plain", &[]);
    assert_eq!(ran.code, Some(2));
    assert!(
        ran.err.contains("not inside a Git working tree"),
        "{}",
        ran.err
    );
}

#[test]
fn a_codex_that_became_a_repository_of_its_own_is_left_whole() {
    let fx = Fresh::linked();
    fx.git(&["-C", "foo/.codex", "init", "-q"]);
    let config = fx.read("foo/.codex/config.toml");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("left", &[".codex/: not the tool's", "leads to the sidecar"]);
    assert!(fx.exists("foo/.codex/.git/HEAD"));
    assert_eq!(fx.read("foo/.codex/config.toml"), config);
    let exclude = fx.read("foo/.git/info/exclude");
    assert!(exclude.contains("/.codex/config.toml"));
    over(&fx);
}

#[test]
fn a_symlink_by_a_relative_path_is_told_wherever_it_ends() {
    let fx = Fresh::linked();
    let config = fx.at("foo-local/config.md");
    fs::rename(&config, fx.at("rules.md")).unwrap();
    symlink(fx.at("rules.md"), &config).unwrap();
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    symlink("../foo-local/config.md", fx.at("foo/GEMINI.md")).unwrap();
    let ran = fx.unlink("foo", &[]);
    ran.says("left", &["GEMINI.md", "leads to the sidecar"]);
    assert_eq!(fx.untracked("foo"), "");
}

#[test]
fn a_symlink_in_place_of_the_projects_codex_is_told() {
    for target in ["foo-local", "foo-local/none", "foo-local/config.md"] {
        let fx = Fresh::new();
        symlink("src", fx.at("foo/.codex")).unwrap();
        fx.commit_item(".codex");
        assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
        fs::remove_file(fx.at("foo/.codex")).unwrap();
        symlink(fx.at(target), fx.at("foo/.codex")).unwrap();
        let ran = fx.unlink("foo", &[]);
        ran.says("left", &["foo/.codex: ", "before you commit it"]);
    }
}

#[test]
fn a_copy_of_a_config_that_cannot_be_read_stays_hidden() {
    let fx = Fresh::linked();
    if fx.as_root() {
        return; // Root reads it all the same.
    }
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    fs::copy(fx.at("foo-local/config.md"), fx.at("foo/GEMINI.md")).unwrap();
    fx.chmod("foo-local/config.md", 0);
    let ran = fx.unlink("foo", &[]);
    fx.chmod("foo-local/config.md", 0o644);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    ran.says("error", &["foo-local/config.md: Permission denied"]);
    assert_eq!(fx.excluded(), ["/GEMINI.md"]);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("left", &["GEMINI.md", "leads to the sidecar"]);
    assert_eq!(fx.untracked("foo"), "");
    over(&fx);
}

#[test]
fn what_was_not_read_stays_hidden_while_its_worktree_is_away() {
    let fx = Fresh::new();
    if fx.as_root() {
        return; // Root reads it all the same.
    }
    fx.worktree("wt");
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    fs::remove_file(fx.at("wt/GEMINI.md")).unwrap();
    fs::copy(fx.at("foo-local/config.md"), fx.at("wt/GEMINI.md")).unwrap();
    fx.chmod("wt/GEMINI.md", 0);
    assert_eq!(fx.unlink("foo", &[]).code, Some(2));
    fs::rename(fx.at("wt"), fx.at("away")).unwrap();
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("kept", &["worktrees/wt: ", "git worktree repair"]);
    fs::rename(fx.at("away"), fx.at("wt")).unwrap();
    fx.chmod("wt/GEMINI.md", 0o644);
    assert_eq!(fx.untracked("wt"), "");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("left", &["wt/GEMINI.md", "leads to the sidecar"]);
    over(&fx);
}

#[test]
fn a_config_that_git_does_not_answer_for_keeps_the_record() {
    let fx = Fresh::new();
    // Which has the pattern added.
    fx.worktree("wt");
    put(&fx.at("foo/.codex/rules/x.rules"), "allow\n");
    fx.commit_item(".codex/rules/x.rules");
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    put(&fx.at("foo/.codex/config.toml"), fx.at("foo-local"));
    let first =
        "case \"$*\" in *'ls-files'*'(icase).codex/config.toml') echo no >&2; exit 128;; esac";
    let ran = fx.unlink_with("foo", first);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(fx.has_record());
    assert_eq!(fx.excluded(), ["/.codex/config.toml"]);
    let ran = fx.unlink("foo", &[]);
    ran.says("left", &[".codex/config.toml", "leads to the sidecar"]);
    assert_eq!(fx.untracked("foo"), "");
    over(&fx);
}

#[test]
fn a_hard_link_to_the_sidecars_config_stays_hidden() {
    let fx = Fresh::linked();
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    fs::hard_link(fx.at("foo-local/config.md"), fx.at("foo/GEMINI.md")).unwrap();
    let ran = fx.unlink("foo", &[]);
    ran.says("left", &["GEMINI.md", "leads to the sidecar"]);
    assert_eq!(fx.untracked("foo"), "");
}

#[test]
fn a_symlink_through_one_out_of_the_sidecar_is_told() {
    let fx = Fresh::linked();
    put(&fx.at("rules/notes.md"), "notes\n");
    symlink(fx.at("rules"), fx.at("foo-local/rules")).unwrap();
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    symlink("../foo-local/rules/notes.md", fx.at("foo/GEMINI.md")).unwrap();
    let ran = fx.unlink("foo", &[]);
    ran.says("left", &["GEMINI.md", "leads to the sidecar"]);
    assert_eq!(fx.untracked("foo"), "");
}

#[test]
fn what_leads_to_the_sidecar_stays_hidden_until_the_unlink_is_over() {
    let fx = Fresh::new();
    fx.worktree("wt");
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    fs::remove_file(fx.at("wt/GEMINI.md")).unwrap();
    fs::copy(fx.at("foo-local/config.md"), fx.at("wt/GEMINI.md")).unwrap();
    put(&fx.at("foo/.codex/mine"), "mine\n");
    assert_eq!(fx.unlink("foo", &[]).code, Some(1));
    fs::remove_file(fx.at("foo/.codex/mine")).unwrap();
    fs::rename(fx.at("wt"), fx.at("away")).unwrap();
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("kept", &["worktrees/wt: ", "git worktree repair"]);
    fs::rename(fx.at("away"), fx.at("wt")).unwrap();
    assert_eq!(fx.untracked("wt"), "");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("left", &["wt/GEMINI.md", "leads to the sidecar"]);
    assert_eq!(fx.untracked("wt"), "");
    over(&fx);
}

#[test]
fn a_worktree_that_goes_away_meanwhile_keeps_its_patterns() {
    let fx = Fresh::new();
    fx.worktree("wt");
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    fs::remove_file(fx.at("wt/GEMINI.md")).unwrap();
    fs::copy(fx.at("foo-local/config.md"), fx.at("wt/GEMINI.md")).unwrap();
    // Once its items are gone, and before what is left is looked at.
    let (wt, away) = (fx.at("wt"), fx.at("away"));
    let first = format!(
        "case \"$PWD $*\" in *'/foo '*--with-tree=HEAD*settings.local.json) \
         PATH=/usr/bin:/bin; mv '{wt}' '{away}';; esac"
    );
    let ran = fx.unlink_with("foo", &first);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    ran.says("error", &["/wt: moved away meanwhile"]);
    let ran = fx.unlink("foo", &[]);
    ran.says("kept", &["worktrees/wt: "]);
    fs::rename(&away, &wt).unwrap();
    assert_eq!(fx.untracked("wt"), "");
    fx.unlink("foo", &[]);
    over(&fx);
}

#[test]
fn an_unlink_that_failed_once_the_items_are_gone_keeps_what_is_there() {
    let fx = Fresh::new();
    fx.worktree("wt");
    assert_eq!(fx.link("foo-local", &["../foo"]).code, Some(0));
    fs::remove_file(fx.at("wt/GEMINI.md")).unwrap();
    fs::copy(fx.at("foo-local/config.md"), fx.at("wt/GEMINI.md")).unwrap();
    // The command itself, as a signal ends it.
    let first = "case \"$PWD $*\" in *'/foo '*--with-tree=HEAD*settings.local.json) \
                 kill -KILL $PPID;; esac";
    fx.unlink_with("foo", first);
    fs::rename(fx.at("wt"), fx.at("away")).unwrap();
    let ran = fx.unlink("foo", &[]);
    ran.says("kept", &["worktrees/wt: "]);
    let record = fx.json("foo/.git/worktrees/wt/oss-sidecar/owned.json");
    assert_eq!(record["unsettled"], true);
    fs::rename(fx.at("away"), fx.at("wt")).unwrap();
    assert_eq!(fx.untracked("wt"), "");
}

#[test]
fn a_copy_from_a_sidecar_that_is_away_is_told_as_unknown() {
    let fx = Fresh::linked();
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    fs::copy(fx.at("foo-local/config.md"), fx.at("foo/GEMINI.md")).unwrap();
    fx.move_sidecar("away");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says(
        "left",
        &[
            "GEMINI.md",
            "see that it is no copy of a sidecar's config.md",
        ],
    );
}

#[test]
fn a_config_of_a_sidecar_that_leads_to_itself_ends_no_unlink() {
    let fx = Fresh::linked();
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    put(&fx.at("foo/GEMINI.md"), "draft\n");
    fs::remove_file(fx.at("foo-local/config.md")).unwrap();
    symlink("config.md", fx.at("foo-local/config.md")).unwrap();
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    over(&fx);
}

#[test]
fn a_symlink_in_place_of_codex_is_told_as_not_ignored() {
    let fx = Fresh::linked();
    fs::remove_dir_all(fx.at("foo/.codex")).unwrap();
    symlink(fx.at("foo-local"), fx.at("foo/.codex")).unwrap();
    let ran = fx.unlink("foo", &[]);
    ran.says(
        "left",
        &["foo/.codex/: ", "add it to Git, which does not ignore it"],
    );
    let exclude = fx.read("foo/.git/info/exclude");
    assert!(!exclude.contains(".codex"), "{exclude}");
}

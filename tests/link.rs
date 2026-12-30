//! `link` on a real clone and its sidecar: what it writes, what it leaves
//! alone, and how it goes on after it was cut off.

mod support;

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::process::Command;

use oss_sidecar::connection::aside::moved;
use serde_json::json;
use support::fresh::{DENY, Fresh, Ran, SETTINGS, before_writing, cut_at, cut_off_everywhere};
use support::linked::{IDENTITY, project, put};
use support::mode;

// --- ordinary use -------------------------------------------------------------

#[test]
fn from_the_sidecar_it_connects_the_checkout_beside_it() {
    let fx = Fresh::new();
    let ran = fx.link("foo-local", &[]);
    assert_eq!((ran.code, ran.err.as_str()), (Some(0), ""), "{ran:?}");
    let store = fx.at("foo-local");
    assert_eq!(fx.config(), format!("oss-sidecar.store={store}"));
    fx.connected("foo", "foo-local");
    let permissions = json!({"additionalDirectories": [store], "deny": [DENY]});
    assert_eq!(fx.settings(), json!({"permissions": permissions}));
    let patterns = [
        "/GEMINI.md",
        "/.codex/config.toml",
        "/.claude/settings.local.json",
    ];
    assert_eq!(fx.excluded(), patterns);

    let record = fx.record();
    assert_eq!(record["store"], json!(store));
    assert_eq!(fx.recorded(), [".codex", "GEMINI.md"]);
    assert!(record["gemini"].get("previous").is_none());
    assert!(record["codex"]["sha256"].is_string());
    assert_eq!(record["settings"]["added"], permissions);
}

#[test]
fn again_it_changes_nothing() {
    let fx = Fresh::linked();
    let record = fx.at("foo/.git/oss-sidecar/owned.json");
    let file = || fs::metadata(&record).unwrap().ino();
    let before = file();
    for cwd in ["foo", "foo-local"] {
        let ran = fx.link(cwd, &[]);
        assert_eq!((ran.code, ran.states()), (Some(0), vec!["ok"; 3]));
    }
    assert_eq!(file(), before);
}

#[test]
fn a_name_that_the_project_ignores_needs_no_pattern() {
    let fx = Fresh::new();
    put(&fx.at("foo/.gitignore"), "settings.local.json\n");
    fx.link("foo-local", &[]);
    assert_eq!(fx.excluded(), ["/GEMINI.md", "/.codex/config.toml"]);
}

#[test]
fn every_worktree_is_connected_and_shares_the_main_ones_settings() {
    let fx = Fresh::linked();
    fx.worktree("wt");
    fx.worktree("locked");
    fx.git(&["-C", "foo", "worktree", "lock", "../locked"]);
    let ran = fx.link("wt", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    for worktree in ["foo", "wt", "locked"] {
        fx.connected(worktree, "foo-local");
    }
    assert!(!fx.exists("wt/.claude"));
    assert!(fx.exists("foo/.git/worktrees/wt/oss-sidecar/owned.json"));
}

#[test]
fn a_worktree_that_is_not_there_is_passed_over() {
    let fx = Fresh::linked();
    fx.worktree("wt");
    fs::rename(fx.at("wt"), fx.at("away")).unwrap();
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(0));
    ran.says("skipped", &[&fx.at("wt"), "missing"]);
    // Nor is another repository in its place taken for it.
    fx.clone("wt", None);
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(1));
    ran.says("skipped", &[&fx.at("wt"), "another repository"]);
    assert!(!fx.exists("wt/GEMINI.md") && !fx.exists("wt/.codex"));
}

#[test]
fn a_worktree_moved_without_git_is_told_to_repair_first() {
    let fx = Fresh::linked();
    fx.worktree("wt");
    fx.link("foo", &[]);
    fs::rename(fx.at("wt"), fx.at("moved")).unwrap();
    fs::remove_file(fx.at("moved/GEMINI.md")).unwrap();
    let record = fx.record();
    let moved = fx.at("moved");
    let repair = "run git worktree repair in it";
    for command in ["link", "unlink"] {
        let ran = Ran::of(&mut fx.command("moved", &[command]));
        assert_eq!(ran.code, Some(2), "{ran:?}");
        assert!(ran.err.contains(&moved) && ran.err.contains(repair));
        assert_eq!(fx.record(), record);
        assert_ne!(fx.config(), "");
    }
    let (code, out, _) = fx.run("moved", &["doctor"]);
    assert_ne!(code, Some(0));
    assert!(out.contains(repair), "{out}");
    // Before anything that names what drops its index.
    let ran = fx.link("foo", &[]);
    ran.says("skipped", &["if it moved, run git worktree repair"]);

    fx.git(&["-C", "moved", "worktree", "repair"]);
    assert_eq!(fx.link("moved", &[]).code, Some(0));
    fx.connected("moved", "foo-local");
}

#[test]
fn the_main_worktree_of_a_separate_git_directory_is_found_from_itself() {
    let fx = Fresh::separate_git_dir();
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.connected("foo", "foo-local");
    fx.worktree("wt");
    let ran = fx.link("wt", &[]);
    assert_eq!(ran.code, Some(1));
    ran.says("skipped", &["the main worktree", "run the command there"]);
    fx.connected("wt", "foo-local");
}

#[test]
fn the_items_follow_a_sidecar_that_moved() {
    let fx = Fresh::linked();
    fx.worktree("wt");
    fx.link("foo", &[]);
    let store = fx.move_sidecar("elsewhere");
    let ran = fx.link("foo", &[]);
    assert_eq!((ran.code, ran.lines.len()), (Some(2), 0));
    let how = format!("if it moved, run oss-sidecar link {} where", fx.at("foo"));
    assert!(ran.err.contains(&how), "{}", ran.err);

    let ran = fx.link("elsewhere", &["../foo"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("note", &["moves from", &fx.at("foo-local")]);
    for worktree in ["foo", "wt"] {
        fx.connected(worktree, "elsewhere");
    }
    let directories = &fx.settings()["permissions"]["additionalDirectories"];
    assert_eq!(directories, &json!([store]));
    let record = fx.record();
    assert_eq!(record["store"], json!(store));
    let added = &record["settings"]["added"]["additionalDirectories"];
    assert_eq!(added, &json!([store]));
    // Only the guard still has to know the old place.
    assert_eq!(record["earlier"], json!([fx.at("foo-local")]));
    assert_eq!(record.to_string().matches("foo-local").count(), 1);
}

#[test]
fn the_guard_still_stops_what_could_not_follow_the_sidecar() {
    let fx = Fresh::linked();
    fx.git(&["-C", "foo", "add", "-f", ".codex"]);
    fx.move_sidecar("elsewhere");
    let ran = fx.link("elsewhere", &["../foo"]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    let (code, _, err) = fx.run("foo", &["guard", "pre-commit"]);
    assert_eq!(code, Some(1), "{err}");
    let why = format!("the sidecar's earlier path '{}'", fx.at("foo-local"));
    assert!(err.contains(&why), "{err}");
}

#[test]
fn the_guard_knows_the_place_a_lost_record_named() {
    let fx = Fresh::linked();
    fs::remove_file(fx.at("foo/.git/oss-sidecar/owned.json")).unwrap();
    fx.move_sidecar("elsewhere");
    fx.link("elsewhere", &["../foo"])
        .says("foreign", &["GEMINI.md"]);
    fx.git(&["-C", "foo", "add", "-f", "GEMINI.md"]);
    let (code, _, err) = fx.run("foo", &["guard", "pre-commit"]);
    assert_eq!(code, Some(1), "{err}");
    let why = format!("the sidecar's earlier path '{}'", fx.at("foo-local"));
    assert!(err.contains(&why), "{err}");
}

#[test]
fn the_guard_knows_a_sidecar_that_a_link_cut_off_was_writing_for() {
    let fx = Fresh::moved();
    fx.link_cut_before_settings("elsewhere", &["../foo"]);
    fs::rename(fx.at("elsewhere"), fx.at("third")).unwrap();
    let config = fx.read("foo/.codex/config.toml");
    assert!(config.contains(&fx.at("elsewhere")), "{config}");
    fx.git(&["-C", "foo", "add", "-f", ".codex"]);
    let ran = fx.link("third", &["../foo"]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    let (code, _, err) = fx.run("foo", &["guard", "pre-commit"]);
    assert_eq!(code, Some(1), "{err}");
    let why = format!("the sidecar's earlier path '{}'", fx.at("elsewhere"));
    assert!(err.contains(&why), "{err}");
}

#[test]
fn the_settings_follow_a_checkout_that_moved_with_its_sidecar() {
    let fx = Fresh::linked();
    fs::create_dir(fx.at("new")).unwrap();
    for name in ["foo", "foo-local"] {
        fs::rename(fx.at(name), fx.at(&format!("new/{name}"))).unwrap();
    }
    let ran = fx.link("new/foo-local", &["../foo"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.connected("new/foo", "new/foo-local");
    let permissions = json!({"additionalDirectories": [fx.at("new/foo-local")], "deny": [DENY]});
    let settings = fx.json(&format!("new/foo/{SETTINGS}"));
    assert_eq!(settings, json!({"permissions": permissions}));
    let record = fx.json("new/foo/.git/oss-sidecar/owned.json");
    assert_eq!(record["settings"]["added"], permissions);
}

#[test]
fn a_new_clone_in_the_old_place_keeps_the_settings_from_nothing() {
    let fx = Fresh::linked();
    fs::rename(fx.at("foo"), fx.at("old")).unwrap();
    fx.clone("foo", Some("https://github.com/example/foo.git"));
    let ran = fx.unlink("old", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.clean("old");
    assert!(!fx.exists("old/.git/oss-sidecar/owned.json"));
}

#[test]
fn a_checkout_without_a_remote_is_bound_by_its_path() {
    let fx = Fresh::new();
    fx.git(&["-C", "foo", "remote", "remove", "origin"]);
    let ran = fx.link("foo-local", &[]);
    assert_eq!((ran.code, fx.config().as_str()), (Some(2), ""));
    assert!(ran.err.contains("no remote"), "{}", ran.err);
    let ran = fx.link("foo-local", &["../foo"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("set", &["oss-sidecar.public = github.com/example/foo"]);
    assert!(fx.config().contains("public=github.com/example/foo"));
    assert_eq!(fx.link("foo", &[]).states(), ["ok"; 3]);
}

#[test]
fn the_name_is_let_pass_once_asked() {
    let fx = Fresh::new();
    let allowed = || fx.config().contains("oss-sidecar.allowname=foo-local");
    // Also when the project has the name already.
    put(&fx.at("foo/CREDITS"), "thanks to foo-local\n");
    fx.git(&["-C", "foo", "add", "CREDITS"]);
    fx.commit("credits");
    fx.link("foo-local", &[]);
    assert!(!allowed());
    for state in ["set", "ok"] {
        let ran = fx.link("foo", &["--allow-name"]);
        ran.says(state, &["allowName = foo-local"]);
        assert!(allowed());
    }
    // Until the clone is unlinked.
    assert_eq!(fx.link("foo", &[]).code, Some(0));
    assert!(allowed());
    assert_eq!(fx.unlink("foo", &[]).code, Some(0));
    fx.link("foo-local", &[]);
    assert!(!allowed());
}

#[test]
fn it_tells_whether_codex_trusts_the_checkout() {
    let fx = Fresh::new();
    let foo = fx.at("foo");
    let trust = || {
        let (_, out, _) = fx.run("foo-local", &["link"]);
        let line = out.lines().find(|line| line.contains("codex: "));
        line.map(str::to_owned)
    };
    assert_eq!(trust(), None);
    fs::create_dir(fx.at("home/.codex")).unwrap();
    assert!(trust().unwrap().contains(&format!("{foo}: not trusted")));
    put(&fx.at("home/.codex/config.toml"), project(&foo, "trusted"));
    assert!(trust().unwrap().contains(&format!("{foo}: trusted")));
    put(&fx.at("home/.codex/config.toml"), "{");
    assert!(trust().unwrap().contains("is not known"));
}

#[test]
fn a_sidecar_that_does_not_ignore_its_state_is_told() {
    let fx = Fresh::new();
    put(&fx.at("foo-local/.gitignore"), "/translations/\n");
    let ran = fx.link("foo-local", &["../foo"]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    let state = fx.at("foo-local/.state/");
    ran.says("not-ignored", &[&state, "not an ignored"]);
    put(&fx.at("foo-local/.gitignore"), "/.state/\n");
    assert_eq!(fx.link("foo", &[]).code, Some(0));
    // Which no rule changes for what Git has already.
    put(&fx.at("foo-local/.state/x"), "");
    fx.git(&["-C", "foo-local", "add", "-f", ".state/x"]);
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("not-ignored", &[&state, "git rm -r --cached .state"]);
}

// --- which checkout -----------------------------------------------------------

#[test]
fn a_search_that_does_not_settle_it_says_what_to_run() {
    let fx = Fresh::new();
    let url = "https://github.com/example/foo.git";
    let other = "ghq/github.com/example/foo";
    let other = fx.clone(other, Some(url));
    fx.ghq(&[&other]);
    let ran = fx.link("foo-local", &[]);
    assert_eq!((ran.code, ran.lines.len()), (Some(2), 0));
    let want = format!(
        "oss-sidecar link: found 2 checkouts of github.com/example/foo; run one of these\n  \
         oss-sidecar link {}\n  oss-sidecar link {other}\n",
        fx.at("foo")
    );
    assert_eq!(ran.err, want);
    assert_eq!(fx.config(), "");

    fs::remove_file(fx.at("bin/ghq")).unwrap();
    fs::remove_dir_all(fx.at("foo")).unwrap();
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(2));
    let want = "oss-sidecar link: ghq is not installed; looked only beside the sidecar\n\
                oss-sidecar link: found no checkout of github.com/example/foo; \
                run oss-sidecar link <checkout> with its path\n";
    assert_eq!(ran.err, want);
}

#[test]
fn what_is_no_checkout_of_the_sidecars_is_refused_untouched() {
    let fx = Fresh::new();
    let refused = |cwd: &str, args: &[&str], why: &str| {
        let ran = fx.link(cwd, args);
        assert_eq!((ran.code, ran.lines.len()), (Some(2), 0), "{ran:?}");
        assert!(ran.err.contains(why), "{why}: {}", ran.err);
        assert_eq!(fx.config(), "");
        assert!(!fx.exists("foo/GEMINI.md"));
    };
    let how = format!("run oss-sidecar link {}", fx.at("foo"));
    refused("foo", &[], &how);
    refused("foo-local", &["../nope"], "../nope is not a directory");
    refused(
        "foo-local",
        &["../home"],
        "is not inside a Git working tree",
    );
    refused("foo", &["../foo-local"], "is a sidecar, not a checkout");
    refused("foo-local", &["."], "is a sidecar, not a checkout");

    let other = "https://github.com/example/other";
    fx.git(&["-C", "foo", "remote", "set-url", "origin", other]);
    refused("foo-local", &["../foo"], "no remote matches");
    let url = "https://github.com/example/foo";
    fx.git(&["-C", "foo", "remote", "set-url", "origin", url]);

    fx.manifest(1, "[handoff]\n");
    refused("foo-local", &["../foo"], "[handoff]");
    fx.manifest(2, "");
    refused("foo-local", &["../foo"], "upgrade");
    fx.manifest(1, "");

    fs::rename(fx.at("foo-local"), fx.at("foo/inner")).unwrap();
    refused("foo/inner", &["../../foo"], "contain one another");
}

#[test]
fn it_refuses_an_old_git() {
    let fx = Fresh::new();
    let ran = fx.link_with("foo-local", &[], "echo git version 2.53.1; exit");
    assert_eq!(ran.code, Some(2));
    assert!(ran.err.contains("needs Git 2.54"), "{}", ran.err);
}

// --- what is not the tool's -----------------------------------------------------

#[test]
fn items_of_others_are_left_alone() {
    let fx = Fresh::new();
    put(&fx.at("foo/GEMINI.md"), "mine\n");
    put(&fx.at("foo/.codex/config.toml"), "model = 'x'\n");
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(1));
    ran.says("foreign", &["GEMINI.md"]);
    ran.says("foreign", &[".codex/"]);
    assert_eq!(fx.read("foo/GEMINI.md"), "mine\n");
    assert_eq!(fx.read("foo/.codex/config.toml"), "model = 'x'\n");
    assert!(fx.recorded().is_empty());
    // Edits to what is not the tool's are not the tool's to deny.
    assert_eq!(fx.settings()["permissions"].get("deny"), None);
}

#[test]
fn what_is_not_the_tools_is_not_hidden_from_git() {
    let fx = Fresh::new();
    fx.worktree("wt");
    put(&fx.at("foo/GEMINI.md"), "mine\n");
    put(&fx.at("foo/.codex/config.toml"), "model = 'x'\n");
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    // Else a pull could overwrite them without asking.
    let shown = fx.git(&["-C", "foo", "status", "--porcelain"]);
    assert_eq!(shown, "?? .codex/\n?? GEMINI.md");
    assert_eq!(fx.excluded(), ["/.claude/settings.local.json"]);
    // The worktrees share the patterns, so none has an item there.
    for (item, written) in [
        ("GEMINI.md", "GEMINI.md"),
        (".codex/", ".codex/config.toml"),
    ] {
        let theirs = fx.at(&format!("foo/{written}"));
        let ours = fx.at(&format!("wt/{written}"));
        let item = fx.at(&format!("foo/{item}"));
        ran.says("foreign", &[&item, "left alone"]);
        let why = format!("that would hide {theirs} too");
        ran.says("skipped", &[&ours, &why]);
        let (_, out, _) = fx.run("foo", &["doctor"]);
        let told = |parts: &[&str]| {
            let holds = |line: &&str| parts.iter().all(|part| line.contains(part));
            assert!(out.lines().any(|line| holds(&line)), "{parts:?}: {out}");
        };
        told(&["foreign", &item]);
        told(&["not-ignored", &ours, &why]);
    }
    fx.clean("wt");

    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    fs::remove_dir_all(fx.at("foo/.codex")).unwrap();
    assert_eq!(fx.link("foo", &[]).code, Some(0));
    for worktree in ["foo", "wt"] {
        fx.connected(worktree, "foo-local");
    }
}

#[test]
fn what_the_project_took_over_leaves_the_record_and_the_deny() {
    let fx = Fresh::linked();
    fx.take_over("foo");
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("note", &["GEMINI.md", "the project tracks it"]);
    ran.says("note", &[".codex/", "the project tracks it"]);
    ran.says("dropped", &[DENY]);
    assert!(fx.recorded().is_empty());
    let directories = json!({"additionalDirectories": [fx.at("foo-local")]});
    assert_eq!(fx.settings(), json!({"permissions": directories}));
    let record = fx.record();
    assert_eq!(record["settings"]["added"], directories);
    assert_eq!(fx.link("foo", &[]).states(), ["note", "note", "ok"]);
    let (code, out, _) = fx.run("foo", &["doctor"]);
    assert!(!out.contains("stale"), "{code:?} {out}");
}

#[test]
fn a_codex_replaced_by_a_symlink_leaves_the_record_and_the_deny() {
    let fx = Fresh::linked();
    fs::rename(fx.at("foo/.codex"), fx.at("codex")).unwrap();
    symlink(fx.at("home"), fx.at("foo/.codex")).unwrap();
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("foreign", &[".codex/", "not a directory"]);
    assert_eq!(fx.recorded(), ["GEMINI.md"]);
    assert_eq!(fx.settings()["permissions"].get("deny"), None);
}

#[test]
fn the_deny_stays_while_a_codex_of_the_tools_may_be_somewhere() {
    let fx = Fresh::linked();
    fx.worktree("wt");
    fx.link("foo", &[]);
    fx.take_over("foo");
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(fx.settings()["permissions"]["deny"], json!([DENY]));
    // Out of reach, it is not known.
    fs::rename(fx.at("wt"), fx.at("away")).unwrap();
    assert_eq!(fx.link("foo", &[]).code, Some(0));
    assert_eq!(fx.settings()["permissions"]["deny"], json!([DENY]));
    fs::remove_dir_all(fx.at("away")).unwrap();
    fx.git(&["-C", "foo", "worktree", "prune"]);
    assert_eq!(fx.link("foo", &[]).code, Some(0));
    assert_eq!(fx.settings()["permissions"].get("deny"), None);
}

#[test]
fn what_the_tool_wrote_stays_recorded_where_the_project_tracks_it() {
    let fx = Fresh::linked();
    fx.git(&["-C", "foo", "add", "-f", "GEMINI.md", ".codex/config.toml"]);
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("tracked", &["GEMINI.md", "git rm --cached"]);
    ran.says("tracked", &[".codex/config.toml", "git rm --cached"]);
    assert_eq!(fx.recorded(), [".codex", "GEMINI.md"]);
    assert_eq!(fx.settings()["permissions"]["deny"], json!([DENY]));

    // Also where Git has files of the project's, and only the worktree those.
    let fx = Fresh::linked();
    let target = fs::read_link(fx.at("foo/GEMINI.md")).unwrap();
    let config = fx.read("foo/.codex/config.toml");
    fx.take_over("foo");
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    symlink(target, fx.at("foo/GEMINI.md")).unwrap();
    put(&fx.at("foo/.codex/config.toml"), config);
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("skipped", &["GEMINI.md", "git restore"]);
    // Not all of .codex/, where a restore would take the user's edits too.
    ran.says("skipped", &[".codex/config.toml: ", "git restore"]);
    assert_eq!(fx.recorded(), [".codex", "GEMINI.md"]);
    let (_, out, _) = fx.run("foo", &["doctor"]);
    assert_eq!(out.matches("git restore").count(), 2, "{out}");
}

#[test]
fn beside_files_of_the_projects_the_tools_config_goes() {
    let fx = Fresh::linked();
    put(&fx.at("foo/.codex/skills/x/SKILL.md"), "theirs\n");
    fx.git(&["-C", "foo", "add", "-f", ".codex/skills"]);
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("removed", &[".codex/config.toml"]);
    ran.says("note", &[".codex/", "the project tracks it"]);
    ran.says("dropped", &[DENY]);
    assert_eq!(fx.recorded(), ["GEMINI.md"]);
    assert!(fx.exists("foo/.codex/skills/x/SKILL.md"));
}

#[test]
fn a_config_someone_changed_beside_the_projects_files_stays_known() {
    let fx = Fresh::linked();
    let config = fx.read("foo/.codex/config.toml") + "model = 'x'\n";
    put(&fx.at("foo/.codex/config.toml"), config);
    put(&fx.at("foo/.codex/skills/a"), "theirs\n");
    fx.git(&["-C", "foo", "add", "-f", ".codex/skills"]);
    let why = "it leads to the sidecar";
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("skipped", &[".codex/", why]);
    let (_, out, _) = fx.run("foo", &["doctor"]);
    assert!(out.contains(why), "{out}");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("kept", &[".codex/", why]);
    // Hidden from Git still, and the guard still looks for the path.
    assert_eq!(fx.untracked("foo"), "");
    assert_eq!(fx.recorded(), [".codex"]);

    // With the path taken out of it, it is the user's.
    put(&fx.at("foo/.codex/config.toml"), "model = 'x'\n");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(fx.read("foo/.codex/config.toml"), "model = 'x'\n");
}

#[test]
fn a_leak_that_no_record_lists_is_told_as_doctor_tells_it() {
    let fx = Fresh::new();
    let config = format!("{}/config.md", fx.at("foo-local"));
    symlink(config, fx.at("foo/GEMINI.md")).unwrap();
    fx.git(&["-C", "foo", "add", "GEMINI.md"]);
    fx.commit("leak");
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("tracked", &["GEMINI.md", "git rm --cached"]);
    let said = |line: &(String, String)| line.1.contains("git restore puts");
    assert!(!ran.lines.iter().any(said), "{ran:?}");

    // Also in a .codex/ that is the project's, and so not taken for the tool's.
    let fx = Fresh::new();
    let config = fx.codex(&fx.at("foo-local"));
    put(&fx.at("foo/.codex/config.toml"), config);
    put(&fx.at("foo/.codex/skills/a"), "theirs\n");
    fx.git(&["-C", "foo", "add", ".codex"]);
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("tracked", &[".codex/config.toml", "git rm --cached"]);

    // Taken out of Git as it says, it is still there, and still told of.
    fx.git(&["-C", "foo", "rm", "-q", "--cached", ".codex/config.toml"]);
    let why = "it leads to the sidecar";
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("skipped", &[".codex/config.toml", why]);
    let (_, out, _) = fx.run("foo", &["doctor"]);
    assert!(out.contains(why), "{out}");
}

#[test]
fn the_projects_own_files_in_codex_are_not_read_one_by_one() {
    let fx = Fresh::new();
    for name in ["a", "b", "c"] {
        put(&fx.at(&format!("foo/.codex/skills/{name}")), "theirs\n");
    }
    fx.git(&["-C", "foo", "add", ".codex"]);
    let log = fx.at("read");
    let count = format!("case \"$*\" in *cat-file*) echo >> '{log}';; esac");
    let ran = fx.link_with("foo-local", &["../foo"], &count);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(fx.read("read").lines().count(), 1);
}

#[test]
fn a_copy_of_the_tools_config_that_git_holds_is_told() {
    let fx = Fresh::linked();
    let config = fx.read("foo/.codex/config.toml");
    put(&fx.at("foo/.codex/config.toml"), "model = 'x'\n");
    fx.git(&["-C", "foo", "add", "-f", ".codex"]);
    assert_eq!(fx.link("foo", &[]).code, Some(0));
    // No record lists the `.codex/` any more.
    let copy = fx.at("foo/.codex/config.toml.bak");
    put(&copy, config);
    fx.git(&["-C", "foo", "add", "-f", ".codex"]);
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("tracked", &[&copy, "the index or HEAD holds"]);
}

#[test]
fn a_codex_that_is_a_submodule_is_the_projects() {
    let fx = Fresh::new();
    fx.worktree("wt");
    put(&fx.at("foo/.codex/skills/a"), "theirs\n");
    // No pattern of the clone's hides this.
    put(&fx.at("foo/.codex/config.toml"), "model = 'x'\n");
    fx.git(&["-C", "foo/.codex", "init", "-q"]);
    fx.git(&["-C", "foo/.codex", "add", "."]);
    let commit = ["-C", "foo/.codex", "commit", "-q", "-m", "a"];
    fx.git(&[&IDENTITY[..], &commit].concat());
    fx.git(&["-C", "foo", "add", ".codex"]);
    fx.commit("submodule");
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("note", &[".codex/", "the project tracks it"]);
    let (_, out, _) = fx.run("foo", &["doctor"]);
    assert!(!out.contains("unchecked"), "{out}");
    fx.connected("wt", "foo-local");
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(fx.git(&["-C", "foo", "status", "--porcelain"]), "");
}

#[test]
fn a_claude_that_is_a_repository_of_its_own_gets_no_settings() {
    let fx = Fresh::new();
    fs::create_dir(fx.at("foo/.claude")).unwrap();
    fx.git(&["-C", "foo/.claude", "init", "-q"]);
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("skipped", &[SETTINGS, "a repository of its own", DENY]);
    assert!(fx.exists("foo/GEMINI.md") && !fx.exists(&format!("foo/{SETTINGS}")));
    let (code, out, _) = fx.run("foo", &["doctor"]);
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains("a repository of its own"), "{out}");
    assert!(!out.contains("missing"), "{out}");

    // Also as a submodule. What was written before it was one goes.
    let fx = Fresh::linked();
    fx.git(&["-C", "foo/.claude", "init", "-q"]);
    put(&fx.at("foo/.claude/a"), "a\n");
    fx.git(&["-C", "foo/.claude", "add", "a"]);
    let commit = ["-C", "foo/.claude", "commit", "-q", "-m", "a"];
    fx.git(&[&IDENTITY[..], &commit].concat());
    fx.git(&["-C", "foo", "add", ".claude"]);
    fx.commit("submodule");
    fx.link("foo", &[]).says("skipped", &[SETTINGS]);
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(!fx.exists(&format!("foo/{SETTINGS}")));
    assert!(!fx.exists("foo/.git/oss-sidecar/owned.json"));
}

#[test]
fn a_config_put_in_place_of_the_tools_meanwhile_stays() {
    let fx = Fresh::linked();
    put(&fx.at("foo/.codex/skills/a"), "theirs\n");
    fx.git(&["-C", "foo", "add", "-f", ".codex/skills"]);
    // Right before link removes its own, as by a switch of branches.
    let config = fx.at("foo/.codex/config.toml");
    let swap =
        format!("case \"$*\" in *' -- :(icase).codex/config.toml') echo mine > '{config}';; esac");
    let ran = fx.link_with("foo", &[], &swap);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    ran.says("error", &["changed just now"]);
    assert_eq!(fx.read("foo/.codex/config.toml"), "mine\n");
}

#[test]
fn a_copy_of_the_tools_codex_is_still_the_tools() {
    let fx = Fresh::linked();
    // As in a copy of the checkout, or one brought back from a backup.
    fs::rename(fx.at("foo/.codex"), fx.at("codex")).unwrap();
    let config = fx.read("codex/config.toml");
    put(&fx.at("foo/.codex/config.toml"), config);
    // As Finder leaves it.
    put(&fx.at("foo/.codex/.DS_Store"), "");
    let before = fx.record();
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("moved", &[".DS_Store"]);
    fx.connected("foo", "foo-local");
    assert_eq!(fx.settings()["permissions"]["deny"], json!([DENY]));
    // The record is of the new one, so that a hook has nothing to look into.
    assert_eq!(fx.recorded(), [".codex", "GEMINI.md"]);
    assert_ne!(fx.record(), before);
}

/// The checkout `foo` and a worktree `wt`, whose own rules ignore the items:
/// `foo` has the user's there, and `wt` the tool's.
fn both_ignored() -> Fresh {
    let fx = Fresh::new();
    fx.worktree("wt");
    for worktree in ["foo", "wt"] {
        ignore(&fx, worktree, "/.gitignore\n/GEMINI.md\n/.codex/\n");
    }
    put(&fx.at("foo/GEMINI.md"), "mine\n");
    put(&fx.at("foo/.codex/config.toml"), "model = 'x'\n");
    assert_eq!(fx.link("foo-local", &[]).code, Some(1));
    fx.connected("wt", "foo-local");
    assert_eq!(fx.excluded(), ["/.claude/settings.local.json"]);
    fx
}

fn ignore(fx: &Fresh, worktree: &str, rules: &str) {
    put(&fx.at(&format!("{worktree}/.gitignore")), rules);
}

#[test]
fn the_tools_items_go_where_git_shows_them_and_hiding_them_would_hide_the_users() {
    let fx = both_ignored();
    ignore(&fx, "foo", "/.gitignore\n");
    // Those in the worktree are still ignored, so they stay.
    assert_eq!(fx.link("foo", &[]).code, Some(1));
    fx.connected("wt", "foo-local");
    ignore(&fx, "wt", "/.gitignore\n/.codex/\n");
    let (_, out, _) = fx.run("wt", &["doctor"]);
    assert!(
        out.contains("git add takes it; oss-sidecar link takes it away"),
        "{out}"
    );
    let ran = fx.link("foo", &[]);
    ran.says("removed", &[&fx.at("wt/GEMINI.md")]);
    ran.says(
        "skipped",
        &[&fx.at("wt/GEMINI.md"), &fx.at("foo/GEMINI.md")],
    );
    assert!(fx.exists("wt/.codex/config.toml"));
    assert_eq!(fx.settings()["permissions"]["deny"], json!([DENY]));

    ignore(&fx, "wt", "/.gitignore\n");
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("removed", &[&fx.at("wt/.codex/config.toml")]);
    ran.says("dropped", &[DENY]);
    fx.clean("wt");
    assert_eq!(fx.git(&["-C", "wt", "status", "--porcelain"]), "");
    let shown = fx.git(&["-C", "foo", "status", "--porcelain"]);
    assert_eq!(shown, "?? .codex/\n?? GEMINI.md");
    assert_eq!(fx.read("foo/GEMINI.md"), "mine\n");

    // Once the worktree's rules ignore them again, they come back.
    ignore(&fx, "wt", "/.gitignore\n/GEMINI.md\n/.codex/\n");
    fx.link("foo", &[]);
    fx.connected("wt", "foo-local");
}

#[test]
fn what_others_put_in_the_tools_codex_stays_where_git_shows_it() {
    for file in ["extra", "config.toml"] {
        let fx = both_ignored();
        put(&fx.at(&format!("wt/.codex/{file}")), "theirs\n");
        for worktree in ["foo", "wt"] {
            ignore(&fx, worktree, "/.gitignore\n");
        }
        let ran = fx.link("foo", &[]);
        assert_eq!(ran.code, Some(1), "{ran:?}");
        assert_eq!(support::names(&fx.at("wt/.codex")), [file]);
        assert_eq!(fx.read(&format!("wt/.codex/{file}")), "theirs\n");
        ran.says("not-ignored", &[&fx.at("wt/.codex/"), "git add takes it"]);
        let nothing = format!("{}: Git does not ignore it", fx.at("wt/.codex/"));
        assert!(
            !ran.lines.iter().any(|line| line.1.starts_with(&nothing)),
            "{ran:?}"
        );
        assert_eq!(fx.settings()["permissions"]["deny"], json!([DENY]));
    }
}

#[test]
fn what_leads_to_the_sidecar_is_hidden_whoever_made_it() {
    let fx = Fresh::new();
    symlink("../foo-local/config.md", fx.at("foo/GEMINI.md")).unwrap();
    let config = fx.codex(&fx.at("foo-local")) + "# mine\n";
    put(&fx.at("foo/.codex/config.toml"), config);
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("foreign", &["GEMINI.md", "do not add it to Git"]);
    ran.says("foreign", &[".codex/", "do not add it to Git"]);
    assert_eq!(fx.git(&["-C", "foo", "status", "--porcelain"]), "");

    // But not with it a draft of the user's, which a pull would overwrite. Of
    // the file, too, link tells that.
    let fx = Fresh::new();
    put(
        &fx.at("foo/.codex/config.toml"),
        fx.codex(&fx.at("foo-local")) + "# mine\n",
    );
    put(&fx.at("foo/.codex/skills/a"), "draft\n");
    let ran = fx.link("foo-local", &[]);
    let overwrites = "Git ignores its config.toml by the tool's pattern, and so may overwrite it";
    ran.says("foreign", &[".codex/", "do not add it to Git", overwrites]);
    assert!(!format!("{ran:?}").contains("git add -f"), "{ran:?}");
    assert_eq!(fx.untracked("foo"), ".codex/skills/a");

    // So can a pull a GEMINI.md that names the sidecar, unlike a symlink to it.
    let fx = Fresh::new();
    let names = format!("@{}/config.md\n", fx.at("foo-local"));
    put(&fx.at("foo/GEMINI.md"), names);
    let overwrites = "Git ignores it by the tool's pattern, and so may overwrite it";
    fx.link("foo-local", &[]).says(
        "foreign",
        &["GEMINI.md", "do not add it to Git", overwrites],
    );
    assert_eq!(fx.untracked("foo"), "");
}

#[test]
fn a_symlink_to_a_place_named_like_the_sidecar_is_not_hidden() {
    let fx = Fresh::new();
    put(&fx.at("foo-local-notes/a.md"), "mine\n");
    symlink("../foo-local-notes/a.md", fx.at("foo/GEMINI.md")).unwrap();
    let ran = fx.link("foo-local", &[]);
    ran.says("foreign", &["GEMINI.md"]);
    assert!(!format!("{ran:?}").contains("do not add it"), "{ran:?}");
    assert_eq!(fx.untracked("foo"), "GEMINI.md");
}

#[test]
fn a_draft_in_the_projects_codex_stays_in_sight() {
    // Hidden, a pull that brings the same file would overwrite it.
    let fx = Fresh::new();
    fx.worktree("wt");
    put(&fx.at("foo/.codex/skills/a"), "theirs\n");
    fx.git(&["-C", "foo", "add", ".codex"]);
    put(&fx.at("foo/.codex/skills/b"), "draft\n");
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(fx.untracked("foo"), ".codex/skills/b");
    fx.connected("wt", "foo-local");

    // Also where the project took the directory over after the link.
    let fx = Fresh::linked();
    put(&fx.at("foo/.codex/skills/a"), "theirs\n");
    fx.git(&["-C", "foo", "add", ".codex/skills"]);
    put(&fx.at("foo/.codex/skills/b"), "draft\n");
    assert_eq!(fx.untracked("foo"), ".codex/skills/b");
}

#[test]
fn a_config_of_the_users_beside_the_projects_files_is_not_hidden() {
    let fx = Fresh::new();
    fx.worktree("wt");
    put(&fx.at("foo/.codex/skills/a"), "theirs\n");
    fx.git(&["-C", "foo", "add", ".codex"]);
    put(&fx.at("foo/.codex/config.toml"), "model = 'x'\n");
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    assert_eq!(fx.untracked("foo"), ".codex/config.toml");
    let why = format!("that would hide {} too", fx.at("foo/.codex/config.toml"));
    ran.says("skipped", &[&fx.at("wt/.codex/config.toml"), &why]);
    assert!(!fx.exists("wt/.codex"));
    let (_, out, _) = fx.run("foo", &["doctor"]);
    assert!(out.contains(&why), "{out}");

    // One that leads to the sidecar is hidden there, too.
    let config = fx.codex(&fx.at("foo-local")) + "# mine\n";
    put(&fx.at("foo/.codex/config.toml"), config);
    let ran = fx.link("foo", &[]);
    ran.says("skipped", &[&fx.at("foo/.codex/config.toml"), "leads to"]);
    assert_eq!(fx.untracked("foo"), "");
    fx.connected("wt", "foo-local");
}

#[test]
fn a_config_that_the_project_takes_in_is_in_nothings_way() {
    let fx = Fresh::new();
    fx.worktree("wt");
    put(&fx.at("foo/.codex/config.toml"), "model = 'x'\n");
    assert_eq!(fx.link("foo-local", &[]).code, Some(1));
    assert!(!fx.exists("wt/.codex"));
    fx.git(&["-C", "foo", "add", ".codex"]);
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.connected("wt", "foo-local");
}

#[test]
fn a_codex_of_the_users_without_a_config_is_in_nothings_way() {
    let fx = Fresh::new();
    fx.worktree("wt");
    put(&fx.at("foo/.codex/skills/a"), "draft\n");
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("foreign", &[&fx.at("foo/.codex/"), "left alone"]);
    // Git hides nothing of it.
    assert!(!format!("{ran:?}").contains("overwrite"), "{ran:?}");
    assert_eq!(fx.untracked("foo"), ".codex/skills/a");
    fx.connected("wt", "foo-local");
}

#[test]
fn a_file_of_the_users_that_the_tools_pattern_hides_is_told() {
    let fx = Fresh::linked();
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    put(&fx.at("foo/GEMINI.md"), "mine\n");
    let hidden = "Git ignores it by the tool's pattern";
    fx.link("foo", &[])
        .says("foreign", &["GEMINI.md", hidden, "git add -f"]);
    let (_, out, _) = fx.run("foo", &["doctor"]);
    assert!(out.contains(hidden), "{out}");
}

#[test]
fn what_is_as_the_tool_makes_it_is_used_but_not_its_own() {
    let fx = Fresh::new();
    let store = fx.at("foo-local");
    symlink(format!("{store}/config.md"), fx.at("foo/GEMINI.md")).unwrap();
    put(&fx.at("foo/.codex/config.toml"), fx.codex(&store));
    let permissions = json!({"allow": ["Bash(ls)"], "additionalDirectories": [store]});
    let theirs = json!({"permissions": permissions, "model": "x"});
    put(&fx.at(&format!("foo/{SETTINGS}")), theirs.to_string());
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("used", &["GEMINI.md"]);
    ran.says("used", &[".codex/"]);
    assert!(fx.recorded().is_empty());
    assert_eq!(fx.settings(), theirs);
    assert!(fx.record().get("settings").is_none());
}

#[test]
fn what_the_project_tracks_is_not_touched() {
    let fx = Fresh::new();
    put(&fx.at("foo/GEMINI.md"), "project rules\n");
    put(&fx.at("foo/.codex/rules/x"), "");
    // The file system takes this name for that of the settings.
    fx.git(&["-C", "foo", "config", "core.ignorecase", "true"]);
    put(&fx.at("foo/.claude/Settings.Local.json"), "{}\n");
    fx.git(&["-C", "foo", "add", "-A"]);
    fx.commit("track");
    let ran = fx.link("foo-local", &[]);
    assert_eq!(
        (ran.code, ran.states()),
        (Some(1), vec!["set", "note", "note", "skipped"])
    );
    assert_eq!(fx.git(&["-C", "foo", "status", "--porcelain"]), "");
    assert!(!fx.exists("foo/.codex/config.toml"));
    assert!(fx.excluded().is_empty());
}

#[test]
fn another_index_does_not_hide_what_the_project_tracks() {
    let fx = Fresh::new();
    put(&fx.at(&format!("foo/{SETTINGS}")), "{}\n");
    fx.git(&["-C", "foo", "add", "-A"]);
    let mut command = fx.command("foo-local", &["link"]);
    let ran = Ran::of(command.env("GIT_INDEX_FILE", fx.at("other")));
    ran.says("skipped", &[SETTINGS, "tracks it"]);
    assert_eq!(fx.read(&format!("foo/{SETTINGS}")), "{}\n");
}

#[test]
fn a_path_that_a_gitignore_shows_is_not_written() {
    let fx = Fresh::new();
    put(&fx.at("foo/.gitignore"), "!/GEMINI.md\n");
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(1));
    ran.says("skipped", &["GEMINI.md", "another rule"]);
    assert!(!fx.exists("foo/GEMINI.md"));
    assert!(fx.exists("foo/.codex/config.toml"));
}

#[test]
fn what_a_later_gitignore_shows_goes() {
    let fx = Fresh::linked();
    let rules = "/.gitignore\n!/GEMINI.md\n!/.codex/config.toml\n";
    ignore(&fx, "foo", rules);
    assert_eq!(fx.untracked("foo"), ".codex/config.toml\nGEMINI.md");
    let (_, out, _) = fx.run("foo", &["doctor"]);
    let takes = "oss-sidecar link takes it away unless someone changed it, since !/.codex/";
    assert!(out.contains(takes), "{out}");
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("removed", &["GEMINI.md"]);
    ran.says("removed", &[".codex/config.toml"]);
    ran.says("skipped", &[".codex/config.toml", "another rule"]);
    ran.says("dropped", &[DENY]);
    assert_eq!(fx.untracked("foo"), "");
    assert!(fx.recorded().is_empty());

    ignore(&fx, "foo", "/.gitignore\n");
    assert_eq!(fx.link("foo", &[]).code, Some(0));
    fx.connected("foo", "foo-local");
}

#[test]
fn nothing_is_written_through_a_symlink() {
    let fx = Fresh::new();
    fs::create_dir(fx.at("elsewhere")).unwrap();
    symlink(fx.at("elsewhere"), fx.at("foo/.codex")).unwrap();
    symlink(fx.at("elsewhere"), fx.at("foo/.claude")).unwrap();
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(1));
    ran.says("foreign", &[".codex/", "not a directory"]);
    ran.says("skipped", &[".claude", "symlink"]);
    assert_eq!(fx.recorded(), ["GEMINI.md"]);

    fs::remove_file(fx.at("foo/.claude")).unwrap();
    fs::create_dir(fx.at("foo/.claude")).unwrap();
    put(&fx.at("elsewhere/settings"), "{}\n");
    let settings = fx.at(&format!("foo/{SETTINGS}"));
    symlink(fx.at("elsewhere/settings"), &settings).unwrap();
    fx.link("foo", &[]).says("skipped", &[SETTINGS]);
    assert_eq!(fx.read("elsewhere/settings"), "{}\n");

    fs::remove_dir_all(fx.at("foo/.claude")).unwrap();
    put(&fx.at("foo/.claude"), "not a directory\n");
    fx.link("foo", &[]).says("skipped", &[".claude"]);
    let left = fs::read_dir(fx.at("elsewhere")).unwrap().count();
    assert_eq!(left, 1);
}

#[test]
fn settings_that_do_not_read_are_left_alone() {
    let fx = Fresh::new();
    put(&fx.at(&format!("foo/{SETTINGS}")), "{bad");
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(1));
    ran.says("skipped", &[SETTINGS, "invalid JSON"]);
    assert_eq!(fx.read(&format!("foo/{SETTINGS}")), "{bad");
    assert!(fx.record().get("settings").is_none());
}

#[test]
fn what_could_not_be_written_is_not_recorded_as_the_tools() {
    let fx = Fresh::new();
    if fx.as_root() {
        return; // Root writes it all the same.
    }
    fx.chmod("foo/.git/info", 0o555);
    let ran = fx.link("foo-local", &[]);
    fx.chmod("foo/.git/info", 0o755);
    assert_eq!(ran.code, Some(2));
    assert!(ran.err.contains("info/exclude"), "{}", ran.err);
    // Only the sidecar it was writing for, which the next link takes out.
    let record = json!({"version": 2, "earlier": [fx.at("foo-local")]});
    assert_eq!(fx.record(), record);

    fs::create_dir(fx.at("foo/.claude")).unwrap();
    fx.chmod("foo/.claude", 0o555);
    let ran = fx.link("foo-local", &[]);
    fx.chmod("foo/.claude", 0o755);
    assert_eq!(ran.code, Some(2));
    ran.says("error", &[SETTINGS]);
    assert!(fx.record().get("settings").is_none());
    // So what the user puts there meanwhile is the user's.
    let theirs = json!({"permissions": {"deny": [DENY]}});
    put(&fx.at(&format!("foo/{SETTINGS}")), theirs.to_string());
    assert_eq!(fx.link("foo", &[]).code, Some(0));
    let added = json!({"additionalDirectories": [fx.at("foo-local")]});
    let before = fx.record();
    assert_eq!(before["settings"]["added"], added);
    // And a record that was there before stays as it was.
    let settings = fx.at(&format!("foo/{SETTINGS}"));
    put(&settings, "{}\n");
    fx.chmod("foo/.claude", 0o555);
    let ran = fx.link("foo", &[]);
    fx.chmod("foo/.claude", 0o755);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert_eq!(fx.record(), before);
}

#[test]
fn a_pointer_made_by_hand_is_reported() {
    let fx = Fresh::new();
    symlink(fx.at("foo-local/config.md"), fx.at("foo/CLAUDE.local.md")).unwrap();
    symlink(fx.at("home"), fx.at("foo/AGENTS.override.md")).unwrap();
    let ran = fx.link("foo-local", &[]);
    ran.says("legacy", &["CLAUDE.local.md", "AGENTS.md"]);
    assert!(!ran.lines.iter().any(|(_, m)| m.contains("override")));
}

#[test]
fn a_sidecar_without_its_config_is_reported() {
    let fx = Fresh::new();
    fs::remove_file(fx.at("foo-local/config.md")).unwrap();
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(1));
    ran.says("missing", &["foo-local/config.md"]);
}

// --- the tool's .codex/ ---------------------------------------------------------

#[test]
fn what_others_put_in_the_tools_codex_goes_into_the_sidecar() {
    let fx = Fresh::linked();
    put(&fx.at("foo/.codex/rules/x.rules"), "allow\n");
    for n in ["1", "2"] {
        put(&fx.at("foo/.codex/config.toml"), n);
        let ran = fx.link("foo", &[]);
        assert_eq!(ran.code, Some(0), "{ran:?}");
        ran.says("restored", &[".codex/config.toml"]);
        fx.connected("foo", "foo-local");
    }
    let moved = moved(&fx.at("foo-local")).unwrap();
    let [rules, first, second] = &moved[..] else {
        panic!("{moved:?}");
    };
    let read = |path: &str| fs::read_to_string(path).unwrap();
    assert_eq!(read(&format!("{rules}/x.rules")), "allow\n");
    assert_eq!((read(first), read(second)), ("1".into(), "2".into()));
    let status = fx.git(&["-C", "foo-local", "status", "--porcelain", "-uall"]);
    assert!(!status.contains(".state"), "{status}");
}

#[test]
fn a_codex_that_became_a_repository_of_its_own_stays_whole() {
    // With the tool's file, and without it.
    for held in [true, false] {
        let fx = Fresh::linked();
        let config = "foo/.codex/config.toml";
        fx.git(&["-C", "foo/.codex", "init", "-q"]);
        put(&fx.at("foo/.codex/a"), "a\n");
        if !held {
            fs::remove_file(fx.at(config)).unwrap();
        }
        let (_, out, _) = fx.run("foo", &["doctor"]);
        assert!(!out.contains("link moves it aside"), "{out}");
        let ran = fx.link("foo", &[]);
        assert_eq!(ran.code, Some(1), "{ran:?}");
        ran.says("foreign", &[".codex/: not the tool's; left alone"]);
        fx.unlink("foo", &[]);
        for name in [".git", "a"] {
            assert!(fx.exists(&format!("foo/.codex/{name}")));
        }
        assert_eq!(fx.exists(config), held);
    }
}

#[test]
fn a_copy_of_the_sidecars_config_is_not_the_users_draft() {
    let fx = Fresh::linked();
    let config = fx.read("foo-local/config.md");
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    put(&fx.at("foo/GEMINI.md"), config);
    let ran = fx.link("foo", &[]);
    ran.says("foreign", &["GEMINI.md", "do not add it to Git"]);
    assert!(!format!("{ran:?}").contains("git add -f"), "{ran:?}");
    let ran = fx.unlink("foo", &[]);
    ran.says("left", &["GEMINI.md", "do not add it to Git"]);
    assert_eq!(fx.untracked("foo"), "");
}

#[test]
fn nor_is_a_copy_of_an_earlier_sidecars_config() {
    let fx = Fresh::linked();
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    fs::copy(fx.at("foo-local/config.md"), fx.at("foo/GEMINI.md")).unwrap();
    let copied = Command::new("cp")
        .args(["-R", &fx.at("foo-local"), &fx.at("other-local")])
        .status();
    assert!(copied.unwrap().success());
    put(&fx.at("other-local/config.md"), "others\n");
    let ran = fx.link("other-local", &["../foo"]);
    ran.says("foreign", &["GEMINI.md", "do not add it to Git"]);
    let (_, out, _) = fx.run("foo", &["doctor"]);
    let advice = "git add -f";
    assert!(!format!("{ran:?}{out}").contains(advice), "{ran:?} {out}");
}

#[test]
fn without_a_place_in_the_sidecar_it_stays() {
    let fx = Fresh::linked();
    put(&fx.at("foo/.codex/config.toml"), "mine\n");
    let stays = |why: &str| {
        let ran = fx.link("foo", &[]);
        assert_eq!(ran.code, Some(1));
        ran.says("foreign", &[".codex/config.toml", why]);
        assert_eq!(fx.read("foo/.codex/config.toml"), "mine\n");
    };
    fs::create_dir(fx.at("outside")).unwrap();
    fs::create_dir(fx.at("foo-local/.state")).unwrap();
    symlink(fx.at("outside"), fx.at("foo-local/.state/moved")).unwrap();
    stays(".state/moved");
    assert_eq!(fs::read_dir(fx.at("outside")).unwrap().count(), 0);
    put(&fx.at("foo-local/.gitignore"), "");
    stays("add that to its .gitignore");
}

#[test]
fn the_config_moved_out_in_another_spelling_is_written_again() {
    let fx = Fresh::linked();
    let path = |name: &str| fx.at(&format!("foo/.codex/{name}"));
    fs::rename(path("config.toml"), path("Config.toml")).unwrap();
    let ran = fx.link("foo", &[]);
    ran.says("moved", &["Config.toml"]);
    ran.says("created", &[".codex/config.toml"]);
    fx.connected("foo", "foo-local");
}

#[test]
fn a_codex_that_cannot_be_read_stays_the_tools() {
    let fx = Fresh::linked();
    if fx.as_root() {
        return; // Root reads it all the same.
    }
    fx.chmod("foo/.codex", 0o000);
    let ran = fx.link("foo", &[]);
    fx.chmod("foo/.codex", 0o755);
    assert_eq!(ran.code, Some(2));
    ran.says("error", &[".codex/", "Permission denied"]);
    assert_eq!(fx.recorded(), [".codex", "GEMINI.md"]);
    assert_eq!(fx.link("foo", &[]).states(), ["ok"; 3]);
}

// --- settings with each worktree --------------------------------------------------

#[test]
fn settings_kept_with_each_worktree_deny_where_the_codex_is_the_tools() {
    let fx = Fresh::new();
    fx.worktree("wt");
    put(&fx.at("foo/.git/info/exclude"), "/.codex/\n");
    put(&fx.at("wt/.codex/config.toml"), "mine\n");
    // Claude Code does not share those of a checkout that is the home.
    let ran = fx.per_worktree("foo-local", &["link", "../foo"]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    assert!(fx.settings()["permissions"].get("deny").is_some());
    let theirs = fx.json(&format!("wt/{SETTINGS}"));
    let want = json!({"permissions": {"additionalDirectories": [fx.at("foo-local")]}});
    assert_eq!(theirs, want);
}

// --- shared files -----------------------------------------------------------------

#[test]
fn the_exclude_file_keeps_its_mode_and_its_place() {
    let fx = Fresh::new();
    let (exclude, real) = (fx.at("foo/.git/info/exclude"), fx.at("exclude"));
    fs::rename(&exclude, &real).unwrap();
    fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&real, &exclude).unwrap();
    assert_eq!(fx.link("foo-local", &[]).code, Some(0));
    assert!(fs::symlink_metadata(&exclude).unwrap().is_symlink());
    assert!(fx.read("exclude").contains("/GEMINI.md\n"));
    assert_eq!(mode(&real) & 0o777, 0o600);
}

#[test]
fn what_was_done_before_an_error_is_told() {
    let fx = Fresh::new();
    let exclude = fx.at("foo/.git/info/exclude");
    fs::remove_file(&exclude).unwrap();
    symlink(fx.at("gone/exclude"), &exclude).unwrap();
    let ran = fx.link("foo-local", &[]);
    assert_eq!((ran.code, ran.states()), (Some(2), vec!["set"]));
    assert!(ran.err.starts_with("oss-sidecar link: "), "{}", ran.err);
    assert!(ran.err.contains("info/exclude"), "{}", ran.err);
    assert!(!fx.exists("foo/GEMINI.md"));
}

#[test]
fn a_first_link_that_cannot_set_the_link_leaves_nothing() {
    let fx = Fresh::new();
    put(&fx.at("foo/.git/config.lock"), "");
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(!fx.exists("foo/.git/oss-sidecar/owned.json"));
    fs::remove_file(fx.at("foo/.git/config.lock")).unwrap();
    assert_eq!(fx.run("foo", &["guard", "pre-commit"]).0, Some(0));
}

#[test]
fn a_record_that_does_not_read_stops_it_before_it_changes_anything() {
    let fx = Fresh::new();
    fx.worktree("wt");
    put(&fx.at("foo/.git/worktrees/wt/oss-sidecar/owned.json"), "{");
    let ran = fx.link("foo-local", &[]);
    assert_eq!((ran.code, ran.lines.len()), (Some(2), 0));
    assert!(ran.err.contains("owned.json"), "{}", ran.err);
    assert_eq!(fx.config(), "");
    assert!(!fx.exists("foo/GEMINI.md"));
}

// --- someone else at the same time --------------------------------------------------

#[test]
fn what_someone_makes_right_before_the_write_stays() {
    let fx = Fresh::new();
    let first = before_writing("GEMINI.md", "echo mine > GEMINI.md");
    let ran = fx.link_with("foo-local", &[], &first);
    assert_eq!(ran.code, Some(2));
    ran.says("error", &["GEMINI.md", "someone else made it"]);
    assert_eq!(fx.read("foo/GEMINI.md"), "mine\n");
    assert_eq!(fx.recorded(), [".codex"]);

    let fx = Fresh::new();
    let make = "mkdir .codex; echo mine > .codex/config.toml";
    let first = before_writing(".codex/config.toml", make);
    let ran = fx.link_with("foo-local", &[], &first);
    assert_eq!(ran.code, Some(2));
    ran.says("error", &[".codex/", "someone else made it"]);
    assert_eq!(fx.read("foo/.codex/config.toml"), "mine\n");
    assert_eq!(fx.recorded(), ["GEMINI.md"]);
}

#[test]
fn a_config_edited_or_removed_right_before_the_write_is_not_lost() {
    let path = ".codex/config.toml";
    let fx = Fresh::moved();
    let first = before_writing(path, "echo edited > .codex/config.toml");
    let ran = fx.link_with("elsewhere", &["../foo"], &first);
    ran.says("moved", &["config.toml"]);
    fx.connected("foo", "elsewhere");
    let [edited] = &moved(&fx.at("elsewhere")).unwrap()[..] else {
        panic!("{ran:?}");
    };
    assert_eq!(fs::read_to_string(edited).unwrap(), "edited\n");

    // While another file is on its way into the sidecar.
    let fx = Fresh::moved();
    put(&fx.at("foo/.codex/a.toml"), "mine\n");
    let first = before_writing(".state/", "echo edited > ../foo/.codex/config.toml");
    fx.link_with("elsewhere", &["../foo"], &first);
    fx.connected("foo", "elsewhere");
    let moved = moved(&fx.at("elsewhere")).unwrap().into_iter();
    let moved = moved.map(|path| fs::read_to_string(path).unwrap());
    assert_eq!(moved.collect::<Vec<_>>(), ["mine\n", "edited\n"]);

    let fx = Fresh::moved();
    let first = before_writing(path, "rm .codex/config.toml");
    let ran = fx.link_with("elsewhere", &["../foo"], &first);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.connected("foo", "elsewhere");
}

#[test]
fn an_entry_someone_else_adds_right_before_the_write_is_theirs() {
    let fx = Fresh::new();
    let theirs = format!(r#"{{"model": "x", "permissions": {{"deny": ["{DENY}"]}}}}"#);
    put(&fx.at("theirs"), theirs);
    let script = format!("mkdir .claude; cat ../theirs > {SETTINGS}");
    let first = before_writing(SETTINGS, &script);
    let ran = fx.link_with("foo-local", &[], &first);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(fx.settings()["model"], "x");
    let record = fx.record();
    let added = json!({"additionalDirectories": [fx.at("foo-local")]});
    assert_eq!(
        record["settings"],
        json!({"added": added, "created": false})
    );
}

#[test]
fn the_link_moves_only_once_the_place_it_named_is_recorded() {
    let fx = Fresh::linked();
    if fx.as_root() {
        return; // Root writes it all the same.
    }
    let old = fx.at("foo-local");
    fs::remove_file(fx.at("foo/.git/oss-sidecar/owned.json")).unwrap();
    fx.move_sidecar("elsewhere");
    fx.chmod("foo/.git/oss-sidecar", 0o555);
    let ran = fx.link("elsewhere", &["../foo"]);
    fx.chmod("foo/.git/oss-sidecar", 0o755);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(ran.err.contains("owned.json"), "{}", ran.err);
    // So the next one still learns of it.
    let linked = fx.git(&["-C", "foo", "config", "oss-sidecar.store"]);
    assert_eq!(linked.trim(), old);
    fx.link("elsewhere", &["../foo"]);
    assert_eq!(fx.record()["earlier"], json!([old]));
}

#[test]
fn nothing_is_made_that_could_not_be_recorded_first() {
    for path in ["GEMINI.md", ".codex/config.toml", SETTINGS] {
        let fx = Fresh::new();
        if fx.as_root() {
            return; // Root writes it all the same.
        }
        let first = before_writing(path, "chmod 555 .git/oss-sidecar");
        let ran = fx.link_with("foo-local", &[], &first);
        fx.chmod("foo/.git/oss-sidecar", 0o755);
        assert_eq!(ran.code, Some(2), "{path}: {ran:?}");
        assert!(ran.err.contains("owned.json"), "{path}: {}", ran.err);
        let (item, _) = path.split_once('/').unwrap_or((path, ""));
        assert!(!fx.exists(&format!("foo/{item}")), "{path}");
    }
}

#[test]
fn a_path_that_becomes_the_projects_right_before_the_write_is_not_written() {
    let fx = Fresh::new();
    let rules = before_writing(SETTINGS, "printf '!settings.local.json\\n' > .gitignore");
    let ran = fx.link_with("foo-local", &[], &rules);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("skipped", &[SETTINGS, "another rule"]);
    assert!(!fx.exists("foo/.claude"));
}

#[test]
fn the_link_is_read_again_under_the_lock() {
    let fx = Fresh::linked();
    // As an unlink does that ends while this waits for the lock.
    let first = "case \"$*\" in *--git-common-dir) \
                 PATH=/usr/bin:/bin:${0%/*}/../bin; \
                 git config --unset oss-sidecar.store;; esac";
    let ran = fx.link_with("foo", &[], first);
    assert_eq!((ran.code, ran.lines.len()), (Some(2), 0), "{ran:?}");
    assert!(ran.err.contains("not linked yet"), "{}", ran.err);
}

// --- after a call that was cut off ----------------------------------------------------

#[test]
fn a_pending_record_takes_nothing_of_others() {
    let fx = Fresh::new();
    let gemini = json!({"target": "x"});
    fx.set_record(&json!({"version": 2, "gemini": gemini, "codex": {}}));
    put(&fx.at("foo/.codex/config.toml"), "model = 'mine'\n");
    symlink("/elsewhere", fx.at("foo/GEMINI.md")).unwrap();
    let ran = fx.link("foo-local", &[]);
    ran.says("foreign", &["GEMINI.md"]);
    ran.says("foreign", &[".codex/"]);
    assert_eq!(fx.read("foo/.codex/config.toml"), "model = 'mine'\n");
    let target = fs::read_link(fx.at("foo/GEMINI.md")).unwrap();
    assert_eq!(target.to_str(), Some("/elsewhere"));
    assert!(fx.recorded().is_empty());
}

#[test]
fn items_left_pending_follow_a_sidecar_that_moved() {
    let fx = Fresh::linked();
    // As a link cut off once it had made them leaves the record.
    let mut record = fx.record();
    record["codex"].as_object_mut().unwrap().remove("sha256");
    fx.set_record(&record);
    fx.move_sidecar("elsewhere");
    let ran = fx.link("elsewhere", &["../foo"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    // Whose the file is was not recorded yet, so it is kept.
    ran.says("moved", &[".codex/config.toml", "elsewhere/.state/moved/"]);
    fx.connected("foo", "elsewhere");
}

#[test]
fn a_config_written_in_part_is_made_again() {
    let fx = Fresh::new();
    if fx.as_root() {
        return; // Root writes it all the same.
    }
    // The directory that it makes cannot be written to, so it stops there.
    // What else it makes is there already.
    put(&fx.at("foo/.git/oss-sidecar/lock"), "");
    fs::create_dir(fx.at("foo/.claude")).unwrap();
    let mut command = Command::new("/bin/sh");
    let script = "umask 0222; exec \"$0\" link ../foo";
    command.args(["-c", script, env!("CARGO_BIN_EXE_oss-sidecar")]);
    let ran = Ran::of(fx.isolated(command).current_dir(fx.at("foo-local")));
    assert_eq!(ran.code, Some(2), "{ran:?}");
    ran.says("error", &[".codex/", "Permission denied"]);
    // Without a digest until the file is there, but known by the directory.
    let codex = &fx.record()["codex"];
    assert!(codex["directory"]["ino"].is_number(), "{codex}");
    assert!(codex.get("sha256").is_none(), "{codex}");
    // The directory is the tool's, and so is the rule that guards it.
    assert_eq!(fx.settings()["permissions"]["deny"], json!([DENY]));
    fx.chmod(&format!("foo/{SETTINGS}"), 0o644);
    fx.chmod("foo/.codex", 0o755);
    put(&fx.at("foo/.codex/config.toml"), "[sandbox_wo");
    let ran = fx.link("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx.connected("foo", "foo-local");
}

/// Moves the sidecar and cuts the link to its new place off at every call to
/// Git that is `first` or every `step`-th after it. Returns how many calls
/// there were to cut off at.
fn cut_off(first: usize, step: usize) -> usize {
    let fx = Fresh::linked();
    let mut names = ["foo-local", "elsewhere"];
    let mut at = first;
    loop {
        let [old, new] = names;
        fs::rename(fx.at(old), fx.at(new)).unwrap();
        put(&fx.at("foo/leak"), format!("see {}\n", fx.at(old)));
        fx.git(&["-C", "foo", "add", "leak"]);
        let ran = fx.link_with(new, &["../foo"], &cut_at(at));
        if ran.code.is_some() {
            assert_eq!(ran.code, Some(0), "{ran:?}");
            return at;
        }
        // The old path is still in the items, so it must not get out.
        let guard = fx.run("foo", &["guard", "pre-commit"]);
        assert_eq!(guard.0, Some(1), "cut off at {at}: {guard:?}");
        let whys = ["path", "link has not verified", "link verified"];
        let told = whys.iter().any(|why| guard.2.contains(why));
        assert!(told, "cut off at {at}: {guard:?}");
        fx.git(&["-C", "foo", "rm", "-q", "-f", "leak"]);

        let again = fx.link(new, &["../foo"]);
        assert_eq!(again.code, Some(0), "cut off at {at}: {again:?}");
        assert!(!again.states().contains(&"moved"), "{again:?}");
        fx.connected("foo", new);
        let guard = fx.run("foo", &["guard", "pre-commit"]);
        assert_eq!(guard.0, Some(0), "cut off at {at}: {guard:?}");
        let record = fx.record();
        let added = &record["settings"]["added"];
        let want = json!({"additionalDirectories": [fx.at(new)], "deny": [DENY]});
        assert_eq!(added, &want, "cut off at {at}");
        names = [new, old];
        at += step;
    }
}

#[test]
fn cut_off_anywhere_it_goes_on_and_the_guard_watches_meanwhile() {
    cut_off_everywhere(cut_off, 15);
}

#[test]
fn git_may_fetch_what_it_needs() {
    let fx = Fresh::new();
    let mut link = fx.link_command("foo-local", &[]);
    let calls = fx.git_calls(&mut link, "${GIT_NO_LAZY_FETCH-unset}");
    assert!(calls.lines().all(|call| call == "unset"), "{calls}");
}

#[test]
fn a_codex_that_becomes_a_repository_of_its_own_meanwhile_stays_whole() {
    let fx = Fresh::linked();
    put(&fx.at("foo/.codex/a"), "a\n");
    let (git, codex) = (fx.at("bin/git"), fx.at("foo/.codex"));
    let first = before_writing(".codex/config.toml", &format!("'{git}' init -q '{codex}'"));
    let ran = fx.link_with("foo", &[], &first);
    assert_ne!(ran.code, Some(0), "{ran:?}");
    ran.says("foreign", &["became a Git repository of its own"]);
    for name in [".git", "a", "config.toml"] {
        assert!(fx.exists(&format!("foo/.codex/{name}")), "{name}");
    }
}

#[test]
fn a_repository_in_another_case_is_one_where_the_file_system_ignores_it() {
    let fx = Fresh::linked();
    fx.git(&["-C", "foo/.codex", "init", "-q"]);
    fs::rename(fx.at("foo/.codex/.git"), fx.at("foo/.codex/x")).unwrap();
    fs::rename(fx.at("foo/.codex/x"), fx.at("foo/.codex/.GIT")).unwrap();
    if fx.exists("foo/.codex/.git") {
        let ran = fx.link("foo", &[]);
        ran.says("foreign", &[".codex/: not the tool's; left alone"]);
        assert!(fx.exists("foo/.codex/.git/HEAD"));
    }
}

#[test]
fn a_config_unread_in_a_repository_of_its_own_keeps_its_record() {
    let fx = Fresh::linked();
    if fx.as_root() {
        return; // Root reads it all the same.
    }
    fx.git(&["-C", "foo/.codex", "init", "-q"]);
    fx.chmod("foo/.codex/config.toml", 0);
    let ran = fx.link("foo", &[]);
    fx.chmod("foo/.codex/config.toml", 0o600);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    ran.says("error", &[".codex/: Permission denied"]);
    assert_eq!(fx.recorded(), [".codex", "GEMINI.md"]);
    assert_eq!(fx.settings()["permissions"]["deny"], json!([DENY]));
    // Once it reads, nothing is said of a pattern that its Git does not go by.
    let ran = fx.link("foo", &[]);
    let told = ran.lines.iter().find(|(state, _)| state == "foreign");
    let (_, told) = told.unwrap();
    assert!(told.contains("it leads to the sidecar") && !told.contains("Git ignores"));
}

#[test]
fn a_link_that_names_no_sidecar_is_none_of_before() {
    for store in ["", "/", "//"] {
        let fx = Fresh::new();
        put(&fx.at("foo/GEMINI.md"), "see /usr\n");
        fx.git(&["-C", "foo", "config", "oss-sidecar.store", store]);
        // As a version before this one kept it.
        let record = format!(r#"{{"version": 2, "earlier": ["{store}"]}}"#);
        put(&fx.at("foo/.git/oss-sidecar/owned.json"), record);
        let ran = fx.link("foo-local", &[]);
        assert_eq!(ran.code, Some(1), "{ran:?}");
        assert!(!fx.excluded().contains(&"/GEMINI.md".to_owned()));
    }
}

#[test]
fn a_file_with_more_than_a_record_is_not_taken_for_one() {
    let fx = Fresh::new();
    let theirs = r#"{"version": 2, "memo": "mine"}"#;
    put(&fx.at("foo/.git/oss-sidecar/owned.json"), theirs);
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(ran.err.contains("memo"), "{ran:?}");
    assert_eq!(fx.read("foo/.git/oss-sidecar/owned.json"), theirs);
}

#[test]
fn the_checkouts_own_file_is_no_copy_of_a_sidecars() {
    let fx = Fresh::linked();
    fx.move_sidecar("bar-local");
    assert_eq!(fx.link("bar-local", &[]).code, Some(0));
    let gemini = fx.at("foo/GEMINI.md");
    fs::remove_file(&gemini).unwrap();
    put(&gemini, "draft\n");
    // Another use of the place where the sidecar was.
    fs::create_dir(fx.at("foo-local")).unwrap();
    symlink(&gemini, fx.at("foo-local/config.md")).unwrap();
    let exclude = fx.read("foo/.git/info/exclude").replace("/GEMINI.md\n", "");
    put(&fx.at("foo/.git/info/exclude"), exclude);
    let ran = fx.link("foo", &[]);
    let told = ran.lines.iter().find(|(state, _)| state == "foreign");
    assert!(!told.unwrap().1.contains("leads to the sidecar"), "{ran:?}");
    assert_eq!(fx.untracked("foo"), "GEMINI.md");
}

#[test]
fn a_file_that_cannot_be_compared_with_the_sidecars_is_told_as_unknown() {
    let fx = Fresh::new();
    if fx.as_root() {
        return; // Root reads it all the same.
    }
    fs::copy(fx.at("foo-local/config.md"), fx.at("foo/GEMINI.md")).unwrap();
    fx.chmod("foo-local/config.md", 0);
    let ran = fx.link("foo-local", &[]);
    fx.chmod("foo-local/config.md", 0o644);
    let parts = [
        "GEMINI.md: not the tool's",
        "foo-local/config.md: Permission denied",
        "see that it is no copy",
    ];
    ran.says("foreign", &parts);
}

#[test]
fn a_symlink_in_place_of_the_projects_codex_has_no_file_of_the_sidecars_moved() {
    let fx = Fresh::new();
    symlink("src", fx.at("foo/.codex")).unwrap();
    fx.git(&["-C", "foo", "add", ".codex"]);
    fs::remove_file(fx.at("foo/.codex")).unwrap();
    symlink(fx.at("foo-local"), fx.at("foo/.codex")).unwrap();
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("note", &["foo/.codex/: the project tracks it"]);
}

#[test]
fn a_directory_of_the_users_for_the_tools_files_keeps_its_permissions() {
    let fx = Fresh::new();
    fs::create_dir(fx.at("shared")).unwrap();
    fx.chmod("shared", 0o775);
    symlink(fx.at("shared"), fx.at("foo/.git/oss-sidecar")).unwrap();
    assert_eq!(fx.link("foo-local", &[]).code, Some(0));
    assert_eq!(mode(&fx.at("shared")), 0o775);
    fx.connected("foo", "foo-local");
}

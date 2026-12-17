//! `link` on a real clone and its sidecar: what it writes, what it leaves
//! alone, and how it goes on after it was cut off.

mod support;

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::process::Command;

use oss_sidecar::base::json::{self, Value};
use serde_json::json;
use support::linked::{IDENTITY, Linked, put, told};
use support::{mode, names};

const SETTINGS: &str = ".claude/settings.local.json";
const DENY: &str = "Edit(/.codex/**)";

/// The checkout `foo`, not linked yet, beside its sidecar `foo-local`.
struct Fresh(Linked);

impl std::ops::Deref for Fresh {
    type Target = Linked;
    fn deref(&self) -> &Linked {
        &self.0
    }
}

/// What a run of `link` came to.
#[derive(Debug)]
struct Ran {
    code: Option<i32>,
    /// The state and message of each finding, without Codex's trust.
    lines: Vec<(String, String)>,
    err: String,
}

impl Ran {
    fn of(command: &mut Command) -> Ran {
        let (code, out, err) = told(command);
        let lines = out.lines().map(|line| {
            let (state, message) = line.split_once(' ').unwrap();
            (state.to_owned(), message.trim_start().to_owned())
        });
        let lines = lines.filter(|(_, message)| !message.starts_with("codex: "));
        Ran {
            code,
            lines: lines.collect(),
            err,
        }
    }

    fn states(&self) -> Vec<&str> {
        self.lines.iter().map(|(state, _)| state.as_str()).collect()
    }

    /// Asserts that a finding of `state` has each of `parts` in its message.
    fn says(&self, state: &str, parts: &[&str]) {
        let holds = |(s, message): &(String, String)| {
            s == state && parts.iter().all(|part| message.contains(part))
        };
        assert!(
            self.lines.iter().any(holds),
            "no {state} {parts:?} in {self:?}"
        );
    }
}

impl Fresh {
    fn new() -> Fresh {
        let fx = Linked::unlinked();
        put(&fx.at("foo-local/config.md"), "rules\n");
        put(&fx.at("foo-local/.gitignore"), "/.state/\n");
        Fresh(fx)
    }

    fn linked() -> Fresh {
        let fx = Fresh::new();
        assert_eq!(fx.link("foo-local", &[]).code, Some(0));
        fx
    }

    /// Linked, and then the sidecar moved to `elsewhere`.
    fn moved() -> Fresh {
        let fx = Fresh::linked();
        fx.move_sidecar("elsewhere");
        fx
    }

    /// The command line of `link` with `args` in `cwd`.
    fn link_command(&self, cwd: &str, args: &[&str]) -> Command {
        self.command(cwd, &[&["link"], args].concat())
    }

    /// Runs `link` with `args` in `cwd`.
    fn link(&self, cwd: &str, args: &[&str]) -> Ran {
        Ran::of(&mut self.link_command(cwd, args))
    }

    /// Whether the tests run as root, whom permissions do not stop.
    fn as_root(&self) -> bool {
        fs::metadata(self.at("foo")).unwrap().uid() == 0
    }

    fn chmod(&self, path: &str, mode: u32) {
        fs::set_permissions(self.at(path), fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Runs `link` in `cwd` with a Git that first runs the shell line `first`.
    fn link_with(&self, cwd: &str, args: &[&str], first: &str) -> Ran {
        let git = self.git_after("wrapped", first);
        let ran = Ran::of(self.link_command(cwd, args).env("PATH", &git));
        fs::remove_dir_all(git).unwrap();
        ran
    }

    /// Moves the sidecar to `name`, and returns its new path.
    fn move_sidecar(&self, name: &str) -> String {
        fs::rename(self.at("foo-local"), self.at(name)).unwrap();
        self.at(name)
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.at(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn exists(&self, path: &str) -> bool {
        fs::symlink_metadata(self.at(path)).is_ok()
    }

    fn json(&self, path: &str) -> Value {
        json::loads_text(self.read(path).as_bytes()).unwrap()
    }

    fn record(&self) -> Value {
        self.json("foo/.git/oss-sidecar/owned.json")
    }

    /// The paths of the items in the main worktree's record.
    fn recorded(&self) -> Vec<String> {
        let record = self.record();
        let paths = record["items"].as_array().unwrap().iter();
        let mut paths: Vec<_> = paths
            .map(|item| item["path"].as_str().unwrap().to_owned())
            .collect();
        paths.sort();
        paths
    }

    fn set_record(&self, record: &Value) {
        put(
            &self.at("foo/.git/oss-sidecar/owned.json"),
            record.to_string(),
        );
    }

    /// The tool's own keys in the clone's config.
    fn config(&self) -> String {
        let args = ["-C", "foo", "config", "--local", "--list"];
        let all = self.git(&args);
        let ours = all.lines().filter(|line| line.starts_with("oss-sidecar."));
        ours.collect::<Vec<_>>().join("\n")
    }

    fn excluded(&self) -> Vec<String> {
        let text = self.read("foo/.git/info/exclude");
        let lines = text.lines().skip_while(|line| !line.starts_with("# >>>"));
        let patterns = lines.filter(|line| line.starts_with('/'));
        patterns.map(str::to_owned).collect()
    }

    /// The content of the tool's `config.toml` for the sidecar at `store`.
    fn codex(&self, store: &str) -> String {
        format!("[sandbox_workspace_write]\nwritable_roots = [\"{store}\"]\n")
    }

    /// Asserts that the items in `worktree` are the tool's, for `sidecar`,
    /// and that Git shows nothing.
    fn connected(&self, worktree: &str, sidecar: &str) {
        let store = self.at(sidecar);
        let target = fs::read_link(self.at(&format!("{worktree}/GEMINI.md"))).unwrap();
        assert_eq!(target.to_str(), Some(format!("{store}/config.md").as_str()));
        let files = names(&self.at(&format!("{worktree}/.codex")));
        assert_eq!(files, ["config.toml"]);
        let config = self.read(&format!("{worktree}/.codex/config.toml"));
        assert_eq!(config, self.codex(&store));
        let status = self.git(&["-C", worktree, "status", "--porcelain"]);
        assert_eq!(status, "");
    }

    fn settings(&self) -> Value {
        self.json(&format!("foo/{SETTINGS}"))
    }

    fn commit(&self, message: &str) {
        let args = ["-C", "foo", "commit", "-q", "--allow-empty", "-m", message];
        self.git(&[&IDENTITY[..], &args].concat());
    }

    fn worktree(&self, name: &str) {
        let path = format!("../{name}");
        let args = ["-C", "foo", "worktree", "add", "-q", "--orphan", &path];
        self.git(&args);
    }
}

/// The entry of the record `record` for the settings of the worktree with
/// the Git directory `git_dir`.
fn shared<'r>(record: &'r Value, git_dir: &str) -> &'r Value {
    let id = format!("settings:{git_dir}");
    let entries = record["shared"].as_array().unwrap();
    let entry = entries.iter().find(|entry| entry["id"] == id.as_str());
    entry.unwrap_or_else(|| panic!("no {id} in {record}"))
}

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
    let patterns = ["/GEMINI.md", "/.codex/", "/.claude/settings.local.json"];
    assert_eq!(fx.excluded(), patterns);

    let record = fx.record();
    assert_eq!(record["store"], json!(store));
    assert_eq!(fx.recorded(), [".codex", "GEMINI.md"]);
    let items = record["items"].as_array().unwrap();
    assert!(items.iter().all(|item| item["state"] == "done"));
    assert_eq!(shared(&record, &fx.at("foo/.git"))["added"], permissions);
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
    assert_eq!(fx.excluded(), ["/GEMINI.md", "/.codex/"]);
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
fn the_main_worktree_of_a_separate_git_directory_is_found_from_itself() {
    let fx = Fresh::new();
    fs::remove_dir_all(fx.at("foo")).unwrap();
    fx.git(&["init", "-q", "--separate-git-dir", "meta", "foo"]);
    let url = "https://github.com/example/foo.git";
    fx.git(&["-C", "foo", "remote", "add", "origin", url]);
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
    let added = &shared(&record, &fx.at("foo/.git"))["added"]["additionalDirectories"];
    assert_eq!(added, &json!([store]));
    // Only the guard still has to know the old place.
    assert_eq!(record["earlier"], json!([fx.at("foo-local")]));
    assert_eq!(record.to_string().matches("foo-local").count(), 1);
}

#[test]
fn the_guard_still_stops_what_could_not_follow_the_sidecar() {
    let fx = Fresh::linked();
    put(&fx.at("foo/.gitignore"), "!/GEMINI.md\n");
    fx.move_sidecar("elsewhere");
    let ran = fx.link("elsewhere", &["../foo"]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    fx.git(&["-C", "foo", "add", "-A"]);
    let (code, _, err) = fx.run("foo", &["guard", "pre-commit"]);
    assert_eq!(code, Some(1), "{err}");
    let why = format!("the sidecar's earlier path '{}'", fx.at("foo-local"));
    assert!(err.contains(&why), "{err}");
}

#[test]
fn the_guard_knows_a_sidecar_that_a_link_cut_off_was_writing_for() {
    let fx = Fresh::moved();
    let cut = before_writing(SETTINGS, "kill -9 $PPID; exit");
    assert_eq!(fx.link_with("elsewhere", &["../foo"], &cut).code, None);
    fs::rename(fx.at("elsewhere"), fx.at("third")).unwrap();
    put(&fx.at("foo/.gitignore"), "!/GEMINI.md\n");
    let ran = fx.link("third", &["../foo"]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    let target = fs::read_link(fx.at("foo/GEMINI.md")).unwrap();
    assert!(target.starts_with(fx.at("elsewhere")), "{target:?}");
    fx.git(&["-C", "foo", "add", "-A"]);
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
    assert_eq!(record["shared"].as_array().unwrap().len(), 2, "{record}");
    let entry = shared(&record, &fx.at("new/foo/.git"));
    assert_eq!(entry["added"], permissions);
    assert_eq!(entry["file"], json!(fx.at(&format!("new/foo/{SETTINGS}"))));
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
fn the_name_is_let_pass_only_when_asked() {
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
    let ran = fx.link("foo", &[]);
    ran.says(
        "unset",
        &["checks the name foo-local again", "--allow-name"],
    );
    assert!(!allowed());
    assert!(!fx.link("foo", &[]).states().contains(&"unset"));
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
    assert!(trust().unwrap().contains(&format!("{foo} is not trusted")));
    let trusted = format!("[projects.\"{foo}\"]\ntrust_level = \"trusted\"\n");
    put(&fx.at("home/.codex/config.toml"), trusted);
    assert!(trust().unwrap().contains(&format!("{foo} is trusted")));
    put(&fx.at("home/.codex/config.toml"), "{");
    assert!(trust().unwrap().contains("is not known"));
}

// --- which checkout -----------------------------------------------------------

#[test]
fn a_search_that_does_not_settle_it_says_what_to_run() {
    let fx = Fresh::new();
    let url = "https://github.com/example/foo.git";
    let other = "ghq/github.com/example/foo";
    let other = fx.clone(other, Some(url));
    fx.ghq(&fx.at("ghq"), &[&other]);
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
    let want = "ghq is not installed; looked only beside the sidecar\n\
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
    let ran = fx.link_with("foo-local", &[], "echo git version 2.44.1; exit");
    assert_eq!(ran.code, Some(2));
    assert!(ran.err.contains("needs Git 2.45"), "{}", ran.err);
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
fn what_is_as_the_tool_makes_it_is_used_but_not_its_own() {
    let fx = Fresh::new();
    let store = fx.at("foo-local");
    symlink(format!("{store}/config.md"), fx.at("foo/GEMINI.md")).unwrap();
    put(&fx.at("foo/.codex/config.toml"), fx.codex(&store));
    let permissions = json!({"allow": ["Bash(ls)"], "additionalDirectories": [store]});
    let theirs = json!({"permissions": permissions, "model": "x"});
    put(
        &fx.at("foo/.claude/settings.local.json"),
        theirs.to_string(),
    );
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("used", &["GEMINI.md"]);
    ran.says("used", &[".codex/"]);
    assert!(fx.recorded().is_empty());
    assert_eq!(fx.settings(), theirs);
    let record = fx.record();
    let shared = record["shared"].as_array().unwrap();
    assert_eq!(shared.len(), 1, "{record}");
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
        (Some(1), vec!["set", "skipped", "skipped", "skipped"])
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
    ran.says("skipped", &["GEMINI.md", ".gitignore"]);
    assert!(!fx.exists("foo/GEMINI.md"));
    assert!(fx.exists("foo/.codex/config.toml"));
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
    fx.link("foo", &[]).says("foreign", &[".claude"]);
    let left = fs::read_dir(fx.at("elsewhere")).unwrap().count();
    assert_eq!(left, 1);
}

#[test]
fn settings_that_do_not_read_are_left_alone() {
    let fx = Fresh::new();
    put(&fx.at(&format!("foo/{SETTINGS}")), "{bad");
    let ran = fx.link("foo-local", &[]);
    assert_eq!(ran.code, Some(1));
    ran.says("error", &[SETTINGS, "invalid JSON"]);
    assert_eq!(fx.read(&format!("foo/{SETTINGS}")), "{bad");
    assert!(!fx.record().to_string().contains("settings:"));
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
    assert!(!fx.exists("foo/.git/oss-sidecar/owned.json"));

    fs::create_dir(fx.at("foo/.claude")).unwrap();
    fx.chmod("foo/.claude", 0o555);
    let ran = fx.link("foo-local", &[]);
    fx.chmod("foo/.claude", 0o755);
    assert_eq!(ran.code, Some(2));
    ran.says("error", &[SETTINGS]);
    assert!(!fx.record().to_string().contains("settings:"));
    // So what the user puts there meanwhile is the user's.
    let theirs = json!({"permissions": {"deny": [DENY]}});
    put(&fx.at(&format!("foo/{SETTINGS}")), theirs.to_string());
    assert_eq!(fx.link("foo", &[]).code, Some(0));
    let added = json!({"additionalDirectories": [fx.at("foo-local")]});
    let before = fx.record();
    assert_eq!(shared(&before, &fx.at("foo/.git"))["added"], added);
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
    let record = fx.record();
    let moved = record["moved"].as_array().unwrap().iter();
    let moved: Vec<&str> = moved.map(|path| path.as_str().unwrap()).collect();
    let [rules, first, second] = moved[..] else {
        panic!("{moved:?}");
    };
    assert!(rules.starts_with(&fx.at("foo-local/.state/moved/")));
    let read = |path: &str| fs::read_to_string(path).unwrap();
    assert_eq!(read(&format!("{rules}/x.rules")), "allow\n");
    assert_eq!((read(first), read(second)), ("1".into(), "2".into()));
    let status = fx.git(&["-C", "foo-local", "status", "--porcelain", "-uall"]);
    assert!(!status.contains(".state"), "{status}");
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
    put(&fx.at("wt/.codex/config.toml"), "mine\n");
    let link = |fx: &Fresh| {
        // Claude Code does not share those of a checkout that is the home.
        let mut command = fx.command("foo-local", &["link", "../foo"]);
        Ran::of(command.env("HOME", fx.at("foo")))
    };
    assert_eq!(link(&fx).code, Some(1));
    assert!(fx.settings()["permissions"].get("deny").is_some());
    let theirs = fx.json(&format!("wt/{SETTINGS}"));
    let want = json!({"permissions": {"additionalDirectories": [fx.at("foo-local")]}});
    assert_eq!(theirs, want);
    // With the worktree goes what the record says of its settings.
    let entries = |fx: &Fresh| fx.record()["shared"].as_array().unwrap().len();
    assert_eq!(entries(&fx), 3);
    fx.git(&["-C", "foo", "worktree", "remove", "--force", "../wt"]);
    assert_eq!(link(&fx).code, Some(0));
    assert_eq!(entries(&fx), 2);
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

/// A shell line that runs `script` once, when Git is asked for the last time
/// about `path` alone, right before the tool writes there.
fn before_writing(path: &str, script: &str) -> String {
    format!(
        "case \"$*\" in *'check-ignore -- {path}') [ -e \"$0.done\" ] || \
         {{ : > \"$0.done\"; PATH=/usr/bin:/bin; {script}; }};; esac"
    )
}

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
    let first = before_writing(".codex/ .codex/config.toml", make);
    let ran = fx.link_with("foo-local", &[], &first);
    assert_eq!(ran.code, Some(2));
    ran.says("error", &[".codex/", "someone else made it"]);
    assert_eq!(fx.read("foo/.codex/config.toml"), "mine\n");
    assert_eq!(fx.recorded(), ["GEMINI.md"]);
}

#[test]
fn a_config_edited_or_removed_right_before_the_write_is_not_lost() {
    let path = ".codex/ .codex/config.toml";
    let fx = Fresh::moved();
    let first = before_writing(path, "echo edited > .codex/config.toml");
    let ran = fx.link_with("elsewhere", &["../foo"], &first);
    ran.says("moved", &["config.toml"]);
    fx.connected("foo", "elsewhere");
    let moved = fx.record()["moved"][0].as_str().unwrap().to_owned();
    assert_eq!(fs::read_to_string(moved).unwrap(), "edited\n");

    // While another file is on its way into the sidecar.
    let fx = Fresh::moved();
    put(&fx.at("foo/.codex/a.toml"), "mine\n");
    let first = before_writing(".state/", "echo edited > ../foo/.codex/config.toml");
    fx.link_with("elsewhere", &["../foo"], &first);
    fx.connected("foo", "elsewhere");
    let record = fx.record();
    let moved = record["moved"].as_array().unwrap().iter();
    let moved = moved.map(|path| fs::read_to_string(path.as_str().unwrap()).unwrap());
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
    let entry = shared(&record, &fx.at("foo/.git"));
    let added = json!({"additionalDirectories": [fx.at("foo-local")]});
    assert_eq!(entry["added"], added);
    assert_eq!(entry.get("created_file"), None);
    assert_eq!(entry.get("created_dir"), None);
}

#[test]
fn a_path_that_becomes_the_projects_right_before_the_write_is_not_written() {
    let fx = Fresh::new();
    let rules = before_writing(SETTINGS, "printf '!settings.local.json\\n' > .gitignore");
    let ran = fx.link_with("foo-local", &[], &rules);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.says("skipped", &[SETTINGS, ".gitignore"]);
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
    let items = json!([
        {"path": ".codex", "kind": "codex", "state": "pending"},
        {"path": "GEMINI.md", "kind": "symlink", "target": "x", "state": "pending"},
    ]);
    fx.set_record(&json!({"version": 1, "items": items}));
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
    let mut record = fx.record();
    for item in record["items"].as_array_mut().unwrap() {
        item["state"] = "pending".into();
        let item = item.as_object_mut().unwrap();
        item.retain(|key, _| !["dev", "ino", "birth", "sha256"].contains(&key.as_str()));
    }
    fx.set_record(&record);
    fx.move_sidecar("elsewhere");
    let ran = fx.link("elsewhere", &["../foo"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(!ran.states().contains(&"moved"));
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
        let cut = format!(
            "n=0; [ -f \"$0.calls\" ] && read -r n < \"$0.calls\"; n=$((n + 1)); \
             echo $n > \"$0.calls\"; [ $n = {at} ] && kill -9 $PPID && exit"
        );
        let ran = fx.link_with(new, &["../foo"], &cut);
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
        let added = &shared(&record, &fx.at("foo/.git"))["added"];
        let want = json!({"additionalDirectories": [fx.at(new)], "deny": [DENY]});
        assert_eq!(added, &want, "cut off at {at}");
        names = [new, old];
        at += step;
    }
}

#[test]
fn cut_off_anywhere_it_goes_on_and_the_guard_watches_meanwhile() {
    const THREADS: usize = 6;
    std::thread::scope(|scope| {
        let runs: [_; THREADS] =
            std::array::from_fn(|i| scope.spawn(move || cut_off(i + 1, THREADS)));
        for run in runs {
            assert!(run.join().unwrap() > 15);
        }
    });
}

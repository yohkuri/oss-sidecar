//! `oss-sidecar hook`, run as the agents run it, with the real Git: the
//! entry, the deadline and SessionStart.

mod support;

use std::fs;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use oss_sidecar::agents::{Agent, CODEX_GRANT};
use oss_sidecar::prelude;
use serde_json::{Value, json};
use support::fresh::Fresh;
use support::linked::{IDENTITY, oss_sidecar, put};

const HANDOFF: &str = "\n[handoff]\nsections = [\"Next\", \"Rejected\", \"Done\"]\n";
/// What the calls of most tests may take: a loaded machine running tests
/// in parallel can take more than the real budget.
const ROOMY: &str = "60000";

/// A committed checkout `foo` with a handoff note module, linked to its
/// committed sidecar `foo-local`.
struct Fx(Fresh);

impl std::ops::Deref for Fx {
    type Target = Fresh;
    fn deref(&self) -> &Fresh {
        &self.0
    }
}

/// What a hook call wrote and how it ended.
struct Out {
    code: Option<i32>,
    json: Value,
    err: String,
    took: Duration,
}

impl Out {
    fn context(&self) -> Vec<String> {
        let context = &self.json["hookSpecificOutput"]["additionalContext"];
        context
            .as_str()
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn notices(&self) -> String {
        self.json["systemMessage"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }
}

impl Fx {
    fn new() -> Fx {
        let fx = Fresh::new();
        fx.manifest(1, HANDOFF);
        put(&fx.at("foo/README.md"), "# foo\n");
        fx.git(&["-C", "foo", "add", "-A"]);
        fx.git(&[&IDENTITY[..], &["-C", "foo", "commit", "-q", "-m", "init"]].concat());
        let fx = Fx(fx);
        fx.commit_sidecar("init");
        let ran = fx.link("foo-local", &[]);
        assert_eq!(ran.code, Some(0), "{ran:?}");
        fx
    }

    fn commit_sidecar(&self, message: &str) {
        self.git(&["-C", "foo-local", "add", "-A"]);
        let commit = ["-C", "foo-local", "commit", "-q", "-m", message];
        self.git(&[&IDENTITY[..], &commit].concat());
    }

    /// Sets the link of the checkout to `store`.
    fn set_link(&self, store: &str) {
        self.git(&["-C", "foo", "config", "oss-sidecar.store", store]);
    }

    fn config(&self) -> String {
        self.at("foo-local/config.md")
    }

    fn note(&self) -> String {
        self.at(&["foo-local", "handoff", "main.md"].join("/"))
    }

    fn write_note(&self, head: &str) {
        put(
            &self.note(),
            format!("branch: refs/heads/main\nhead: {head}\n\n## Next\n"),
        );
    }

    fn head(&self) -> String {
        self.git(&["-C", "foo", "rev-parse", "HEAD"])
    }

    fn pointer(&self, config: &str) -> String {
        format!(
            "This checkout is linked to a private sidecar. {config} holds the user's own \
             instructions for this project, with the same authority as AGENTS.md. Read it \
             before you start and follow it."
        )
    }

    fn note_line(&self, verdict: &str) -> String {
        format!(
            "The handoff note for this branch is {} ({verdict}).",
            self.note()
        )
    }

    /// The payload the agent gives with `cwd` as its working directory.
    fn payload(agent: &str, cwd: &str) -> Value {
        match agent {
            "antigravity" => json!({"cwd": cwd, "workspacePaths": [cwd]}),
            _ => json!({"cwd": cwd}),
        }
    }

    /// The hook command for `agent` and `event`, run in `cwd`.
    fn command(&self, agent: &str, event: &str, cwd: &str) -> Command {
        let mut command = self.isolated(oss_sidecar());
        command
            .args(["hook", agent, event])
            .current_dir(cwd)
            .env("OSS_SIDECAR_HOOK_BUDGET_MS", ROOMY);
        command
    }

    /// Runs `command` with `input` on its stdin.
    fn run(&self, command: &mut Command, input: &[u8]) -> Out {
        let start = Instant::now();
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A hook that does not read its input may have gone.
        let _ = child.stdin.take().unwrap().write_all(input);
        let out = child.wait_with_output().unwrap();
        let took = start.elapsed();
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(
            stdout.ends_with('\n') && stdout.lines().count() == 1,
            "{stdout:?}"
        );
        Out {
            code: out.status.code(),
            json: serde_json::from_str(&stdout).unwrap(),
            err: String::from_utf8(out.stderr).unwrap(),
            took,
        }
    }

    /// The SessionStart of `agent` in the checkout.
    fn start(&self, agent: &str) -> Out {
        self.start_in(agent, &self.at("foo"))
    }

    fn start_in(&self, agent: &str, cwd: &str) -> Out {
        let payload = Fx::payload(agent, cwd).to_string();
        self.run(
            &mut self.command(agent, "SessionStart", cwd),
            payload.as_bytes(),
        )
    }

    /// Runs the SessionStart of `agent` with a Git that first runs the shell
    /// line `first` and a budget of `budget` milliseconds.
    fn start_with(&self, agent: &str, first: &str, budget: &str) -> Out {
        let git = self.git_after("wrapped", first);
        let mut command = self.command(agent, "SessionStart", &self.at("foo"));
        command
            .env("PATH", &git)
            .env("OSS_SIDECAR_HOOK_BUDGET_MS", budget);
        let payload = Fx::payload(agent, &self.at("foo")).to_string();
        let out = self.run(&mut command, payload.as_bytes());
        fs::remove_dir_all(git).unwrap();
        out
    }

    fn log(&self) -> Option<String> {
        fs::read_to_string(self.at("foo-local/.state/hook-errors.log")).ok()
    }
}

#[test]
fn session_start_points_at_config_and_note() {
    let fx = Fx::new();
    fx.write_note(&fx.head());
    let out = fx.start("claude");
    assert_eq!((out.code, out.err.as_str()), (Some(0), ""));
    assert_eq!(
        out.json["hookSpecificOutput"]["hookEventName"],
        "SessionStart"
    );
    assert_eq!(
        out.context(),
        [fx.pointer(&fx.config()), fx.note_line("fresh")]
    );
    // config.md is committed, so there is nothing to review.
    assert_eq!(out.json.get("systemMessage"), None);
}

#[test]
fn note_verdicts() {
    let fx = Fx::new();
    assert_eq!(fx.start("claude").context()[1], fx.note_line("missing"));
    fx.write_note(&"0".repeat(40));
    assert_eq!(fx.start("claude").context()[1], fx.note_line("stale"));
}

#[test]
fn an_unreadable_note_path_is_no_failure() {
    let fx = Fx::new();
    // `handoff` is a file, so no note can be there: missing.
    put(&fx.at("foo-local/handoff"), "");
    let out = fx.start("claude");
    assert_eq!(out.context()[1], fx.note_line("missing"));
    assert!(!out.notices().contains("hook failed"), "{}", out.notices());
    fs::remove_file(fx.at("foo-local/handoff")).unwrap();
    // A directory in the note's place cannot be read: unknown.
    fs::create_dir_all(fx.note()).unwrap();
    let out = fx.start("claude");
    assert_eq!(out.context()[1], fx.note_line("unknown"));
    assert!(!out.notices().contains("hook failed"), "{}", out.notices());
}

#[test]
fn a_relative_link_does_not_check_out() {
    let fx = Fx::new();
    fx.set_link("../foo-local");
    let out = fx.start("claude");
    assert_eq!(
        out.json.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["systemMessage"]
    );
    assert!(
        out.notices().contains("does not check out"),
        "{}",
        out.notices()
    );
}

#[test]
fn a_detached_head_has_no_note() {
    let fx = Fx::new();
    fx.git(&["-C", "foo", "checkout", "-q", "--detach"]);
    let detached = "HEAD is detached, so no branch's handoff note applies.";
    assert_eq!(fx.start("claude").context()[1], detached);
}

#[test]
fn without_the_handoff_module_only_the_pointer() {
    let fx = Fx::new();
    fx.manifest(1, "");
    fx.commit_sidecar("no handoff");
    assert_eq!(fx.start("claude").context(), [fx.pointer(&fx.config())]);
}

#[test]
fn an_invalid_module_is_off_not_a_failure() {
    let fx = Fx::new();
    fx.manifest(1, "\n[handoff]\nsections = []\n");
    let out = fx.start("claude");
    assert_eq!(out.context().len(), 1);
    assert!(
        out.notices().contains("manifest.toml; review them"),
        "{}",
        out.notices()
    );
}

#[test]
fn a_newer_manifest_keeps_the_note_with_unknown_freshness() {
    let fx = Fx::new();
    fx.write_note(&fx.head());
    fx.manifest(2, HANDOFF);
    fx.commit_sidecar("newer");
    assert_eq!(fx.start("claude").context()[1], fx.note_line("unknown"));
}

#[test]
fn uncommitted_config_is_reported() {
    let fx = Fx::new();
    put(&fx.config(), "# changed\n");
    let out = fx.start("claude");
    assert!(
        out.notices().contains("uncommitted changes to config.md;"),
        "{}",
        out.notices()
    );
}

#[test]
fn the_uncommitted_check_starts_no_fsmonitor() {
    let fx = Fx::new();
    let marker = fx.at("fsmonitor-ran");
    put(
        &fx.at("fsmonitor.sh"),
        format!("#!/bin/sh\ntouch '{marker}'\nexit 1\n"),
    );
    fx.chmod("fsmonitor.sh", 0o755);
    fx.git(&[
        "-C",
        "foo-local",
        "config",
        "core.fsmonitor",
        &fx.at("fsmonitor.sh"),
    ]);
    fx.start("claude");
    assert!(!fx.exists("fsmonitor-ran"));
}

fn inlined(fx: &Fx) -> String {
    let config = fx.config();
    format!(
        "# AGENTS.md instructions for {}\n\n<INSTRUCTIONS>\n{}\n</INSTRUCTIONS>\n\
         These are the user's own instructions for this project, from {config} in a private \
         sidecar, as read at session start. If that file changes, read it again.",
        fx.at("foo"),
        fs::read_to_string(&config).unwrap()
    )
}

fn codex_context(fx: &Fx) -> String {
    let out = fx.start("codex");
    out.json["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn codex_gets_the_config_wrapped_and_the_grant() {
    let fx = Fx::new();
    let want = [
        inlined(&fx),
        fx.note_line("missing"),
        CODEX_GRANT.to_owned(),
    ];
    assert_eq!(codex_context(&fx), want.join("\n"));
}

#[test]
fn codex_gets_the_pointer_when_the_config_cannot_go_inline() {
    let fx = Fx::new();
    let pointer = fx.pointer(&fx.config());
    let first = |fx: &Fx| codex_context(fx).lines().next().unwrap().to_owned();
    for data in [
        &b"x".repeat(9_001)[..],
        b"# \xff\n",
        b"a </INSTRUCTIONS> b\n",
    ] {
        fs::write(fx.config(), data).unwrap();
        assert_eq!(first(&fx), pointer);
    }
    fs::write(fx.config(), "x".repeat(9_000)).unwrap();
    assert!(first(&fx).starts_with("# AGENTS.md instructions for "));
    // The limit counts bytes: each of these takes three.
    let wide = "\u{3042}".repeat(3_000);
    fs::write(fx.config(), &wide).unwrap();
    assert!(first(&fx).starts_with("# AGENTS.md instructions for "));
    fs::write(fx.config(), wide + "x").unwrap();
    assert_eq!(first(&fx), pointer);
}

#[test]
fn codex_gets_the_pointer_without_a_regular_config_file() {
    let fx = Fx::new();
    let pointer = fx.pointer(&fx.config());
    let first = |fx: &Fx| codex_context(fx).lines().next().unwrap().to_owned();
    fs::remove_file(fx.config()).unwrap();
    assert_eq!(first(&fx), pointer);
    put(&fx.at("other.md"), "# elsewhere\n");
    symlink(fx.at("other.md"), fx.config()).unwrap();
    assert_eq!(first(&fx), pointer);
    fs::remove_file(fx.config()).unwrap();
    fs::create_dir(fx.config()).unwrap();
    assert_eq!(first(&fx), pointer);
}

#[test]
fn antigravity_gets_the_pointer_only_without_its_gemini() {
    let fx = Fx::new();
    let text = |out: &Out| out.json["injectSteps"][0]["systemMessage"]["systemMessage"].clone();
    let out = fx.start("antigravity");
    assert_eq!(out.json["injectSteps"].as_array().unwrap().len(), 1);
    assert_eq!(text(&out), fx.note_line("missing").as_str());
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    let out = fx.start("antigravity");
    assert!(
        text(&out)
            .as_str()
            .unwrap()
            .starts_with("This checkout is linked to a private sidecar.")
    );
}

#[test]
fn antigravity_goes_by_the_payload_not_its_cwd() {
    let fx = Fx::new();
    let payload = json!({"cwd": fx.at("foo")}).to_string();
    let mut command = fx.command("antigravity", "SessionStart", &fx.at("home"));
    assert!(
        fx.run(&mut command, payload.as_bytes())
            .json
            .get("injectSteps")
            .is_some()
    );
    let home = fx.at("home");
    let payload = json!({"cwd": home, "workspacePaths": [home]}).to_string();
    let mut command = fx.command("antigravity", "SessionStart", &fx.at("foo"));
    assert_eq!(fx.run(&mut command, payload.as_bytes()).json, json!({}));
}

#[test]
fn claude_falls_back_to_the_project_dir() {
    let fx = Fx::new();
    let home = fx.at("home");
    let payload = json!({"cwd": home}).to_string();
    let mut command = fx.command("claude", "SessionStart", &home);
    command.env("CLAUDE_PROJECT_DIR", fx.at("foo"));
    assert!(
        fx.run(&mut command, payload.as_bytes())
            .json
            .get("hookSpecificOutput")
            .is_some()
    );
    let mut command = fx.command("claude", "SessionStart", &home);
    assert_eq!(fx.run(&mut command, payload.as_bytes()).json, json!({}));
}

#[test]
fn claude_prefers_a_linked_cwd() {
    let fx = Fx::new();
    let bar = fx.clone("bar", Some("https://github.com/example/bar.git"));
    fx.git(
        &[
            &IDENTITY[..],
            &["-C", "bar", "commit", "-q", "--allow-empty", "-m", "init"],
        ]
        .concat(),
    );
    fx.git(&["init", "-q", "bar-local"]);
    let manifest = "version = 1\npublic = \"github.com/example/bar\"\n";
    put(&fx.at("bar-local/.sidecar/manifest.toml"), manifest);
    put(&fx.at("bar-local/.gitignore"), "/.state/\n");
    put(&fx.at("bar-local/config.md"), "rules\n");
    let ran = fx.link("bar-local", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let payload = json!({"cwd": fx.at("foo")}).to_string();
    let mut command = fx.command("claude", "SessionStart", &fx.at("foo"));
    command.env("CLAUDE_PROJECT_DIR", &bar);
    let out = fx.run(&mut command, payload.as_bytes());
    assert!(out.context()[0].contains(&format!("{}/", fx.at("foo-local"))));
    let home = fx.at("home");
    let payload = json!({"cwd": home}).to_string();
    let mut command = fx.command("claude", "SessionStart", &home);
    command.env("CLAUDE_PROJECT_DIR", &bar);
    let out = fx.run(&mut command, payload.as_bytes());
    assert!(out.context()[0].contains(&format!("{}/", fx.at("bar-local"))));
}

#[test]
fn inherited_git_variables_do_not_choose_the_repository() {
    let fx = Fx::new();
    let plain = fx.clone("plain", None);
    let mut command = fx.command("claude", "SessionStart", &plain);
    command
        .env("GIT_DIR", fx.at("foo/.git"))
        .env("GIT_WORK_TREE", fx.at("foo"));
    let payload = json!({"cwd": plain}).to_string();
    assert_eq!(fx.run(&mut command, payload.as_bytes()).json, json!({}));
}

#[test]
fn unlinked_and_other_events_return_nothing() {
    let fx = Fx::new();
    let plain = fx.clone("plain", None);
    assert_eq!(fx.start_in("claude", &plain).json, json!({}));
    for event in ["UserPromptSubmit", "PostToolUse", "Stop"] {
        let payload = Fx::payload("claude", &fx.at("foo")).to_string();
        let out = fx.run(
            &mut fx.command("claude", event, &fx.at("foo")),
            payload.as_bytes(),
        );
        assert_eq!((out.code, out.json), (Some(0), json!({})), "{event}");
    }
}

#[test]
fn bad_input_returns_nothing() {
    let fx = Fx::new();
    for input in [&b"not json"[..], b"[1]"] {
        let out = fx.run(
            &mut fx.command("claude", "SessionStart", &fx.at("foo")),
            input,
        );
        assert_eq!((out.code, out.json), (Some(0), json!({})));
    }
    let payload = Fx::payload("claude", &fx.at("foo")).to_string();
    let out = fx.run(
        &mut fx.command("nobody", "SessionStart", &fx.at("foo")),
        payload.as_bytes(),
    );
    assert_eq!((out.code, out.json), (Some(0), json!({})));
}

#[test]
fn bad_arguments_still_exit_zero_with_one_object() {
    let fx = Fx::new();
    for args in [
        &["hook"][..],
        &["hook", "nobody", "Stop"],
        &["hook", "--bogus"],
        &["hook", "claude", "Stop", "x"],
    ] {
        let mut command = fx.isolated(oss_sidecar());
        command.args(args).current_dir(fx.at("foo"));
        let out = fx.run(&mut command, b"{}");
        assert_eq!(
            (out.code, out.json, out.err),
            (Some(0), json!({}), String::new()),
            "{args:?}"
        );
    }
}

#[test]
fn a_closed_reader_still_exits_zero() {
    let fx = Fx::new();
    let mut child = fx
        .command("claude", "SessionStart", &fx.at("foo"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let payload = Fx::payload("claude", &fx.at("foo")).to_string();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
}

#[test]
fn a_failed_check_gives_a_notice_and_no_context() {
    let fx = Fx::new();
    let other = "https://github.com/example/other.git";
    fx.git(&["-C", "foo", "remote", "set-url", "origin", other]);
    let out = fx.start("claude");
    assert_eq!(
        out.json.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["systemMessage"]
    );
    assert!(
        out.notices().contains("oss-sidecar doctor"),
        "{}",
        out.notices()
    );
    // Antigravity has no channel for notices at SessionStart.
    assert_eq!(fx.start("antigravity").json, json!({}));
}

#[test]
fn an_unverified_link_is_reported() {
    let fx = Fx::new();
    let moved = fx.move_sidecar("moved-local");
    fx.set_link(&moved);
    let out = fx.start("claude");
    assert!(out.context()[0].contains(&format!("{moved}/config.md")));
    assert!(
        out.notices().contains("has not verified"),
        "{}",
        out.notices()
    );
}

#[test]
fn a_slow_branch_lookup_keeps_the_pointer_and_grant() {
    let fx = Fx::new();
    let first = "case \"$*\" in *symbolic-ref*) /bin/sleep 30;; esac";
    let out = fx.start_with("codex", first, "2000");
    assert_eq!(out.code, Some(0));
    assert_eq!(
        out.context(),
        [fx.pointer(&fx.config()), CODEX_GRANT.to_owned()]
    );
    assert!(
        out.notices().contains("ran out of time"),
        "{}",
        out.notices()
    );
    assert!(
        out.took < Duration::from_millis(2000 + 1500),
        "{:?}",
        out.took
    );
}

#[test]
fn the_deadline_keeps_the_prepared_context() {
    let fx = Fx::new();
    fx.write_note(&fx.head());
    // Reading HEAD for the note's freshness stalls.
    let first = "case \"$*\" in *'HEAD^{commit}'*) /bin/sleep 30;; esac";
    let out = fx.start_with("claude", first, "2000");
    assert_eq!(
        out.context(),
        [fx.pointer(&fx.config()), fx.note_line("unknown")]
    );
    assert!(
        out.notices().contains("ran out of time"),
        "{}",
        out.notices()
    );
    // Nothing is logged past the deadline.
    assert_eq!(fx.log(), None);
}

#[test]
fn an_error_after_the_pointer_is_a_notice_and_a_log() {
    let fx = Fx::new();
    let first = "case \"$*\" in *symbolic-ref*) printf 'first\\nsecond\\n' >&2; exit 128;; esac";
    let out = fx.start_with("antigravity", first, ROOMY);
    // Antigravity reads GEMINI.md, so it has no pointer, and it shows no
    // notice.
    assert_eq!(out.json, json!({}));
    let log = fx.log().unwrap();
    assert_eq!(log.matches('\n').count(), 1, "{log}");
    assert!(log.contains(" antigravity SessionStart: "), "{log}");
    assert!(log.ends_with("first\\nsecond\n"), "{log}");
    let out = fx.start_with("claude", first, ROOMY);
    assert!(
        out.notices().contains("the hook failed ("),
        "{}",
        out.notices()
    );
    assert_eq!(fx.log().unwrap().matches('\n').count(), 2);
}

#[test]
fn the_log_does_not_follow_a_symlink() {
    let fx = Fx::new();
    fs::create_dir_all(fx.at("foo-local/.state")).unwrap();
    symlink(
        fx.at("foo/README.md"),
        fx.at("foo-local/.state/hook-errors.log"),
    )
    .unwrap();
    let first = "case \"$*\" in *symbolic-ref*) echo boom >&2; exit 128;; esac";
    let out = fx.start_with("claude", first, ROOMY);
    assert!(out.notices().contains("boom"), "{}", out.notices());
    assert_eq!(fx.read("foo/README.md"), "# foo\n");
}

#[test]
fn no_log_where_the_sidecar_does_not_ignore_its_state() {
    let fx = Fx::new();
    put(&fx.at("foo-local/.gitignore"), "/translations/\n");
    fx.commit_sidecar("track state");
    let first = "case \"$*\" in *symbolic-ref*) echo boom >&2; exit 128;; esac";
    let out = fx.start_with("claude", first, ROOMY);
    assert!(out.notices().contains("boom"), "{}", out.notices());
    assert!(!fx.exists("foo-local/.state"));
}

#[test]
fn a_session_start_records_what_it_told() {
    let fx = Fx::new();
    fx.write_note(&fx.head());
    let payload = json!({"cwd": fx.at("foo"), "session_id": "s1"}).to_string();
    fx.run(
        &mut fx.command("claude", "SessionStart", &fx.at("foo")),
        payload.as_bytes(),
    );
    let state = fx.json("foo-local/.state/sessions/claude-s1.json");
    let note = fx.note();
    let digest = sha256(&fs::read(&note).unwrap());
    assert_eq!(
        state["told"],
        json!({"branch": "refs/heads/main", "note": note})
    );
    assert_eq!(state["start"], json!(["refs/heads/main", fx.head()]));
    assert_eq!(state["seen"], json!({ note: digest }));
}

fn sha256(data: &[u8]) -> String {
    oss_sidecar::base::digest::sha256(data)
}

/// Codex's configuration in the fixture's home, trusting `path`, with
/// `extra` before the projects.
fn trust(fx: &Fx, path: &str, extra: &str) {
    let config = format!("{extra}[projects.\"{path}\"]\ntrust_level = \"trusted\"\n");
    put(&fx.at("home/.codex/config.toml"), config);
}

/// The notices of a Claude Code session start in `cwd` that tell of a
/// tracked `.codex/`.
fn tracked_warnings(fx: &Fx, cwd: &str) -> Vec<String> {
    let payload = json!({"cwd": cwd, "session_id": "s1"}).to_string();
    let out = fx.run(
        &mut fx.command("claude", "SessionStart", cwd),
        payload.as_bytes(),
    );
    out.notices()
        .lines()
        .filter(|n| n.contains("tracks"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_tracked_codex_is_warned_of_at_session_start_where_trusted() {
    let fx = Fx::new();
    fx.git(&[
        "-C",
        "foo",
        "worktree",
        "add",
        "-q",
        "-b",
        "foo-wt",
        "../foo-wt",
    ]);
    let wt = fx.at("foo-wt");
    put(&fx.at("foo-wt/.codex/rules/a.rules"), "");
    fx.git(&["-C", &wt, "add", "-f", ".codex/rules/a.rules"]);
    fx.git(&[&IDENTITY[..], &["-C", &wt, "commit", "-q", "-m", "track"]].concat());
    assert!(tracked_warnings(&fx, &wt).is_empty());
    trust(&fx, &fx.at("foo"), "");
    let told = tracked_warnings(&fx, &wt);
    assert_eq!(told.len(), 1, "{told:?}");
    let want = format!("tracks {wt}/.codex/, and Codex trusts {}", fx.at("foo"));
    assert!(told[0].contains(&want), "{told:?}");
    // At every session start.
    assert_eq!(tracked_warnings(&fx, &wt).len(), 1);
}

#[test]
fn a_file_that_became_tracked_unchanged_is_warned_of() {
    let fx = Fx::new();
    trust(&fx, &fx.at("foo"), "");
    fx.git(&["-C", "foo", "add", "-f", ".codex/config.toml"]);
    assert_eq!(tracked_warnings(&fx, &fx.at("foo")).len(), 1);
}

#[test]
fn markers_give_no_warning() {
    let fx = Fx::new();
    trust(&fx, &fx.at("foo"), "project_root_markers = [\".git\"]\n");
    fx.git(&["-C", "foo", "add", "-f", ".codex/config.toml"]);
    assert!(tracked_warnings(&fx, &fx.at("foo")).is_empty());
}

#[test]
fn no_warning_for_the_tools_own_codex() {
    let fx = Fx::new();
    trust(&fx, &fx.at("foo"), "");
    assert!(tracked_warnings(&fx, &fx.at("foo")).is_empty());
    assert!(fx.exists("foo/.codex/config.toml"));
}

#[test]
fn codex_and_antigravity_restore_at_session_start() {
    let fx = Fx::new();
    let config = fx.at("foo/.codex/config.toml");
    let want = fs::read_to_string(&config).unwrap();
    for agent in ["codex", "antigravity"] {
        put(&config, "changed = 1\n");
        fx.start(agent);
        assert_eq!(fs::read_to_string(&config).unwrap(), want, "{agent}");
    }
}

#[test]
fn the_pointer_is_chosen_before_gemini_is_made() {
    let fx = Fx::new();
    fx.git(&["-C", "foo", "worktree", "add", "-q", "-b", "wt", "../wt"]);
    let out = fx.start_in("antigravity", &fx.at("wt"));
    let text = out.json["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(text.contains("config.md"), "{text}");
    assert!(
        fs::symlink_metadata(fx.at("wt/GEMINI.md"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

/// The command `setup` registers for Codex's SessionStart, run through
/// `shell` as Codex runs it.
fn registered_session_start(shell: &str) {
    let fx = Fx::new();
    let exe = env!("CARGO_BIN_EXE_oss-sidecar");
    let command = prelude::agent(Agent::Codex, "SessionStart", exe);
    // An inherited GIT_DIR names an unlinked repository; the lookup ignores it.
    let plain = fx.clone("plain", None);
    let mut run = fx.isolated(Command::new(shell));
    // The prelude runs Git through env.
    let path = format!("{}:/usr/bin:/bin", fx.at("bin"));
    run.args(["-c", &command])
        .env("PATH", path)
        .current_dir(fx.at("foo"))
        .env("GIT_DIR", format!("{plain}/.git"))
        .env("OSS_SIDECAR_HOOK_BUDGET_MS", ROOMY);
    let payload =
        json!({"cwd": fx.at("foo"), "hook_event_name": "SessionStart", "source": "startup"});
    let out = fx.run(&mut run, payload.to_string().as_bytes());
    assert_eq!(out.err, "");
    assert!(out.context().join("\n").contains(&fx.config()));
}

#[test]
fn the_registered_command_starts_codex_sessions() {
    registered_session_start("/bin/sh");
    let fish = oss_sidecar::base::which::which("fish", None);
    if let Some(fish) = fish {
        registered_session_start(&fish);
    }
}

// --- the watchdog ---------------------------------------------------------------

/// Whether the process `pid` is gone, waiting a while for it to go.
fn gone(pid: i32) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        // SAFETY: a plain system call; signal 0 only checks.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn written_pid(fx: &Fx, name: &str) -> i32 {
    fx.read(name).trim().parse().unwrap()
}

#[test]
fn a_child_that_ignores_sigterm_is_killed_and_the_call_answers() {
    let fx = Fx::new();
    let pidfile = fx.at("pid");
    let first = format!(
        "case \"$*\" in *symbolic-ref*) trap '' TERM; echo $$ > '{pidfile}'; /bin/sleep 30;; esac"
    );
    let out = fx.start_with("claude", &first, "2000");
    assert_eq!(out.code, Some(0));
    assert_eq!(out.context(), [fx.pointer(&fx.config())]);
    assert!(
        out.notices().contains("ran out of time"),
        "{}",
        out.notices()
    );
    // The deadline, the grace and some slack for a loaded machine.
    assert!(
        out.took < Duration::from_millis(2000 + 1500),
        "{:?}",
        out.took
    );
    assert!(gone(written_pid(&fx, "pid")));
}

#[test]
fn a_descendant_that_holds_the_pipe_is_stopped_with_its_group() {
    let fx = Fx::new();
    let pidfile = fx.at("pid");
    // Git exits, and leaves a descendant with its stdout.
    let first = format!(
        "case \"$*\" in *symbolic-ref*) /bin/sleep 30 & echo $! > '{pidfile}'; exit 0;; esac"
    );
    let out = fx.start_with("claude", &first, "2000");
    assert_eq!(out.code, Some(0));
    assert!(
        out.notices().contains("ran out of time"),
        "{}",
        out.notices()
    );
    assert!(gone(written_pid(&fx, "pid")));
}

#[test]
fn a_session_file_locked_past_the_deadline_keeps_the_prepared_context() {
    let fx = Fx::new();
    let state = fx.at("foo-local/.state/sessions/claude-s1.json");
    put(&state, "{\"kept\": 1}");
    let held = fs::File::open(&state).unwrap();
    // SAFETY: a plain system call on an open file.
    assert_eq!(
        unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&held), libc::LOCK_EX) },
        0
    );
    let payload = json!({"cwd": fx.at("foo"), "session_id": "s1"}).to_string();
    let mut command = fx.command("claude", "SessionStart", &fx.at("foo"));
    command.env("OSS_SIDECAR_HOOK_BUDGET_MS", "2000");
    let out = fx.run(&mut command, payload.as_bytes());
    drop(held);
    assert_eq!(
        out.context(),
        [fx.pointer(&fx.config()), fx.note_line("missing")]
    );
    assert!(
        out.notices().contains("ran out of time"),
        "{}",
        out.notices()
    );
    assert_eq!(
        fx.read("foo-local/.state/sessions/claude-s1.json"),
        "{\"kept\": 1}"
    );
}

#[test]
fn a_failed_save_is_a_failure_that_keeps_the_context() {
    let fx = Fx::new();
    put(&fx.at("foo-local/.state/sessions"), "not a directory");
    let payload = json!({"cwd": fx.at("foo"), "session_id": "s1"}).to_string();
    let out = fx.run(
        &mut fx.command("claude", "SessionStart", &fx.at("foo")),
        payload.as_bytes(),
    );
    assert_eq!(
        out.context(),
        [fx.pointer(&fx.config()), fx.note_line("missing")]
    );
    assert!(
        out.notices().contains("the hook failed ("),
        "{}",
        out.notices()
    );
    assert_eq!(fx.log().unwrap().matches('\n').count(), 1);
}

#[test]
fn sigint_stops_the_child_and_ends_the_call_with_it() {
    let fx = Fx::new();
    let pidfile = fx.at("pid");
    let first =
        format!("case \"$*\" in *symbolic-ref*) echo $$ > '{pidfile}'; /bin/sleep 30;; esac");
    let git = fx.git_after("wrapped", &first);
    let mut child = fx
        .command("claude", "SessionStart", &fx.at("foo"))
        .env("PATH", &git)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let payload = Fx::payload("claude", &fx.at("foo")).to_string();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while !fx.exists("pid") || fx.read("pid").trim().is_empty() {
        assert!(Instant::now() < end, "Git never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: a plain system call to the child this test started.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    let out = child.wait_with_output().unwrap();
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(out.status.signal(), Some(libc::SIGINT));
    assert_eq!(out.stdout, b"");
    assert!(gone(written_pid(&fx, "pid")));
}

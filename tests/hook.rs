//! `oss-sidecar hook`, run as the agents run it, with the real Git: the
//! entry, the deadline and SessionStart.

mod support;

use std::fs;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::symlink;
use std::process::{Command, Stdio};
use std::time::Duration;

use oss_sidecar::agents::{Agent, CODEX_GRANT};
use oss_sidecar::base::digest::sha256;
use oss_sidecar::prelude;
use serde_json::json;
use support::hook::{FAIL_SYMBOLIC_REF, Fx, HANDOFF, Out, ROOMY, run, trust};
use support::linked::{IDENTITY, oss_sidecar, put};
use support::{TestDir, gone, names, written};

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
    assert_eq!(out.context(), [fx.pointer(), fx.note_line("fresh")]);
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
    assert_eq!(fx.start("claude").context(), [fx.pointer()]);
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
fn a_newer_manifest_breaks_the_link() {
    let fx = Fx::new();
    fx.manifest(2, HANDOFF);
    fx.commit_sidecar("newer");
    // A worktree that would be repaired, too.
    fx.worktree("wt");
    let out = fx.start_in("claude", &fx.at("wt"));
    assert_eq!(names(&fx.at("wt")), [".git"]);
    let told = format!(
        "oss-sidecar: the link of the checkout {} does not check out; run `oss-sidecar doctor` \
         there.",
        fx.at("wt")
    );
    assert_eq!(out.json, serde_json::json!({"systemMessage": told}));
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

/// The first line of Codex's context.
fn codex_first_line(fx: &Fx) -> String {
    codex_context(fx).lines().next().unwrap().to_owned()
}

// `live_context`, `codex_config_route` and `codex_config_rules` in
// probes/run.py build the same lines: change them together.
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
    let pointer = fx.pointer();
    for data in [
        &b"x".repeat(9_001)[..],
        b"# \xff\n",
        b"a </INSTRUCTIONS> b\n",
    ] {
        fs::write(fx.config(), data).unwrap();
        assert_eq!(codex_first_line(&fx), pointer);
    }
    fs::write(fx.config(), "x".repeat(9_000)).unwrap();
    assert!(codex_first_line(&fx).starts_with("# AGENTS.md instructions for "));
    // The limit counts bytes: each of these takes three.
    let wide = "\u{3042}".repeat(3_000);
    fs::write(fx.config(), &wide).unwrap();
    assert!(codex_first_line(&fx).starts_with("# AGENTS.md instructions for "));
    fs::write(fx.config(), wide + "x").unwrap();
    assert_eq!(codex_first_line(&fx), pointer);
}

#[test]
fn codex_gets_the_pointer_without_a_regular_config_file() {
    let fx = Fx::new();
    let pointer = fx.pointer();
    fs::remove_file(fx.config()).unwrap();
    assert_eq!(codex_first_line(&fx), pointer);
    put(&fx.at("other.md"), "# elsewhere\n");
    symlink(fx.at("other.md"), fx.config()).unwrap();
    assert_eq!(codex_first_line(&fx), pointer);
    fs::remove_file(fx.config()).unwrap();
    fs::create_dir(fx.config()).unwrap();
    assert_eq!(codex_first_line(&fx), pointer);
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
        run(&mut command, payload.as_bytes())
            .json
            .get("injectSteps")
            .is_some()
    );
    let home = fx.at("home");
    let payload = json!({"cwd": home, "workspacePaths": [home]}).to_string();
    let mut command = fx.command("antigravity", "SessionStart", &fx.at("foo"));
    assert_eq!(run(&mut command, payload.as_bytes()).json, json!({}));
}

#[test]
fn claude_falls_back_to_the_project_dir() {
    let fx = Fx::new();
    let home = fx.at("home");
    let payload = json!({"cwd": home}).to_string();
    let mut command = fx.command("claude", "SessionStart", &home);
    command.env("CLAUDE_PROJECT_DIR", fx.at("foo"));
    assert!(
        run(&mut command, payload.as_bytes())
            .json
            .get("hookSpecificOutput")
            .is_some()
    );
    let mut command = fx.command("claude", "SessionStart", &home);
    assert_eq!(run(&mut command, payload.as_bytes()).json, json!({}));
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
    fx.sidecar_of("bar");
    put(&fx.at("bar-local/config.md"), "rules\n");
    let ran = fx.link("bar-local", &["../bar"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let payload = json!({"cwd": fx.at("foo")}).to_string();
    let mut command = fx.command("claude", "SessionStart", &fx.at("foo"));
    command.env("CLAUDE_PROJECT_DIR", &bar);
    let out = run(&mut command, payload.as_bytes());
    assert!(out.context()[0].contains(&format!("{}/", fx.at("foo-local"))));
    let home = fx.at("home");
    let payload = json!({"cwd": home}).to_string();
    let mut command = fx.command("claude", "SessionStart", &home);
    command.env("CLAUDE_PROJECT_DIR", &bar);
    let out = run(&mut command, payload.as_bytes());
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
    assert_eq!(run(&mut command, payload.as_bytes()).json, json!({}));
}

#[test]
fn only_the_clones_own_config_links_it() {
    let fx = Fx::new();
    let plain = fx.clone("plain", Some("https://github.com/example/foo.git"));
    let store = fx.at("foo-local");
    let global = fx.at("home/other.gitconfig");
    put(&global, format!("[oss-sidecar]\n\tstore = {store}\n"));
    let payload = json!({"cwd": plain}).to_string();
    let parameters = format!("'oss-sidecar.store={store}'");
    for (name, value) in [
        ("GIT_CONFIG_GLOBAL", &global),
        ("GIT_CONFIG_PARAMETERS", &parameters),
    ] {
        let mut command = fx.command("claude", "SessionStart", &plain);
        command.env(name, value);
        let out = run(&mut command, payload.as_bytes());
        assert_eq!(out.json, json!({}), "{name}");
    }
}

#[test]
fn without_a_link_or_a_session_nothing_is_returned() {
    let fx = Fx::new();
    let plain = fx.clone("plain", None);
    assert_eq!(fx.start_in("claude", &plain).json, json!({}));
    for event in ["UserPromptSubmit", "PostToolUse", "Stop"] {
        let payload = Fx::payload("claude", &fx.at("foo")).to_string();
        let out = run(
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
        let out = run(
            &mut fx.command("claude", "SessionStart", &fx.at("foo")),
            input,
        );
        assert_eq!((out.code, out.json), (Some(0), json!({})));
    }
    let payload = Fx::payload("claude", &fx.at("foo")).to_string();
    let out = run(
        &mut fx.command("nobody", "SessionStart", &fx.at("foo")),
        payload.as_bytes(),
    );
    assert_eq!((out.code, out.json), (Some(0), json!({})));
}

#[test]
fn bad_arguments_still_exit_zero_with_one_object() {
    let dir = TestDir::new();
    for args in [
        &["hook"][..],
        &["hook", "nobody", "Stop"],
        &["hook", "--bogus"],
        &["hook", "claude", "Stop", "x"],
    ] {
        let mut command = oss_sidecar();
        command.args(args).current_dir(dir.path()).env_clear();
        let out = run(&mut command, b"{}");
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
    assert_eq!(out.context(), [fx.pointer(), CODEX_GRANT.to_owned()]);
    out.assert_timed_out();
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
    assert_eq!(out.context(), [fx.pointer(), fx.note_line("unknown")]);
    out.assert_timed_out();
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
    let out = fx.start_with("claude", FAIL_SYMBOLIC_REF, ROOMY);
    assert!(out.notices().contains("boom"), "{}", out.notices());
    assert_eq!(fx.read("foo/README.md"), "# foo\n");
}

#[test]
fn no_log_where_the_sidecar_does_not_ignore_its_state() {
    let fx = Fx::new();
    put(&fx.at("foo-local/.gitignore"), "/translations/\n");
    fx.commit_sidecar("track state");
    let out = fx.start_with("claude", FAIL_SYMBOLIC_REF, ROOMY);
    assert!(out.notices().contains("boom"), "{}", out.notices());
    assert!(!fx.exists("foo-local/.state"));
}

#[test]
fn a_session_start_records_what_it_told() {
    let fx = Fx::new();
    fx.write_note(&fx.head());
    fx.start_session(&fx.at("foo"), ROOMY);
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

/// The notices of a Claude Code session start in `cwd` that tell of a
/// tracked `.codex/`.
fn tracked_warnings(fx: &Fx, cwd: &str) -> Vec<String> {
    fx.start_session(cwd, ROOMY).tracked_warnings()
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
    let want = fx.read("foo/.codex/config.toml");
    // Codex reads it before the hook runs.
    let loaded = |out: &Out| {
        let notices = out.notices();
        notices.contains("quit it and start a new session")
    };
    for agent in ["codex", "claude", "antigravity"] {
        put(&config, "changed = 1\n");
        let out = fx.start(agent);
        assert_eq!(fx.read("foo/.codex/config.toml"), want, "{agent}");
        assert_eq!(loaded(&out), agent == "codex", "{agent}: {out:?}");
    }
    // Nothing was there to load.
    fs::remove_file(&config).unwrap();
    let out = fx.start("codex");
    assert!(out.notices().contains("restored") && !loaded(&out));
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
    // An inherited GIT_DIR names an unlinked repository; the tool ignores it.
    let plain = fx.clone("plain", None);
    let mut shell_run = fx.isolated(Command::new(shell));
    let path = format!("{}:/usr/bin:/bin", fx.at("bin"));
    shell_run
        .args(["-c", &command])
        .env("PATH", path)
        .current_dir(fx.at("foo"))
        .env("GIT_DIR", format!("{plain}/.git"))
        .env("OSS_SIDECAR_HOOK_BUDGET_MS", ROOMY);
    let payload =
        json!({"cwd": fx.at("foo"), "hook_event_name": "SessionStart", "source": "startup"});
    let out = run(&mut shell_run, payload.to_string().as_bytes());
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

#[test]
fn a_child_that_ignores_sigterm_is_killed_and_the_call_answers() {
    let fx = Fx::new();
    let pidfile = fx.at("pid");
    let first = format!(
        "case \"$*\" in *symbolic-ref*) trap '' TERM; echo $$ > '{pidfile}'; /bin/sleep 30;; esac"
    );
    let out = fx.start_with("claude", &first, "2000");
    assert_eq!(out.code, Some(0));
    assert_eq!(out.context(), [fx.pointer()]);
    out.assert_timed_out();
    // The deadline, the grace and some slack for a loaded machine.
    assert!(
        out.took < Duration::from_millis(2000 + 1500),
        "{:?}",
        out.took
    );
    assert!(gone(written(&pidfile)));
}

#[test]
fn a_reader_that_takes_nothing_does_not_keep_the_call_past_its_deadline() {
    let fx = Fx::new();
    let (reader, writer) = std::io::pipe().unwrap();
    // Fill it, so that the first byte the hook writes has to wait.
    let nonblocking = |on: bool| {
        let flags = if on { libc::O_NONBLOCK } else { 0 };
        // SAFETY: a plain system call on a descriptor that is open.
        assert_eq!(
            unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETFL, flags) },
            0
        );
    };
    nonblocking(true);
    while (&writer).write(&[0; 512]).is_ok() {}
    while (&writer).write(&[0]).is_ok() {}
    nonblocking(false);
    let mut command = fx.command("claude", "SessionStart", &fx.at("foo"));
    let mut child = command
        .env("OSS_SIDECAR_HOOK_BUDGET_MS", "1000")
        .stdin(Stdio::piped())
        .stdout(writer)
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    let payload = Fx::payload("claude", &fx.at("foo")).to_string();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
    let took = started.elapsed();
    // It waits until 1.5 seconds past the deadline, with some slack.
    assert!(took > Duration::from_secs(2), "{took:?}");
    assert!(took < Duration::from_millis(2500 + 1500), "{took:?}");
    drop(reader);
}

#[test]
fn git_fetches_nothing_that_a_partial_clone_lacks() {
    let fx = Fx::new();
    let log = fx.at("log");
    let first = format!("echo \"${{GIT_NO_LAZY_FETCH-unset}}\" >> '{log}'");
    fx.start_with("claude", &first, ROOMY);
    let log = fx.read("log");
    assert!(log.lines().count() > 3, "{log}");
    assert!(log.lines().all(|value| value == "1"), "{log}");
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
    out.assert_timed_out();
    assert!(gone(written(&pidfile)));
}

#[test]
fn a_session_file_locked_past_the_deadline_keeps_the_prepared_context() {
    let fx = Fx::new();
    let state = fx.at("foo-local/.state/sessions/claude-s1.json");
    put(&state, "{\"kept\": 1}");
    let held = fs::File::open(&state).unwrap();
    oss_sidecar::fsx::lock_exclusive(&held).unwrap();
    let out = fx.start_session(&fx.at("foo"), "2000");
    drop(held);
    assert_eq!(out.context(), [fx.pointer(), fx.note_line("missing")]);
    out.assert_timed_out();
    assert_eq!(
        fx.read("foo-local/.state/sessions/claude-s1.json"),
        "{\"kept\": 1}"
    );
}

#[test]
fn a_failed_save_is_a_failure_that_keeps_the_context() {
    let fx = Fx::new();
    put(&fx.at("foo-local/.state/sessions"), "not a directory");
    let out = fx.start_session(&fx.at("foo"), ROOMY);
    assert_eq!(out.context(), [fx.pointer(), fx.note_line("missing")]);
    assert!(
        out.notices().contains("the hook failed ("),
        "{}",
        out.notices()
    );
    assert_eq!(fx.log().unwrap().matches('\n').count(), 1);
}

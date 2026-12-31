//! `oss-sidecar hook` for the events after SessionStart, run as the agents
//! run it, against a linked checkout and its sidecar.

mod support;

use std::fs;
use std::os::unix::fs::symlink;

use serde_json::{Value, json};
use support::hook::{
    FAIL_SYMBOLIC_REF, Fx, HANDOFF, Out, ROOMY, TRANSLATIONS, antigravity_context, line_for,
    payload, put_note, run, trust,
};
use support::linked::{IDENTITY, put};

const DETACHED: &str = "HEAD is detached, so no branch's handoff note applies.";

/// The call for `agent`'s `event` in `cwd`, with `fields` in its payload.
fn call_in(fx: &Fx, agent: &str, event: &str, cwd: &str, fields: Value) -> Out {
    let input = payload(agent, cwd, fields).to_string();
    run(&mut fx.command(agent, event, cwd), input.as_bytes())
}

fn call(fx: &Fx, agent: &str, event: &str, fields: Value) -> Out {
    call_in(fx, agent, event, &fx.at("foo"), fields)
}

fn claude(fx: &Fx, event: &str) -> Out {
    call(fx, "claude", event, json!({}))
}

/// Antigravity's PreInvocation, the `num`th of its turn.
fn invocation(fx: &Fx, num: i64) -> Out {
    call(
        fx,
        "antigravity",
        "PreInvocation",
        json!({"invocationNum": num}),
    )
}

fn write_payload(path: &str) -> Value {
    json!({"tool_name": "Write", "tool_input": {"file_path": path, "content": "x"}})
}

fn antigravity_write(path: &str) -> Value {
    json!({"toolCall": {"name": "write_file", "args": {"Path": path, "Content": "x"}}})
}

fn bash() -> Value {
    json!({"tool_name": "Bash", "tool_input": {"command": "true"}, "tool_response": {}})
}

/// The state of `agent`'s session `s1`.
fn state(fx: &Fx, agent: &str) -> Option<Value> {
    let path = fx.at(&format!("foo-local/.state/sessions/{agent}-s1.json"));
    let text = fs::read_to_string(path).ok()?;
    Some(serde_json::from_str(&text).unwrap())
}

/// The note of the branch `topic` at HEAD, written.
fn topic_note(fx: &Fx) -> String {
    let path = fx.note_at("topic.md");
    put_note(&path, "refs/heads/topic", &fx.head());
    path
}

fn draft(fx: &Fx, text: &str) {
    put(&fx.at("foo-local/draft.md"), text);
}

fn commit_checkout(fx: &Fx, name: &str) {
    put(&fx.at(&format!("foo/{name}")), "a\n");
    fx.git(&["-C", "foo", "add", name]);
    fx.git(&[&IDENTITY[..], &["-C", "foo", "commit", "-q", "-m", name]].concat());
}

/// This branch's note at HEAD, committed, and a session started.
fn start_with_note(fx: &Fx) {
    fx.write_note(&fx.head());
    fx.commit_sidecar("note");
    claude(fx, "SessionStart");
}

/// This branch's note for `head`, rewritten by the session and committed.
fn rewrite_note(fx: &Fx, head: &str) {
    fx.write_note(head);
    call(fx, "claude", "PostToolUse", write_payload(&fx.note()));
    fx.commit_sidecar("rewritten");
}

/// This branch's note at HEAD with `text`, written by another and committed.
fn theirs(fx: &Fx, text: &str) {
    let head = fx.head();
    put(
        &fx.note(),
        format!("branch: refs/heads/main\nhead: {head}\n\n{text}\n"),
    );
    fx.commit_sidecar(text);
}

/// Stop tells that this branch's note is stale.
fn assert_told_stale(fx: &Fx) {
    let notices = claude(fx, "Stop").notices();
    assert!(notices.contains("note for main is stale"), "{notices}");
}

/// What tells that another changed this branch's note.
fn changed_note(fx: &Fx) -> String {
    format!(
        "oss-sidecar: the handoff note {} changed since this session last read or wrote it; \
         re-read it before rewriting it.",
        fx.note()
    )
}

fn switch(fx: &Fx, args: &[&str]) {
    fx.git(&[&["-C", "foo", "checkout", "-q"][..], args].concat());
}

/// The Git commands a call ran, one line each, through a Git that logs
/// them.
fn git_calls(fx: &Fx, agent: &str, event: &str, fields: Value) -> (Out, Vec<String>) {
    let log = fx.at("spy.log");
    let payload = payload(agent, &fx.at("foo"), fields);
    let first = format!("echo \"$*\" >> '{log}'");
    let out = fx.call_with(agent, event, &payload, &first, ROOMY);
    let calls = fs::read_to_string(&log).unwrap_or_default();
    let _ = fs::remove_file(log);
    (out, calls.lines().map(str::to_owned).collect())
}

/// Runs Claude Code's `event` with a Git that first runs the shell line
/// `first`, within `budget` milliseconds.
fn claude_with(fx: &Fx, event: &str, first: &str, budget: &str) -> Out {
    let payload = payload("claude", &fx.at("foo"), json!({}));
    fx.call_with("claude", event, &payload, first, budget)
}

/// Starting Git is most of the time a hook takes.
#[test]
fn one_call_finds_the_worktree_and_the_common_dir() {
    let fx = Fx::new();
    let (out, calls) = git_calls(&fx, "claude", "SessionStart", json!({}));
    assert!(out.context().contains(&fx.pointer()), "{}", out.json);
    let asked = calls
        .iter()
        .filter(|call| call.contains("--show-toplevel") || call.contains("--git-common-dir"));
    assert_eq!(asked.count(), 1, "{calls:?}");
}

// --- Session state -----------------------------------------------------------

#[test]
fn the_prompt_after_a_session_start_adds_nothing() {
    let fx = Fx::new();
    start_with_note(&fx);
    assert_eq!(claude(&fx, "UserPromptSubmit").json, json!({}));
}

#[test]
fn no_session_id_keeps_no_state() {
    let fx = Fx::new();
    draft(&fx, "x\n");
    let odd = json!({"session_id": "../x"});
    assert_eq!(call(&fx, "claude", "Stop", odd.clone()).json, json!({}));
    call(&fx, "claude", "SessionStart", odd);
    assert!(!fx.exists("foo-local/.state/sessions"));
}

#[test]
fn no_state_where_the_sidecar_does_not_ignore_it() {
    let fx = Fx::new();
    put(&fx.at("foo-local/.gitignore"), "translations/\n");
    fx.commit_sidecar("ignore");
    draft(&fx, "x\n");
    let notices = claude(&fx, "SessionStart").notices();
    assert!(notices.contains(".state/ is not an ignored"), "{notices}");
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    assert!(!fx.exists("foo-local/.state"));
    // Also with only the translations to keep state for, and none at all
    // where the agent shows no notice.
    fx.manifest(1, TRANSLATIONS);
    let notices = claude(&fx, "SessionStart").notices();
    assert!(notices.contains(".state/ is not an ignored"), "{notices}");
    let out = call(&fx, "antigravity", "SessionStart", json!({}));
    assert_eq!(out.json, json!({}));
}

#[test]
fn a_link_that_fails_its_check_gives_a_notice() {
    let fx = Fx::new();
    let other = "https://github.com/example/other.git";
    fx.git(&["-C", "foo", "remote", "set-url", "origin", other]);
    let out = claude(&fx, "Stop");
    let keys: Vec<_> = out.json.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["systemMessage"]);
    assert!(
        out.notices().contains("does not check out"),
        "{:?}",
        out.json
    );
}

#[test]
fn a_tool_call_without_a_write_or_drift_runs_no_git() {
    let fx = Fx::new();
    let (out, calls) = git_calls(&fx, "claude", "PostToolUse", bash());
    assert_eq!(out.json, json!({}));
    assert_eq!(calls, Vec::<String>::new());
}

#[test]
fn a_model_call_with_nothing_held_reads_only_the_link() {
    let fx = Fx::new();
    let fields = json!({"invocationNum": 3});
    let (out, calls) = git_calls(&fx, "antigravity", "PreInvocation", fields);
    assert_eq!(out.json, json!({}));
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].contains("config --local --get"), "{calls:?}");
}

#[test]
fn only_the_first_link_is_looked_at_for_what_is_held() {
    let fx = Fx::new();
    let other = topic_note(&fx);
    call(&fx, "antigravity", "PostToolUse", antigravity_write(&other));
    fx.git(&["init", "-q", "bar"]);
    fs::create_dir(fx.at("bar-local")).unwrap();
    fx.git(&[
        "-C",
        "bar",
        "config",
        "oss-sidecar.store",
        &fx.at("bar-local"),
    ]);
    let (foo, bar) = (fx.at("foo"), fx.at("bar"));
    let first = |paths: [&str; 2]| {
        let fields = json!({"invocationNum": 1, "workspacePaths": paths});
        call_in(&fx, "antigravity", "PreInvocation", paths[0], fields)
    };
    assert_eq!(first([&bar, &foo]).json, json!({}));
    assert!(antigravity_context(&first([&foo, &bar])).contains("another branch"));
}

#[test]
fn events_of_another_agent_are_ignored() {
    let fx = Fx::new();
    // With something held for the next call, which each of its own would give.
    let held = json!({"soon": ["held"], "pending": ["held"]});
    for (agent, event) in [
        ("codex", "PreInvocation"),
        ("antigravity", "UserPromptSubmit"),
    ] {
        let path = fx.at(&format!("foo-local/.state/sessions/{agent}-s1.json"));
        put(&path, held.to_string());
        let out = call(&fx, agent, event, json!({"invocationNum": 0}));
        assert_eq!(out.json, json!({}), "{agent}");
        assert_eq!(state(&fx, agent), Some(held.clone()), "{agent}");
    }
    let own = call(&fx, "codex", "UserPromptSubmit", json!({}));
    assert_eq!(own.context()[..2], ["held", "held"]);
}

#[test]
fn a_deadline_before_the_save_loses_nothing_held() {
    let fx = Fx::new();
    draft(&fx, "x\n");
    claude(&fx, "Stop");
    let first = "case \"$*\" in *symbolic-ref*) /bin/sleep 30;; esac";
    let out = claude_with(&fx, "UserPromptSubmit", first, "1000");
    out.assert_timed_out();
    assert!(out.context().is_empty(), "{:?}", out.json);
    let context = claude(&fx, "UserPromptSubmit").context();
    assert!(
        context[0].contains("uncommitted changes: draft.md."),
        "{context:?}"
    );
}

#[test]
fn a_failed_save_keeps_held_notices_for_the_next_call() {
    let fx = Fx::new();
    if fx.as_root() {
        return;
    }
    draft(&fx, "x\n");
    claude(&fx, "Stop");
    let sessions = "foo-local/.state/sessions";
    fx.chmod(sessions, 0o500);
    let out = claude(&fx, "UserPromptSubmit");
    fx.chmod(sessions, 0o700);
    assert!(
        out.json.get("hookSpecificOutput").is_none(),
        "{:?}",
        out.json
    );
    assert!(
        out.notices().contains("the hook failed ("),
        "{:?}",
        out.json
    );
    let context = claude(&fx, "UserPromptSubmit").context();
    assert!(
        context[0].contains("uncommitted changes: draft.md."),
        "{context:?}"
    );
}

// --- Writes ------------------------------------------------------------------

#[test]
fn a_write_to_this_branch_note_is_no_change() {
    let fx = Fx::new();
    start_with_note(&fx);
    put(
        &fx.note(),
        format!(
            "branch: refs/heads/main\nhead: {}\n\n## Next\n\n- more\n",
            fx.head()
        ),
    );
    let out = call(&fx, "claude", "PostToolUse", write_payload(&fx.note()));
    assert_eq!(out.json, json!({}));
    fx.commit_sidecar("more");
    assert_eq!(claude(&fx, "Stop").json, json!({}));
}

#[test]
fn what_the_lint_finds_in_this_branch_note_is_told_now() {
    let fx = Fx::new();
    fx.manifest(
        1,
        "[handoff]\nsections = [\"Next\", \"Dropped\", \"Done\"]\nmax_section_lines = 2\n",
    );
    start_with_note(&fx);
    let note = fx.note();
    let header = format!("branch: refs/heads/main\nhead: {}\n\n", fx.head());
    let want = format!(
        "oss-sidecar: after a write, `oss-sidecar handoff lint` found:\n\
         too-long  {note}: line 4: section 'Next' has 3 lines; at most 2\n\
         section   {note}: line 9: section 'Later' is not one of 'Next', 'Dropped', 'Done'"
    );
    // Told again while it stays, and each write is the session's own.
    for item in ["b", "c"] {
        put(
            &note,
            format!("{header}## Next\n\n- a\n- {item}\n\n## Later\n"),
        );
        let out = call(&fx, "claude", "PostToolUse", write_payload(&note));
        assert_eq!(out.context().join("\n"), want);
        assert_eq!(out.notices(), want);
    }
    let stopped = claude(&fx, "Stop").notices();
    assert!(!stopped.contains("changed since"), "{stopped}");
    call(&fx, "antigravity", "PostToolUse", antigravity_write(&note));
    assert_eq!(state(&fx, "antigravity").unwrap()["soon"], json!([want]));
    assert_eq!(antigravity_context(&invocation(&fx, 1)), want);

    put(&note, format!("{header}## Next\n\n- a\n"));
    let out = call(&fx, "claude", "PostToolUse", write_payload(&note));
    assert_eq!(out.json, json!({}));
    fs::remove_file(&note).unwrap();
    let patch = format!("*** Begin Patch\n*** Delete File: {note}\n*** End Patch");
    let fields = json!({"tool_name": "apply_patch", "tool_input": {"command": patch}});
    assert_eq!(call(&fx, "codex", "PostToolUse", fields).json, json!({}));
    let state = state(&fx, "codex").unwrap();
    assert_eq!(state["seen"].get(&note), Some(&Value::Null), "{state}");
}

#[test]
fn a_write_to_another_branch_note_is_told_now() {
    let fx = Fx::new();
    let other = topic_note(&fx);
    let mut edit = write_payload(&other);
    edit["tool_name"] = json!("Edit");
    let edited = call(&fx, "claude", "PostToolUse", edit);
    let out = call(&fx, "claude", "PostToolUse", write_payload(&other));
    assert_eq!(edited.json, out.json);
    assert_eq!(
        out.json["hookSpecificOutput"]["hookEventName"],
        "PostToolUse"
    );
    let [line] = &out.context()[..] else {
        panic!("{:?}", out.json)
    };
    let want = format!(
        "oss-sidecar: {other} is the handoff note of another branch, not of main, the branch \
         here; this branch's note is {}.",
        fx.note()
    );
    assert_eq!(*line, want);
    assert_eq!(out.notices(), want);
}

#[test]
fn a_write_outside_the_notes_checks_no_link() {
    let fx = Fx::new();
    let nested = fx.note_at("sub/x.md");
    put(&nested, "x\n");
    let readme = fx.at("foo/README.md");
    // The link is found, and nothing more, or not even that for a file that
    // no module reads.
    for (path, count) in [(fx.at("foo/notes.txt"), 0), (nested, 2), (readme, 2)] {
        let (out, calls) = git_calls(&fx, "claude", "PostToolUse", write_payload(&path));
        assert_eq!(out.json, json!({}), "{path}");
        assert_eq!(calls.len(), count, "{path}: {calls:?}");
    }
    let path = fx.at("foo/notes.txt");
    let (_, calls) = git_calls(&fx, "antigravity", "PostToolUse", antigravity_write(&path));
    assert_eq!(calls, Vec::<String>::new());
    assert_eq!(state(&fx, "claude"), None);
}

#[test]
fn this_branch_note_through_a_symlinked_directory() {
    let fx = Fx::new();
    fs::create_dir(fx.at("foo-local/notes")).unwrap();
    symlink("notes", fx.at("foo-local/handoff")).unwrap();
    start_with_note(&fx);
    for note in [fx.note(), fx.at("foo-local/notes/main.md")] {
        let text = format!("{}\nFrom {note}.\n", fs::read_to_string(&note).unwrap());
        put(&note, text);
        let out = call(&fx, "claude", "PostToolUse", write_payload(&note));
        assert_eq!(out.json, json!({}), "{note}");
        // Stop would tell of a change that the hook did not take for a write.
        fx.commit_sidecar("more");
        assert_eq!(claude(&fx, "Stop").json, json!({}), "{note}");
    }
}

#[test]
fn a_note_is_known_through_a_symlink_of_any_name() {
    let fx = Fx::new();
    let other = topic_note(&fx);
    symlink(&other, fx.at("current")).unwrap();
    let out = call(
        &fx,
        "claude",
        "PostToolUse",
        write_payload(&fx.at("current")),
    );
    let [line] = &out.context()[..] else {
        panic!("{:?}", out.json)
    };
    assert!(line.contains(&other), "{line}");
}

#[test]
fn codex_patch_paths_are_relative_to_the_session() {
    let fx = Fx::new();
    let other = topic_note(&fx);
    let relative = ["..", "foo-local", "handoff", "topic.md"].join("/");
    let patch = format!("*** Begin Patch\n*** Add File: {relative} \n+x\n*** End Patch");
    let fields = json!({"tool_name": "apply_patch", "tool_input": {"command": patch}});
    let out = call(&fx, "codex", "PostToolUse", fields);
    let [line] = &out.context()[..] else {
        panic!("{:?}", out.json)
    };
    assert!(
        line.contains(&format!("{other} is the handoff note of another branch")),
        "{line}"
    );
}

#[test]
fn antigravity_hears_of_a_write_at_its_next_call() {
    let fx = Fx::new();
    let other = topic_note(&fx);
    let out = call(&fx, "antigravity", "PostToolUse", antigravity_write(&other));
    assert_eq!(out.json, json!({}));
    assert!(antigravity_context(&invocation(&fx, 1)).contains("another branch"));
    assert_eq!(invocation(&fx, 2).json, json!({}));
}

#[test]
fn antigravity_skips_a_failed_write() {
    let fx = Fx::new();
    let other = topic_note(&fx);
    let tool = json!({"name": "edit_file", "args": {"Path": other}});
    let fields = json!({"toolCall": tool, "error": "target not found"});
    call(&fx, "antigravity", "PostToolUse", fields);
    assert_eq!(invocation(&fx, 1).json, json!({}));
    call(&fx, "antigravity", "PostToolUse", json!({"toolCall": tool}));
    assert!(antigravity_context(&invocation(&fx, 1)).contains("another branch"));
}

#[test]
fn a_detached_head_makes_every_note_another() {
    let fx = Fx::new();
    switch(&fx, &["--detach"]);
    fx.write_note(&fx.head());
    let out = call(&fx, "claude", "PostToolUse", write_payload(&fx.note()));
    let [line] = &out.context()[..] else {
        panic!("{:?}", out.json)
    };
    assert!(line.contains("HEAD is detached here"), "{line}");
}

// --- Stop --------------------------------------------------------------------

#[test]
fn a_note_changed_by_another_session_is_told_once() {
    let fx = Fx::new();
    start_with_note(&fx);
    theirs(&fx, "one");
    let out = claude(&fx, "Stop");
    // Never a decision or context at Stop.
    let keys: Vec<_> = out.json.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["systemMessage"]);
    let want = changed_note(&fx);
    assert_eq!(out.notices(), want);
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    // The model hears it with the next prompt that a turn ends for, once.
    for _ in 0..2 {
        assert_eq!(
            claude(&fx, "UserPromptSubmit").context(),
            [changed_note(&fx)]
        );
    }
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    assert_eq!(claude(&fx, "UserPromptSubmit").json, json!({}));
}

#[test]
fn a_branch_change_with_a_missing_note() {
    let fx = Fx::new();
    start_with_note(&fx);
    switch(&fx, &["-b", "topic"]);
    let out = claude(&fx, "Stop");
    let want = format!(
        "oss-sidecar: the branch or HEAD changed in this session, and the handoff note for \
         topic is missing: {}.",
        fx.note_at("topic.md")
    );
    assert_eq!(out.notices(), want);
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    let context = claude(&fx, "UserPromptSubmit").context();
    assert_eq!(context, [line_for(&fx.note_at("topic.md"), "missing")]);
}

#[test]
fn the_next_turn_hears_how_the_note_is_by_then() {
    let fx = Fx::new();
    start_with_note(&fx);
    commit_checkout(&fx, "a.txt");
    assert_told_stale(&fx);
    // Another session wrote it meanwhile.
    fx.write_note(&fx.head());
    let context = claude(&fx, "UserPromptSubmit").context();
    assert_eq!(context, [changed_note(&fx), line_for(&fx.note(), "fresh")]);
    assert_eq!(
        claude(&fx, "UserPromptSubmit").context(),
        [changed_note(&fx)]
    );
}

#[test]
fn without_a_session_start_the_first_stop_takes_the_start() {
    let fx = Fx::new();
    fx.write_note(&fx.head());
    fx.commit_sidecar("note");
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    let state = state(&fx, "claude").unwrap();
    assert_eq!(state["start"], json!(["refs/heads/main", fx.head()]));
    switch(&fx, &["-b", "topic"]);
    let notices = claude(&fx, "Stop").notices();
    assert!(
        notices.contains("the handoff note for topic is missing"),
        "{notices}"
    );
}

#[test]
fn a_new_commit_makes_the_note_stale_until_rewritten() {
    let fx = Fx::new();
    start_with_note(&fx);
    commit_checkout(&fx, "a.txt");
    assert_told_stale(&fx);
    // Rewritten by this session: nothing more to say.
    rewrite_note(&fx, &fx.head());
    put(&fx.at("foo/b.txt"), "b\n");
    assert_eq!(claude(&fx, "Stop").json, json!({}));
}

#[test]
fn a_return_to_the_start_makes_a_rewritten_note_stale() {
    let fx = Fx::new();
    start_with_note(&fx);
    commit_checkout(&fx, "a.txt");
    rewrite_note(&fx, &fx.head());
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    fx.git(&["-C", "foo", "reset", "-q", "--soft", "HEAD~1"]);
    assert_told_stale(&fx);
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    let context = claude(&fx, "UserPromptSubmit").context();
    assert_eq!(context, [line_for(&fx.note(), "stale")]);
}

#[test]
fn each_return_to_the_start_is_told() {
    let fx = Fx::new();
    start_with_note(&fx);
    let a = fx.head();
    commit_checkout(&fx, "a.txt");
    let b = fx.head();
    rewrite_note(&fx, &b);
    for _ in 0..2 {
        fx.git(&["-C", "foo", "reset", "-q", "--soft", &b]);
        assert_eq!(claude(&fx, "Stop").json, json!({}));
        fx.git(&["-C", "foo", "reset", "-q", "--soft", &a]);
        assert_told_stale(&fx);
    }
}

#[test]
fn a_missing_note_is_told_once_though_another_is_fresh() {
    let fx = Fx::new();
    fx.git(&["-C", "foo", "branch", "topic"]);
    start_with_note(&fx);
    commit_checkout(&fx, "a.txt");
    rewrite_note(&fx, &fx.head());
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    let mut told = Vec::new();
    for _ in 0..2 {
        switch(&fx, &["topic"]);
        told.push(claude(&fx, "Stop").notices());
        switch(&fx, &["main"]);
        assert_eq!(claude(&fx, "Stop").json, json!({}));
    }
    assert!(told[0].contains("note for topic is missing"), "{told:?}");
    assert_eq!(told[1], "");
}

#[test]
fn a_note_made_stale_where_it_was_fresh_is_told() {
    let fx = Fx::new();
    start_with_note(&fx);
    let a = fx.head();
    commit_checkout(&fx, "a.txt");
    rewrite_note(&fx, &fx.head());
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    // The start did not move to where the note was fresh.
    rewrite_note(&fx, &a);
    assert_told_stale(&fx);
    assert_eq!(claude(&fx, "Stop").json, json!({}));
}

#[test]
fn uncommitted_changes_are_told_when_they_change() {
    let fx = Fx::new();
    draft(&fx, "x\n");
    let store = fx.at("foo-local");
    let out = claude(&fx, "Stop");
    assert_eq!(
        out.notices(),
        format!(
            "oss-sidecar: when a turn was about to end, the sidecar {store} had uncommitted changes: \
             draft.md."
        )
    );
    // The same path and state.
    draft(&fx, "y\n");
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    for i in 0..6 {
        put(&fx.at(&format!("foo-local/n{i}.md")), "x\n");
    }
    let notices = claude(&fx, "Stop").notices();
    assert!(
        notices.contains("draft.md, n0.md, n1.md, n2.md, n3.md and 2 more."),
        "{notices}"
    );
    fx.commit_sidecar("all");
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    assert!(state(&fx, "claude").unwrap().get("uncommitted").is_none());
    draft(&fx, "z\n");
    assert!(claude(&fx, "Stop").notices().contains("draft.md."));
}

#[test]
fn antigravity_hears_stop_notices_at_the_next_turn_even_after_a_continued_one() {
    let fx = Fx::new();
    draft(&fx, "x\n");
    assert_eq!(call(&fx, "antigravity", "Stop", json!({})).json, json!({}));
    // Another hook continued the turn: its next call is no turn start.
    assert_eq!(invocation(&fx, 2).json, json!({}));
    let context = antigravity_context(&invocation(&fx, 0));
    assert!(
        context.contains("uncommitted changes: draft.md."),
        "{context}"
    );
}

#[test]
fn a_note_changed_before_a_compaction_is_told_all_the_same() {
    let fx = Fx::new();
    start_with_note(&fx);
    theirs(&fx, "one");
    claude(&fx, "SessionStart");
    let changed = "changed since this session last read or wrote it";
    let notices = claude(&fx, "Stop").notices();
    assert!(notices.contains(changed), "{notices}");
    // Nor does a turn on another branch in between lose it.
    switch(&fx, &["-b", "topic"]);
    claude(&fx, "UserPromptSubmit");
    theirs(&fx, "two");
    switch(&fx, &["main"]);
    let context = claude(&fx, "UserPromptSubmit").context();
    assert!(context.contains(&changed_note(&fx)), "{context:?}");
    assert_eq!(claude(&fx, "Stop").json, json!({}));
}

#[test]
fn a_session_start_again_keeps_the_start() {
    let fx = Fx::new();
    start_with_note(&fx);
    commit_checkout(&fx, "a.txt");
    // As after compaction.
    claude(&fx, "SessionStart");
    assert_told_stale(&fx);
}

#[test]
fn a_session_started_detached() {
    let fx = Fx::new();
    switch(&fx, &["--detach"]);
    claude(&fx, "SessionStart");
    switch(&fx, &["-b", "topic"]);
    let notices = claude(&fx, "Stop").notices();
    assert!(
        notices.contains("the handoff note for topic is missing"),
        "{notices}"
    );
}

#[test]
fn missing_then_stale_at_the_same_head() {
    let fx = Fx::new();
    start_with_note(&fx);
    switch(&fx, &["-b", "topic"]);
    assert!(claude(&fx, "Stop").notices().contains("is missing"));
    put_note(&fx.note_at("topic.md"), "refs/heads/topic", &"0".repeat(40));
    assert!(claude(&fx, "Stop").notices().contains("is stale"));
}

#[test]
fn a_missing_note_needs_no_head() {
    let fx = Fx::new();
    start_with_note(&fx);
    switch(&fx, &["-b", "topic"]);
    let first = "case \"$*\" in *--verify*) exit 128;; esac";
    let notices = claude_with(&fx, "Stop", first, ROOMY).notices();
    assert!(
        notices.contains("the handoff note for topic is missing"),
        "{notices}"
    );
}

#[test]
fn a_note_that_is_no_file_leaves_other_notices() {
    let fx = Fx::new();
    start_with_note(&fx);
    fs::remove_file(fx.note()).unwrap();
    fs::create_dir(fx.note()).unwrap();
    draft(&fx, "x\n");
    let notices = claude(&fx, "Stop").notices();
    assert!(notices.contains("draft.md"), "{notices}");
}

#[test]
fn a_failed_status_is_told_once() {
    let fx = Fx::new();
    let first = "case \"$*\" in *'status --porcelain -z --untracked-files=all') exit 128;; esac";
    let notices = claude_with(&fx, "Stop", first, ROOMY).notices();
    assert!(
        notices.contains("`git status` failed in the sidecar"),
        "{notices}"
    );
    assert_eq!(claude_with(&fx, "Stop", first, ROOMY).json, json!({}));
}

#[test]
fn a_slow_status_costs_none_of_the_other_notices() {
    let fx = Fx::new();
    start_with_note(&fx);
    commit_checkout(&fx, "a.txt");
    let slow = "case \"$*\" in *'status --porcelain -z --untracked-files=all') \
                exec /bin/sleep 30;; esac";
    let out = claude_with(&fx, "Stop", slow, ROOMY);
    let notices = out.notices();
    for part in ["note for main is stale", "`git status` took too long in"] {
        assert!(notices.contains(part), "{notices}");
    }
    assert!(!notices.contains("ran out of time"), "{notices}");
    // Told once, however it gives no answer.
    let failed = "case \"$*\" in *'status --porcelain -z --untracked-files=all') exit 128;; esac";
    assert_eq!(claude_with(&fx, "Stop", failed, ROOMY).json, json!({}));
}

#[test]
fn without_time_for_a_status_the_next_stop_looks() {
    let fx = Fx::new();
    draft(&fx, "x\n");
    // Less than Stop keeps for what follows.
    assert_eq!(claude_with(&fx, "Stop", "", "1900").json, json!({}));
    let notices = claude(&fx, "Stop").notices();
    assert!(notices.contains("draft.md"), "{notices}");
}

// --- The next turn -----------------------------------------------------------

#[test]
fn a_branch_change_is_told_once_at_the_next_prompt() {
    let fx = Fx::new();
    claude(&fx, "SessionStart");
    switch(&fx, &["-b", "topic"]);
    let context = claude(&fx, "UserPromptSubmit").context();
    assert_eq!(context, [line_for(&fx.note_at("topic.md"), "missing")]);
    assert_eq!(claude(&fx, "UserPromptSubmit").json, json!({}));
}

#[test]
fn a_changed_note_is_told_until_a_turn_ends() {
    let fx = Fx::new();
    start_with_note(&fx);
    theirs(&fx, "one");
    for _ in 0..2 {
        assert_eq!(
            claude(&fx, "UserPromptSubmit").context(),
            [changed_note(&fx)]
        );
    }
    // Told already.
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    assert_eq!(claude(&fx, "UserPromptSubmit").json, json!({}));
    // Another change in the turn.
    theirs(&fx, "two");
    assert_eq!(
        claude(&fx, "UserPromptSubmit").context(),
        [changed_note(&fx)]
    );
    theirs(&fx, "three");
    assert_eq!(claude(&fx, "Stop").notices(), changed_note(&fx));
    // Once, though Stop told of an earlier change.
    theirs(&fx, "four");
    assert_eq!(
        claude(&fx, "UserPromptSubmit").context(),
        [changed_note(&fx)]
    );
}

/// This branch's note and that of `topic`, a branch at HEAD, and a session that
/// saw both.
fn two_branches() -> Fx {
    let fx = Fx::new();
    fx.git(&["-C", "foo", "branch", "topic"]);
    topic_note(&fx);
    start_with_note(&fx);
    switch(&fx, &["topic"]);
    claude(&fx, "UserPromptSubmit");
    switch(&fx, &["main"]);
    claude(&fx, "UserPromptSubmit");
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    fx
}

#[test]
fn a_changed_note_told_at_a_prompt_taken_back_is_told_after_a_switch() {
    let fx = two_branches();
    theirs(&fx, "one");
    assert_eq!(
        claude(&fx, "UserPromptSubmit").context(),
        [changed_note(&fx)]
    );
    // Taken back, and sent again on the other branch.
    switch(&fx, &["topic"]);
    let context = claude(&fx, "UserPromptSubmit").context();
    assert_eq!(context, [line_for(&fx.note_at("topic.md"), "fresh")]);
    switch(&fx, &["main"]);
    assert_eq!(claude(&fx, "Stop").notices(), changed_note(&fx));
}

#[test]
fn a_changed_note_is_told_once_though_the_turn_ends_elsewhere() {
    for (args, writes) in [
        (&["topic"][..], false),
        (&["topic"], true),
        (&["--detach"], false),
    ] {
        let fx = two_branches();
        theirs(&fx, "one");
        assert_eq!(
            claude(&fx, "UserPromptSubmit").context(),
            [changed_note(&fx)]
        );
        switch(&fx, args);
        if writes {
            call(
                &fx,
                "claude",
                "PostToolUse",
                write_payload(&topic_note(&fx)),
            );
        }
        assert_eq!(claude(&fx, "Stop").json, json!({}));
        claude(&fx, "UserPromptSubmit");
        switch(&fx, &["main"]);
        let context = claude(&fx, "UserPromptSubmit").context();
        assert_eq!(context, [line_for(&fx.note(), "fresh")], "{args:?}");
    }
}

#[test]
fn stop_tells_of_a_changed_note_once_though_a_turn_started_elsewhere() {
    let fx = Fx::new();
    fx.git(&["-C", "foo", "branch", "topic"]);
    topic_note(&fx);
    start_with_note(&fx);
    theirs(&fx, "one");
    assert_eq!(claude(&fx, "Stop").notices(), changed_note(&fx));
    switch(&fx, &["topic"]);
    claude(&fx, "UserPromptSubmit");
    switch(&fx, &["main"]);
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    let context = claude(&fx, "UserPromptSubmit").context();
    assert_eq!(context[0], changed_note(&fx));
}

#[test]
fn a_write_over_a_change_that_only_stop_told_of_is_told() {
    let undone = "check that the write did not undo that change.";
    let fx = Fx::new();
    start_with_note(&fx);
    theirs(&fx, "one");
    // The turn goes on after it, for another hook.
    assert_eq!(claude(&fx, "Stop").notices(), changed_note(&fx));
    fx.write_note(&fx.head());
    let write = || call(&fx, "claude", "PostToolUse", write_payload(&fx.note()));
    let out = write();
    assert!(out.context().concat().contains(undone), "{:?}", out.json);
    assert!(out.notices().contains(undone), "{:?}", out.json);
    assert!(!write().notices().contains(undone));
    fx.commit_sidecar("mine");
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    assert_eq!(claude(&fx, "UserPromptSubmit").json, json!({}));
    // Not once the start of a turn told the model.
    theirs(&fx, "two");
    assert_eq!(claude(&fx, "Stop").notices(), changed_note(&fx));
    claude(&fx, "UserPromptSubmit");
    fx.write_note(&fx.head());
    assert!(!write().notices().contains(undone));
}

#[test]
fn antigravity_hears_of_a_write_over_a_change_at_the_next_call() {
    let fx = Fx::new();
    fx.write_note(&fx.head());
    fx.commit_sidecar("note");
    call(&fx, "antigravity", "SessionStart", json!({}));
    invocation(&fx, 0);
    theirs(&fx, "one");
    let stop = json!({"terminationReason": "NO_TOOL_CALL", "executionNum": 0});
    call(&fx, "antigravity", "Stop", stop);
    fx.write_note(&fx.head());
    let write = antigravity_write(&fx.note());
    call(&fx, "antigravity", "PostToolUse", write);
    let context = antigravity_context(&invocation(&fx, 1));
    assert!(context.contains("did not undo that change"), "{context}");
}

#[test]
fn a_note_put_back_over_the_sessions_own_is_told() {
    let fx = Fx::new();
    start_with_note(&fx);
    theirs(&fx, "one");
    // By Stop, and by the start of the turn.
    assert_eq!(claude(&fx, "Stop").notices(), changed_note(&fx));
    claude(&fx, "UserPromptSubmit");
    rewrite_note(&fx, &fx.head());
    theirs(&fx, "one");
    assert_eq!(claude(&fx, "Stop").notices(), changed_note(&fx));
    assert_eq!(
        claude(&fx, "UserPromptSubmit").context(),
        [changed_note(&fx)]
    );
}

#[test]
fn a_detached_head_is_told_at_the_next_prompt() {
    let fx = Fx::new();
    claude(&fx, "SessionStart");
    switch(&fx, &["--detach"]);
    assert_eq!(claude(&fx, "UserPromptSubmit").context(), [DETACHED]);
}

#[test]
fn antigravity_tells_only_at_the_turn_start() {
    let fx = Fx::new();
    call(&fx, "antigravity", "SessionStart", json!({}));
    switch(&fx, &["-b", "topic"]);
    assert_eq!(invocation(&fx, 1).json, json!({}));
    let context = antigravity_context(&invocation(&fx, 0));
    assert!(context.contains("topic.md (missing)"), "{context}");
}

#[test]
fn sessions_keep_their_own_state() {
    let fx = Fx::new();
    let session = |id: &str| json!({"session_id": id});
    call(&fx, "claude", "SessionStart", session("a"));
    switch(&fx, &["-b", "topic"]);
    call(&fx, "claude", "SessionStart", session("b"));
    assert_ne!(
        call(&fx, "claude", "UserPromptSubmit", session("a")).json,
        json!({})
    );
    assert_eq!(
        call(&fx, "claude", "UserPromptSubmit", session("b")).json,
        json!({})
    );
}

#[test]
fn a_newer_manifest_has_the_note_told_but_not_checked() {
    let fx = Fx::new();
    fx.manifest(2, HANDOFF);
    fx.commit_sidecar("newer");
    claude(&fx, "SessionStart");
    let saved = state(&fx, "claude").unwrap();
    assert!(
        saved.get("start").is_none() && saved.get("seen").is_none(),
        "{saved}"
    );
    switch(&fx, &["-b", "topic"]);
    assert_eq!(claude(&fx, "Stop").json, json!({}));
    let topic = fx.note_at("topic.md");
    let context = claude(&fx, "UserPromptSubmit").context();
    assert_eq!(
        context,
        [format!(
            "The handoff note for this branch is {topic} (unknown)."
        )]
    );
    assert!(state(&fx, "claude").unwrap().get("seen").is_none());
    let other = fx.note_at("other.md");
    put_note(&other, "refs/heads/other", &fx.head());
    let out = call(&fx, "claude", "PostToolUse", write_payload(&other));
    assert_eq!(out.json, json!({}));
}

#[test]
fn without_the_handoff_module_only_uncommitted_changes() {
    let fx = Fx::new();
    fx.manifest(1, "");
    fx.commit_sidecar("no handoff");
    claude(&fx, "SessionStart");
    switch(&fx, &["-b", "topic"]);
    assert_eq!(claude(&fx, "UserPromptSubmit").json, json!({}));
    draft(&fx, "x\n");
    let notices = claude(&fx, "Stop").notices();
    assert!(
        notices.contains("uncommitted changes: draft.md."),
        "{notices}"
    );
}

// --- The restore of .codex/ after tool calls ---------------------------------

fn config(fx: &Fx) -> String {
    fx.at("foo/.codex/config.toml")
}

fn want(fx: &Fx) -> String {
    fx.codex(&fx.at("foo-local"))
}

fn notices(out: &Out) -> Vec<String> {
    out.notices().lines().map(str::to_owned).collect()
}

#[test]
fn a_change_by_a_tool_is_restored_after_the_call() {
    let fx = Fx::new();
    put(&config(&fx), "changed = 1\n");
    let told = notices(&call(&fx, "claude", "PostToolUse", bash()));
    assert_eq!(fx.read("foo/.codex/config.toml"), want(&fx));
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(
        told[0].contains("which is not what the tool writes, to "),
        "{told:?}"
    );
    assert_eq!(told[1], format!("oss-sidecar: restored {}.", config(&fx)));
    put(&config(&fx), "changed = 1\n");
    call(&fx, "claude", "PostToolUse", write_payload(&config(&fx)));
    assert_eq!(fx.read("foo/.codex/config.toml"), want(&fx));
}

#[test]
fn stop_restores_too() {
    let fx = Fx::new();
    fs::remove_file(config(&fx)).unwrap();
    let told = notices(&call(
        &fx,
        "claude",
        "Stop",
        json!({"stop_hook_active": false}),
    ));
    assert_eq!(fx.read("foo/.codex/config.toml"), want(&fx));
    assert!(
        told.contains(&format!("oss-sidecar: restored {}.", config(&fx))),
        "{told:?}"
    );
}

#[test]
fn a_deadline_after_the_restore_still_tells_of_it() {
    let fx = Fx::new();
    fs::remove_file(config(&fx)).unwrap();
    // The first that Git is asked in the sidecar comes after the repair.
    let first = format!(
        "case $PWD in '{}') exec /bin/sleep 30;; esac",
        fx.at("foo-local")
    );
    let payload = payload("claude", &fx.at("foo"), bash());
    let out = fx.call_with("claude", "PostToolUse", &payload, &first, "2000");
    out.assert_timed_out();
    assert_eq!(fx.read("foo/.codex/config.toml"), want(&fx));
    let restored = format!("oss-sidecar: restored {}.", config(&fx));
    assert!(notices(&out).contains(&restored), "{out:?}");
}

#[test]
fn drift_is_looked_for_in_the_project_from_elsewhere_too() {
    let fx = Fx::new();
    for (cwd, event) in [("foo-local", "PostToolUse"), ("home", "Stop")] {
        put(&config(&fx), "changed = 1\n");
        let cwd = fx.at(cwd);
        let input = payload("claude", &cwd, bash()).to_string();
        let mut command = fx.command("claude", event, &cwd);
        command.env("CLAUDE_PROJECT_DIR", fx.at("foo"));
        run(&mut command, input.as_bytes());
        assert_eq!(fx.read("foo/.codex/config.toml"), want(&fx), "{event}");
    }
}

#[test]
fn a_codex_that_became_the_projects_is_looked_into_once() {
    let fx = Fx::new();
    put(&config(&fx), "theirs = 1\n");
    fx.git(&["-C", "foo", "add", "-f", ".codex/config.toml"]);
    let recorded = || fx.recorded().contains(&".codex".to_owned());
    for file in ["a", "b", "c"] {
        put(&fx.at(&format!("foo/.codex/skills/{file}")), file);
    }
    fx.git(&["-C", "foo", "add", ".codex/skills"]);
    assert!(recorded());
    let (out, calls) = git_calls(&fx, "claude", "PostToolUse", bash());
    assert_eq!(out.json, json!({}));
    // One Git reads all that the project has there.
    let read = calls.iter().filter(|call| call.contains("cat-file"));
    assert_eq!(read.count(), 1, "{calls:?}");
    assert_eq!(fx.read("foo/.codex/config.toml"), "theirs = 1\n");
    assert!(!recorded());
    let (_, calls) = git_calls(&fx, "claude", "PostToolUse", bash());
    assert_eq!(calls, Vec::<String>::new());
    // As `link` would have left it.
    let (code, out, err) = fx.run("foo", &["link"]);
    assert_eq!(code, Some(0), "{out}{err}");
}

#[test]
fn what_is_left_in_a_codex_of_the_projects_is_told_and_stays_recorded() {
    let fx = Fx::new();
    let left = |told: &[String]| {
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("is the project's by now"), "{told:?}");
        assert!(fx.recorded().contains(&".codex".to_owned()));
    };
    // The tool's file, beside one of theirs.
    put(&fx.at("foo/.codex/hooks.json"), "{}");
    fx.git(&["-C", "foo", "add", ".codex/hooks.json"]);
    let (out, calls) = git_calls(&fx, "claude", "PostToolUse", bash());
    left(&notices(&out));
    // However much the project has there, it is not read in vain.
    assert!(!calls.iter().any(|c| c.contains("cat-file")), "{calls:?}");
    assert_eq!(fx.read("foo/.codex/config.toml"), want(&fx));
    assert_eq!(call(&fx, "claude", "PostToolUse", bash()).json, json!({}));
    fx.git(&["-C", "foo", "rm", "-q", "--cached", ".codex/hooks.json"]);
    fs::remove_file(fx.at("foo/.codex/hooks.json")).unwrap();
    assert_eq!(call(&fx, "claude", "Stop", json!({})).json, json!({}));
    // The sidecar's path, which got into the index and is gone from the file.
    fx.git(&["-C", "foo", "add", "-f", ".codex/config.toml"]);
    put(&config(&fx), "theirs = 1\n");
    left(&notices(&call(&fx, "claude", "PostToolUse", bash())));
}

#[test]
fn a_copy_of_the_config_in_a_codex_of_the_projects_stays_recorded() {
    let fx = Fx::new();
    put(&fx.at("foo-local/config.md"), "Answer in rhyme.\n");
    fx.stage(".codex/config.toml", "Answer in rhyme.\n");
    // Whatever is in the worktree by then.
    put(&config(&fx), "theirs = 1\n");
    let told = notices(&call(&fx, "claude", "PostToolUse", bash()));
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("a copy of its config.md"), "{told:?}");
    assert!(fx.recorded().contains(&".codex".to_owned()));
}

#[test]
fn drift_is_looked_for_along_the_physical_path() {
    let fx = Fx::new();
    fs::create_dir(fx.at("foo/sub")).unwrap();
    symlink(fx.at("foo/sub"), fx.at("into-sub")).unwrap();
    put(&config(&fx), "changed = 1\n");
    call_in(&fx, "claude", "PostToolUse", &fx.at("into-sub"), bash());
    assert_eq!(fx.read("foo/.codex/config.toml"), want(&fx));
}

#[test]
fn a_problem_is_told_once_until_it_clears() {
    let fx = Fx::new();
    let extra = fx.at("foo/.codex/a.toml");
    put(&extra, "");
    let told = notices(&call(&fx, "claude", "PostToolUse", bash()));
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("a.toml was not written by the tool"),
        "{told:?}"
    );
    assert_eq!(call(&fx, "claude", "PostToolUse", bash()).json, json!({}));
    fs::remove_file(&extra).unwrap();
    call(&fx, "claude", "Stop", json!({"stop_hook_active": false}));
    put(&extra, "");
    assert_eq!(notices(&call(&fx, "claude", "PostToolUse", bash())), told);
}

#[test]
fn a_problem_told_at_session_start_is_not_told_again_after_a_tool() {
    let fx = Fx::new();
    put(&fx.at("foo/.codex/a.toml"), "");
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    let first = notices(&fx.start_session(&fx.at("foo"), ROOMY));
    assert!(first.iter().any(|n| n.contains("a.toml")), "{first:?}");
    assert!(first.iter().any(|n| n.contains("GEMINI.md")), "{first:?}");
    assert_eq!(call(&fx, "claude", "PostToolUse", bash()).json, json!({}));
    // Each session start, resume and compaction included, tells them all.
    assert_eq!(notices(&fx.start_session(&fx.at("foo"), ROOMY)), first);
}

#[test]
fn other_agents_restore_only_at_session_start() {
    let fx = Fx::new();
    put(&config(&fx), "changed = 1\n");
    let patch =
        json!({"tool_name": "apply_patch", "tool_input": {"command": "x"}, "tool_response": ""});
    call(&fx, "codex", "PostToolUse", patch);
    call(&fx, "codex", "Stop", json!({"stop_hook_active": false}));
    assert_eq!(fx.read("foo/.codex/config.toml"), "changed = 1\n");
}

#[test]
fn a_relink_cut_off_is_caught_by_stop() {
    let fx = Fx::new();
    let old = fx.codex("/old-local");
    put(&config(&fx), &old);
    let mut record = fx.record();
    record["codex"]["sha256"] = json!(oss_sidecar::base::digest::sha256(old.as_bytes()));
    fx.set_record(&record);
    call(&fx, "claude", "Stop", json!({"stop_hook_active": false}));
    assert_eq!(fx.read("foo/.codex/config.toml"), want(&fx));
    // The tool's own earlier content goes.
    assert!(!fs::exists(fx.at("foo-local/.state/moved")).unwrap());
}

#[test]
fn a_repair_that_did_not_look_keeps_no_state() {
    let fx = Fx::new();
    let mut record = fx.record();
    record["store"] = json!("/elsewhere");
    fx.set_record(&record);
    put(&config(&fx), "changed = 1\n");
    assert_eq!(call(&fx, "claude", "PostToolUse", bash()).json, json!({}));
    assert_eq!(fx.read("foo/.codex/config.toml"), "changed = 1\n");
    assert!(!fx.exists("foo-local/.state/sessions"));
}

#[test]
fn a_busy_lock_keeps_what_was_told() {
    let fx = Fx::new();
    put(&fx.at("foo/.codex/a.toml"), "");
    assert!(!notices(&call(&fx, "claude", "PostToolUse", bash())).is_empty());
    let lock = oss_sidecar::ownership::lock(&fx.at("foo/.git")).unwrap();
    call(&fx, "claude", "Stop", json!({"stop_hook_active": false}));
    drop(lock);
    assert_eq!(call(&fx, "claude", "PostToolUse", bash()).json, json!({}));
}

// --- A tracked .codex/ -------------------------------------------------------

/// The notices of Claude Code's `event` in `cwd` that tell of a tracked
/// `.codex/`.
fn tracked(fx: &Fx, cwd: &str, event: &str) -> Vec<String> {
    call_in(fx, "claude", event, cwd, json!({})).tracked_warnings()
}

fn track(fx: &Fx, cwd: &str) {
    fx.git(&["-C", cwd, "add", "-f", ".codex/config.toml"]);
}

/// A checkout that Codex trusts and that tracks its `.codex/`.
fn tracked_foo() -> Fx {
    let fx = Fx::new();
    trust(&fx, &fx.at("foo"), "");
    track(&fx, &fx.at("foo"));
    fx
}

#[test]
fn a_check_that_fails_keeps_what_was_told() {
    for broken in ["projects = [\n", "projects = []\n"] {
        let fx = tracked_foo();
        let foo = fx.at("foo");
        assert_eq!(tracked(&fx, &foo, "SessionStart").len(), 1);
        let config = fx.at("home/.codex/config.toml");
        let good = fx.read("home/.codex/config.toml");
        put(&config, broken);
        assert_eq!(tracked(&fx, &foo, "Stop"), Vec::<String>::new());
        put(&config, good);
        // Not told again.
        assert_eq!(tracked(&fx, &foo, "Stop"), Vec::<String>::new(), "{broken}");
    }
}

#[test]
fn a_warning_that_cleared_is_told_again_at_stop() {
    let fx = tracked_foo();
    let foo = fx.at("foo");
    assert_eq!(tracked(&fx, &foo, "SessionStart").len(), 1);
    fx.git(&["-C", "foo", "rm", "-q", "--cached", ".codex/config.toml"]);
    assert_eq!(tracked(&fx, &foo, "SessionStart"), Vec::<String>::new());
    track(&fx, &foo);
    assert_eq!(tracked(&fx, &foo, "Stop").len(), 1);
}

#[test]
fn a_tracked_codex_is_warned_of_when_git_names_no_branch() {
    // With the handoff, Stop asks for the branch too, and so fails later.
    for handoff in [false, true] {
        let fx = tracked_foo();
        if !handoff {
            fx.manifest(1, "");
        }
        let out = claude_with(&fx, "Stop", FAIL_SYMBOLIC_REF, ROOMY);
        let told = out.tracked_warnings();
        assert_eq!(told.len(), 1, "{handoff} {told:?}");
        assert!(told[0].contains("the current branch tracks"), "{told:?}");
        assert_eq!(out.notices().contains("the hook failed ("), handoff);
    }
}

#[test]
fn a_tracked_codex_is_warned_of_when_the_branch_name_is_slow() {
    let first = "case \"$*\" in *symbolic-ref*) /bin/sleep 20;; esac";
    for event in ["SessionStart", "Stop"] {
        let fx = tracked_foo();
        fx.manifest(1, "");
        let told = claude_with(&fx, event, first, "4000").tracked_warnings();
        assert_eq!(told.len(), 1, "{event} {told:?}");
    }
}

#[test]
fn a_tracked_codex_is_warned_of_when_the_save_fails() {
    let fx = Fx::new();
    if fx.as_root() {
        return;
    }
    let foo = fx.at("foo");
    trust(&fx, &foo, "");
    claude(&fx, "SessionStart");
    track(&fx, &foo);
    // Of which a repair tells too.
    put(&fx.at("foo/.codex/a.toml"), "");
    let sessions = "foo-local/.state/sessions";
    fx.chmod(sessions, 0o500);
    let out = claude(&fx, "Stop");
    fx.chmod(sessions, 0o700);
    assert!(
        out.notices().contains("the hook failed ("),
        "{:?}",
        out.json
    );
    assert_eq!(out.tracked_warnings().len(), 1, "{:?}", out.json);
    assert!(
        out.notices().contains("is the project's by now"),
        "{:?}",
        out.json
    );
    // Nothing was kept, so it is told again.
    assert_eq!(tracked(&fx, &foo, "Stop").len(), 1);
}

#[test]
fn a_tracked_codex_in_a_bisect_is_not_the_branchs() {
    let fx = tracked_foo();
    let foo = fx.at("foo");
    fx.commit("track");
    commit_checkout(&fx, "a.txt");
    commit_checkout(&fx, "b.txt");
    assert!(tracked(&fx, &foo, "SessionStart")[0].contains("the branch main"));
    fx.git(&["-C", "foo", "bisect", "start", "HEAD", "HEAD~2"]);
    let told = tracked(&fx, &foo, "Stop");
    assert!(
        told.len() == 1 && told[0].contains("the detached HEAD"),
        "{told:?}"
    );
}

#[test]
fn antigravity_hears_of_a_tracked_codex_at_its_next_turn() {
    for before_start in [true, false] {
        let fx = Fx::new();
        let foo = fx.at("foo");
        trust(&fx, &foo, "");
        if before_start {
            track(&fx, &foo);
        }
        call(&fx, "antigravity", "SessionStart", json!({}));
        if !before_start {
            track(&fx, &foo);
        }
        let stop = json!({"terminationReason": "NO_TOOL_CALL", "executionNum": 0});
        call(&fx, "antigravity", "Stop", stop);
        let context = antigravity_context(&invocation(&fx, 0));
        assert!(
            context.contains("the branch main tracks"),
            "{before_start}: {context}"
        );
    }
}

#[test]
fn stop_warns_after_a_branch_switch_once() {
    let fx = Fx::new();
    let foo = fx.at("foo");
    trust(&fx, &foo, "");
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
    // Which makes the worktree's .codex/.
    assert_eq!(tracked(&fx, &wt, "SessionStart"), Vec::<String>::new());
    track(&fx, &wt);
    fx.git(&[&IDENTITY[..], &["-C", &wt, "commit", "-q", "-m", "track"]].concat());
    assert_eq!(tracked(&fx, &wt, "SessionStart").len(), 1);
    fx.git(&["-C", &wt, "switch", "-q", "-c", "plain", "main"]);
    assert_eq!(tracked(&fx, &wt, "Stop"), Vec::<String>::new());
    // Each that tracks one, whichever was told of before.
    for (args, at) in [
        (&["foo-wt"][..], "the branch foo-wt"),
        (&["-c", "other"], "the branch other"),
        (&["--detach"], "the detached HEAD"),
        (&["foo-wt"], "the branch foo-wt"),
    ] {
        fx.git(&[&["-C", &wt, "switch", "-q"], args].concat());
        let told = tracked(&fx, &wt, "Stop");
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(
            told[0].contains(&format!("{at} tracks {wt}/.codex/")),
            "{told:?}"
        );
        assert_eq!(tracked(&fx, &wt, "Stop"), Vec::<String>::new());
    }
}

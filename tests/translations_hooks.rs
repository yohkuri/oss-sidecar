//! What `oss-sidecar hook` says of the translations of the documents a
//! session wrote, run as the agents run it, against a linked checkout whose
//! sidecar keeps translations into Japanese.

mod support;

use std::fs;

use oss_sidecar::base::digest::sha256;
use serde_json::{Value, json};
use support::hook::{Fx, Out, ROOMY, run};
use support::linked::{IDENTITY, put, told};

/// The fixture, with `README.md` committed on `main`.
struct Tx(Fx);

impl std::ops::Deref for Tx {
    type Target = Fx;
    fn deref(&self) -> &Fx {
        &self.0
    }
}

/// The payload of `agent`'s session `s1` in `cwd`, with `fields`.
fn payload(agent: &str, cwd: &str, fields: Value) -> Value {
    let mut payload = Fx::payload(agent, cwd);
    let key = match agent {
        "antigravity" => "conversationId",
        _ => "session_id",
    };
    payload[key] = json!("s1");
    extend(&mut payload, fields);
    payload
}

/// Adds the fields of the object `fields` to the object `value`.
fn extend(value: &mut Value, fields: Value) {
    let Value::Object(fields) = fields else {
        panic!("{fields}")
    };
    value.as_object_mut().unwrap().extend(fields);
}

impl Tx {
    fn new() -> Tx {
        Tx(Fx::translated())
    }

    fn readme(&self) -> String {
        self.at("foo/README.md")
    }

    /// Where the own set takes the translation of `README.md`.
    fn target(&self) -> String {
        self.at("foo-local/translations/main/README-ja.md")
    }

    fn guide(&self) -> String {
        self.at("foo/docs/guide.md")
    }

    /// Where the set needs a directory for the guide's translation.
    fn obstruction(&self) -> String {
        self.at("foo-local/translations/main/docs")
    }

    /// `agent`'s `event` in the checkout, with `fields` in its payload.
    fn call(&self, agent: &str, event: &str, fields: Value) -> Out {
        let cwd = self.at("foo");
        let input = payload(agent, &cwd, fields).to_string();
        run(&mut self.command(agent, event, &cwd), input.as_bytes())
    }

    /// The same with a Git that first runs the shell line `first`, within
    /// `budget` milliseconds.
    fn call_with(&self, agent: &str, event: &str, fields: Value, first: &str, budget: &str) -> Out {
        let payload = payload(agent, &self.at("foo"), fields);
        self.0.call_with(agent, event, &payload, first, budget)
    }

    fn claude(&self, event: &str, fields: Value) -> Out {
        self.call("claude", event, fields)
    }

    /// Claude Code's write of `path` in the turn `turn`.
    fn write(&self, path: &str, turn: &str) -> Out {
        let mut fields = json!({"tool_name": "Write", "tool_input": {"file_path": path}});
        if !turn.is_empty() {
            fields["prompt_id"] = json!(turn);
        }
        self.claude("PostToolUse", fields)
    }

    /// Writes `text` to `path` through `agent`'s file tool, in the turn
    /// `turn` where the agent names turns.
    fn edit_as(&self, agent: &str, path: &str, text: &str, turn: &str) -> Out {
        put(path, text);
        match agent {
            "antigravity" => {
                let call = json!({"name": "write_file", "args": {"Path": path}});
                self.call(agent, "PostToolUse", json!({"toolCall": call}))
            }
            "codex" => {
                let rel = path.strip_prefix(&format!("{}/", self.at("foo"))).unwrap();
                self.patch(&format!("*** Update File: {rel}"), turn)
            }
            _ => self.write(path, turn),
        }
    }

    /// Claude Code's write of `README.md` with `text` in the turn `p1`.
    fn edit(&self, text: &str) -> Out {
        self.edit_as("claude", &self.readme(), text, "p1")
    }

    /// Codex's `apply_patch` with the file lines `lines`, in the turn `turn`.
    fn patch(&self, lines: &str, turn: &str) -> Out {
        let patch = format!("*** Begin Patch\n{lines}\n*** End Patch");
        let fields = json!({
            "tool_name": "apply_patch", "tool_input": {"command": patch}, "turn_id": turn,
        });
        self.call("codex", "PostToolUse", fields)
    }

    /// Stop, for `agent`, after a Stop hook continued the turn when
    /// `active`, with `fields` too.
    fn stop_as(&self, agent: &str, active: bool, fields: Value) -> Out {
        let mut stop = match agent {
            "antigravity" => json!({
                "executionNum": i64::from(active), "terminationReason": "NO_TOOL_CALL",
            }),
            _ => json!({"stop_hook_active": active}),
        };
        extend(&mut stop, fields);
        self.call(agent, "Stop", stop)
    }

    /// Claude Code's Stop in the turn `p1`.
    fn stop(&self, active: bool) -> Out {
        self.stop_as("claude", active, json!({"prompt_id": "p1"}))
    }

    /// Claude Code's first Stop in the turn `p1`, with a Git that runs the
    /// shell line `then` once, within `budget` milliseconds, at the first
    /// call that names the sidecar's `translations/`: the check of where a
    /// translation goes, after the documents were read.
    fn stop_at_the_check(&self, then: &str, budget: &str) -> Out {
        let flag = self.at("checked");
        let first = format!(
            "case \"$*\" in *translations/*) [ -e '{flag}' ] || {{ : > '{flag}'; {then}; }};; esac"
        );
        let fields = json!({"prompt_id": "p1", "stop_hook_active": false});
        self.call_with("claude", "Stop", fields, &first, budget)
    }

    /// The start of the turn `turn`, or Antigravity's next turn.
    fn begin(&self, agent: &str, turn: &str) -> Out {
        match agent {
            "antigravity" => self.invocation(0),
            "codex" => self.call(agent, "UserPromptSubmit", json!({"turn_id": turn})),
            _ => self.claude("UserPromptSubmit", json!({"prompt_id": turn})),
        }
    }

    /// Antigravity's `num`th model call in its turn.
    fn invocation(&self, num: i64) -> Out {
        self.call(
            "antigravity",
            "PreInvocation",
            json!({"invocationNum": num}),
        )
    }

    fn change(&self, text: &str) {
        put(&self.readme(), text);
    }

    fn digest(&self) -> String {
        sha256(&fs::read(self.readme()).unwrap())
    }

    /// Writes a translation of `README.md` as it is now into the own set,
    /// and records it as `tr record` does.
    fn translate(&self) {
        let text = "# foo（日本語訳）\n";
        put(&self.target(), text);
        let entry = json!({
            "source_sha256": self.digest(),
            "translation_sha256": sha256(text.as_bytes()),
            "lang": "ja",
            "suffix": "-ja",
        });
        let record = json!({
            "version": 1, "ref": "refs/heads/main", "translations": {"README.md": entry},
        });
        put(
            &self.at("foo-local/translations/main/.record.json"),
            record.to_string(),
        );
    }

    fn detach(&self) {
        self.git(&["-C", "foo", "checkout", "-q", "--detach"]);
    }

    fn commit(&self, args: &[&str]) {
        self.git(&[&IDENTITY[..], &["-C", "foo", "commit", "-q"], args].concat());
    }

    /// The command that records a translation of `README.md` as it is now.
    fn record_command(&self) -> String {
        let (digest, readme) = (self.digest(), self.readme());
        format!("`oss-sidecar tr record --source-sha {digest} -- {readme}`")
    }

    /// Asserts that `line` tells where the translation goes and how to
    /// record it, without asking for it.
    fn assert_a_fact(&self, line: &str) {
        let target = self.target();
        assert!(
            line.contains(&format!("its translation goes in {target}")),
            "{line}"
        );
        let records = format!(
            "{} records one made for this version",
            self.record_command()
        );
        assert!(line.contains(&records), "{line}");
        assert!(!line.contains("then run"), "{line}");
    }

    /// The state of `agent`'s session `s1`.
    fn state(&self, agent: &str) -> Value {
        let path = self.at(&format!("foo-local/.state/sessions/{agent}-s1.json"));
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    /// Changes the state of Claude Code's session with `change`.
    fn edit_state(&self, change: impl FnOnce(&mut Value)) {
        let path = self.at("foo-local/.state/sessions/claude-s1.json");
        let mut state = fs::read_to_string(&path)
            .map(|text| serde_json::from_str(&text).unwrap())
            .unwrap_or_else(|_| json!({}));
        change(&mut state);
        put(&path, state.to_string());
    }

    /// Makes the sidecar's `.untranslated` unreadable, so that no
    /// translation can be checked, until [`Tx::readable`].
    fn unreadable(&self) {
        fs::create_dir(self.at("foo-local/.untranslated")).unwrap();
    }

    fn readable(&self) {
        fs::remove_dir(self.at("foo-local/.untranslated")).unwrap();
    }

    fn real(&self, path: &str) -> String {
        fs::canonicalize(path).unwrap().to_str().unwrap().to_owned()
    }

    fn assert_no_base(&self, agent: &str) {
        assert!(self.state(agent).get("turn_base").is_none());
    }
}

fn decision(out: &Out) -> Option<&str> {
    out.json.get("decision").and_then(Value::as_str)
}

fn reason(out: &Out) -> String {
    out.json["reason"].as_str().unwrap_or_default().to_owned()
}

fn antigravity_context(out: &Out) -> String {
    let step = &out.json["injectSteps"][0]["systemMessage"]["systemMessage"];
    step.as_str().unwrap_or_default().to_owned()
}

/// The lines of `text` that hold `part`.
fn lines_with(text: &str, part: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.contains(part))
        .map(str::to_owned)
        .collect()
}

// --- After a write -----------------------------------------------------------

#[test]
fn a_write_on_a_detached_head_is_told_once_per_turn() {
    for agent in ["claude", "codex"] {
        let tx = Tx::new();
        tx.detach();
        let readme = tx.readme();
        let out = tx.edit_as(agent, &readme, "# foo\n\nMore.\n", "t1");
        let context = out.context();
        assert_eq!(context.len(), 1, "{agent}: {context:?}");
        let told = format!("you changed the public document {readme}");
        assert!(context[0].contains(&told), "{context:?}");
        assert!(context[0].contains("HEAD is detached here: translations are recorded per branch"));
        assert!(out.json.get("systemMessage").is_none(), "{:?}", out.json);
        assert_eq!(
            tx.edit_as(agent, &readme, "# foo\n\nOther.\n", "t1").json,
            json!({})
        );
        let next = tx.edit_as(agent, &readme, "# foo\n\nThird.\n", "t2");
        assert_eq!(next.context().len(), 1, "{agent}");
        assert_eq!(decision(&tx.stop_as(agent, false, json!({}))), None);
    }
    // Without a turn id, once per session.
    let tx = Tx::new();
    tx.detach();
    assert_eq!(
        tx.edit_as("claude", &tx.readme(), "# foo\n\nMore.\n", "")
            .context()
            .len(),
        1
    );
    assert_eq!(tx.write(&tx.readme(), "").json, json!({}));
}

#[test]
fn calls_without_a_turn_id_count_for_the_turn_last_seen_or_named_next() {
    let tx = Tx::new();
    tx.detach();
    let readme = tx.readme();
    assert!(!tx.edit("# foo\n\nMore.\n").context().is_empty());
    tx.change("# foo\n\nOther.\n");
    assert_eq!(tx.write(&readme, "").json, json!({}));
    assert_eq!(tx.edit("# foo\n\nThird.\n").json, json!({}));
    // Told without a turn id: told again in no turn named next.
    let tx = Tx::new();
    tx.detach();
    tx.edit_as("claude", &tx.readme(), "# foo\n\nMore.\n", "p0");
    tx.change("# foo\n\nOther.\n");
    tx.write(&tx.readme(), "");
    let guide = tx.at("foo/guide.md");
    put(&guide, "# Guide\n");
    assert!(!tx.write(&guide, "").context().is_empty());
    assert_eq!(
        tx.edit_as("claude", &guide, "# Guide\n\nMore.\n", "p1")
            .json,
        json!({})
    );
    // A new turn is seen through a write of a document that needs nothing.
    let tx = Tx::new();
    put(&tx.at("foo-local/.untranslated"), "kept.md\n");
    tx.commit_sidecar("untranslated");
    tx.detach();
    tx.edit("# foo\n\nMore.\n");
    tx.edit_as("claude", &tx.at("foo/kept.md"), "# Kept\n", "p2");
    tx.change("# foo\n\nOther.\n");
    assert!(!tx.write(&tx.readme(), "").context().is_empty());
}

#[test]
fn antigravity_hears_of_a_write_at_the_next_invocation_once_per_turn() {
    let tx = Tx::new();
    tx.detach();
    let readme = tx.readme();
    tx.invocation(0);
    assert_eq!(
        tx.edit_as("antigravity", &readme, "# foo\n\nMore.\n", "")
            .json,
        json!({})
    );
    assert!(antigravity_context(&tx.invocation(1)).contains(&readme));
    tx.edit_as("antigravity", &readme, "# foo\n\nOther.\n", "");
    assert_eq!(tx.invocation(2).json, json!({}));
    tx.invocation(0);
    tx.edit_as("antigravity", &readme, "# foo\n\nThird.\n", "");
    assert!(antigravity_context(&tx.invocation(1)).contains("HEAD is detached here"));
}

#[test]
fn a_matching_or_excluded_document_needs_nothing() {
    let tx = Tx::new();
    tx.change("# foo\n\nMore.\n");
    tx.translate();
    assert_eq!(tx.edit("# foo\n\nMore.\n").json, json!({}));
    assert_eq!(tx.stop(false).json, json!({}));
    let tx = Tx::new();
    put(
        &tx.at("foo-local/.untranslated"),
        "# kept in English\nREADME.md\n",
    );
    tx.commit_sidecar("untranslated");
    assert_eq!(tx.edit("# foo\n\nMore.\n").json, json!({}));
    assert_eq!(tx.stop(false).json, json!({}));
}

#[test]
fn a_translation_lost_after_a_matching_write_blocks() {
    let tx = Tx::new();
    tx.change("# foo\n\nMore.\n");
    tx.translate();
    assert_eq!(tx.edit("# foo\n\nMore.\n").json, json!({}));
    fs::remove_file(tx.target()).unwrap();
    assert_eq!(decision(&tx.stop(false)), Some("block"));
}

#[test]
fn a_write_to_another_branchs_set_is_told() {
    let tx = Tx::new();
    let other = tx.at("foo-local/translations/topic/README-ja.md");
    put(&other, "x\n");
    let out = tx.write(&other, "p1");
    let context = out.context();
    assert_eq!(context.len(), 1, "{context:?}");
    let told = format!("{other} is in the translation set of another branch, topic");
    assert!(context[0].contains(&told), "{context:?}");
    let own = format!("go into {}.", tx.at("foo-local/translations/main"));
    assert!(context[0].contains(&own), "{context:?}");
    assert_eq!(out.notices(), context[0]);
    put(&tx.target(), "x\n");
    assert_eq!(tx.write(&tx.target(), "p1").json, json!({}));
    // On a detached HEAD, no branch's set takes it.
    tx.detach();
    let context = tx.write(&other, "p1").context();
    assert!(
        context[0].contains("but HEAD is detached here"),
        "{context:?}"
    );
}

#[test]
fn a_deleted_document_is_dropped() {
    let tx = Tx::new();
    tx.edit_as("codex", &tx.readme(), "# foo\n\nMore.\n", "t1");
    assert!(tx.state("codex").get("written").is_some());
    fs::remove_file(tx.readme()).unwrap();
    tx.patch("*** Delete File: README.md", "t1");
    assert!(tx.state("codex").get("written").is_none());
}

#[test]
fn a_spelling_that_differs_in_case_counts_once() {
    let tx = Tx::new();
    let lower = tx.at("foo/readme.md");
    if fs::metadata(&lower).is_err() {
        // This file system tells case apart.
        return;
    }
    let readme = tx.readme();
    assert_eq!(
        tx.edit_as("claude", &lower, "# foo\n\nMore.\n", "p1").json,
        json!({})
    );
    assert!(reason(&tx.stop(false)).contains(&format!("- {readme}:")));
    let upper = tx.at("foo/README.MD");
    tx.edit_as("claude", &upper, "# foo\n\nOther.\n", "p2");
    let out = tx.stop_as("claude", false, json!({"prompt_id": "p2"}));
    assert!(reason(&out).contains(&format!("- {readme}:")));
    // Also when the check fails.
    tx.edit("# foo\n\nThird.\n");
    tx.unreadable();
    tx.edit_as("claude", &lower, "# foo\n\nFourth.\n", "p3");
    tx.readable();
    let written = tx.state("claude")["written"].clone();
    let keys: Vec<_> = written.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, [tx.real(&readme)]);
    let out = tx.stop_as("claude", false, json!({"prompt_id": "p3"}));
    assert_eq!(reason(&out).matches(&format!("- {readme}:")).count(), 1);
}

// --- What keeps a translation from being recorded ----------------------------

#[test]
fn an_unreadable_record_never_blocks() {
    let tx = Tx::new();
    tx.edit("# foo\n\nMore.\n");
    let record = tx.at("foo-local/translations/topic/.record.json");
    put(&record, "not json\n");
    let out = tx.stop(false);
    assert_eq!(decision(&out), None);
    assert!(
        out.notices().contains("could not be checked"),
        "{:?}",
        out.json
    );
    let out = tx.stop(false);
    assert_eq!(decision(&out), None);
    assert!(
        !out.notices().contains("could not be checked"),
        "{:?}",
        out.json
    );
    fs::remove_file(record).unwrap();
    assert_eq!(decision(&tx.stop(false)), Some("block"));
}

#[test]
fn a_record_that_names_another_branch_never_blocks() {
    let tx = Tx::new();
    let record = json!({"version": 1, "ref": "refs/heads/other", "translations": {}});
    put(
        &tx.at("foo-local/translations/main/.record.json"),
        record.to_string(),
    );
    let context = tx.edit("# foo\n\nMore.\n").context();
    assert_eq!(context.len(), 1, "{context:?}");
    assert!(context[0].contains("names refs/heads/other, not refs/heads/main"));
    assert!(!context[0].contains("tr record"), "{context:?}");
    assert_eq!(tx.stop(false).json, json!({}));
}

#[test]
fn an_obstruction_in_the_set_is_told_once() {
    let tx = Tx::new();
    let guide = tx.guide();
    put(&tx.obstruction(), "x\n");
    let context = tx.edit_as("claude", &guide, "# Guide\n", "p1").context();
    assert_eq!(context.len(), 1, "{context:?}");
    assert!(context[0].contains("is no directory"), "{context:?}");
    assert_eq!(
        tx.edit_as("claude", &guide, "# Guide\n\nMore.\n", "p1")
            .json,
        json!({})
    );
    assert_eq!(tx.stop(false).json, json!({}));
    // One that comes after the write is told at Stop, once.
    let tx = Tx::new();
    let guide = tx.guide();
    assert_eq!(
        tx.edit_as("claude", &guide, "# Guide\n", "p1").json,
        json!({})
    );
    put(&tx.obstruction(), "x\n");
    let out = tx.stop(false);
    assert_eq!(decision(&out), None);
    assert!(out.notices().contains("is no directory"), "{:?}", out.json);
    assert_eq!(tx.stop(false).json, json!({}));
    // Or at the next write, once, and again at Stop once it went and came
    // back.
    let tx = Tx::new();
    let guide = tx.guide();
    tx.edit_as("claude", &guide, "# Guide\n", "p1");
    put(&tx.obstruction(), "x\n");
    let context = tx
        .edit_as("claude", &guide, "# Guide\n\nMore.\n", "p1")
        .context();
    assert!(context[0].contains("is no directory"), "{context:?}");
    assert_eq!(
        tx.edit_as("claude", &guide, "# Guide\n\nThird.\n", "p1")
            .json,
        json!({})
    );
    fs::remove_file(tx.obstruction()).unwrap();
    assert_eq!(
        tx.edit_as("claude", &guide, "# Guide\n\nFourth.\n", "p1")
            .json,
        json!({})
    );
    put(&tx.obstruction(), "x\n");
    assert!(tx.stop(false).notices().contains("is no directory"));
}

#[test]
fn a_reason_cleared_in_a_later_turn_is_told_again() {
    // By a plain write.
    let tx = Tx::new();
    let guide = tx.guide();
    put(&tx.obstruction(), "x\n");
    let context = tx.edit_as("claude", &guide, "# Guide\n", "p1").context();
    assert!(context[0].contains("is no directory"), "{context:?}");
    fs::remove_file(tx.obstruction()).unwrap();
    assert_eq!(
        tx.edit_as("claude", &guide, "# Guide\n\nMore.\n", "p2")
            .json,
        json!({})
    );
    put(&tx.obstruction(), "x\n");
    assert!(tx.stop(false).notices().contains("is no directory"));
    // By a notice of a detached HEAD.
    let tx = Tx::new();
    let guide = tx.guide();
    put(&tx.obstruction(), "x\n");
    tx.edit_as("claude", &guide, "# Guide\n", "p1");
    tx.detach();
    let context = tx
        .edit_as("claude", &guide, "# Guide\n\nMore.\n", "p2")
        .context();
    assert!(context[0].contains("HEAD is detached here"), "{context:?}");
    tx.git(&["-C", "foo", "checkout", "-q", "main"]);
    assert!(tx.stop(false).notices().contains("is no directory"));
}

#[test]
fn a_placement_collision_is_told() {
    let tx = Tx::new();
    put(&tx.at("foo/x.md"), "# Collision\n");
    put(&tx.at("foo/other.md"), "# Unrelated\n");
    let guide = tx.at("foo/x-ja.md/guide.md");
    let context = tx.edit_as("claude", &guide, "# Guide\n", "p1").context();
    let why = "needs a directory x-ja.md/ where the translation of x.md is";
    assert!(context[0].contains(why), "{context:?}");
}

#[test]
fn a_set_directory_that_cannot_be_inspected() {
    let tx = Tx::new();
    if tx.as_root() {
        return;
    }
    fs::create_dir_all(tx.obstruction()).unwrap();
    tx.chmod("foo-local/translations/main/docs", 0);
    let context = tx
        .edit_as("claude", &tx.guide(), "# Guide\n", "p1")
        .context();
    let out = tx.stop(false);
    tx.chmod("foo-local/translations/main/docs", 0o755);
    assert!(context[0].contains("could not be inspected"), "{context:?}");
    assert_eq!(decision(&out), None);
}

// --- What cannot be checked --------------------------------------------------

#[test]
fn a_check_that_fails_at_a_write_leaves_it_for_stop() {
    let tx = Tx::new();
    let new = tx.at("foo/docs/new.md");
    put(&new, "# New\n");
    tx.unreadable();
    let context = tx.write(&new, "p1").context();
    tx.readable();
    assert!(context[0].contains("could not be checked ("), "{context:?}");
    assert!(reason(&tx.stop(false)).contains(&new));
    // Its turn is seen all the same.
    let tx = Tx::new();
    tx.detach();
    tx.edit("# foo\n\nMore.\n");
    tx.unreadable();
    tx.edit_as("claude", &tx.guide(), "# Guide\n", "p2");
    tx.readable();
    tx.change("# foo\n\nOther.\n");
    assert!(!tx.write(&tx.readme(), "").context().is_empty());
    // Antigravity hears of it at the next call.
    let tx = Tx::new();
    tx.unreadable();
    assert_eq!(
        tx.edit_as("antigravity", &tx.readme(), "# foo\n\nMore.\n", "")
            .json,
        json!({})
    );
    assert!(antigravity_context(&tx.invocation(1)).contains("could not be checked ("));
}

#[test]
fn a_check_that_fails_without_a_digest_drops_the_older_one() {
    let tx = Tx::new();
    tx.edit("# foo\n\nMore.\n");
    fs::remove_file(tx.readme()).unwrap();
    tx.unreadable();
    tx.write(&tx.readme(), "p1");
    assert!(tx.state("claude").get("written").is_none());
}

#[test]
fn a_check_that_fails_keeps_the_rest_of_the_write() {
    let tx = Tx::new();
    tx.write_note(&tx.head());
    tx.commit_sidecar("note");
    tx.call("codex", "SessionStart", json!({}));
    put(
        &tx.note(),
        "branch: refs/heads/main\nhead: x\n\n## Next\n\n- more\n",
    );
    tx.change("# foo\n\nMore.\n");
    let other = tx.at("foo-local/translations/topic/README-ja.md");
    put(&other, "# foo\n");
    tx.unreadable();
    let note = tx.note().replace(&tx.at(""), "../");
    let lines = format!(
        "*** Update File: {note}\n\
         *** Update File: README.md\n\
         *** Update File: ../foo-local/translations/topic/README-ja.md"
    );
    let out = tx.patch(&lines, "t1");
    assert!(
        out.notices().contains("could not be checked ("),
        "{:?}",
        out.json
    );
    let context = out.context().join("\n");
    assert!(
        context.contains("translation set of another branch"),
        "{context}"
    );
    assert!(tx.state("codex")["seen"].get(tx.note()).is_some());
}

#[test]
fn unreadable_translations_at_stop_keep_what_it_found() {
    let tx = Tx::new();
    tx.edit("# foo\n\nMore.\n");
    tx.unreadable();
    let out = tx.stop(false);
    assert_eq!(decision(&out), None);
    assert!(
        out.notices().contains("could not be checked ("),
        "{:?}",
        out.json
    );
    tx.readable();
    assert_eq!(decision(&tx.stop(false)), Some("block"));
    // What the shell changed in the turn, too.
    let tx = Tx::new();
    tx.begin("claude", "p1");
    tx.change("# foo\n\nMore.\n");
    tx.unreadable();
    assert!(tx.stop(false).notices().contains("could not be checked"));
    tx.readable();
    assert!(
        tx.state("claude")["written"]
            .get(tx.real(&tx.readme()))
            .is_some()
    );
    assert_eq!(decision(&tx.stop(false)), Some("block"));
}

// --- Stop --------------------------------------------------------------------

#[test]
fn the_command_stop_gives_records_the_translation() {
    for agent in ["claude", "antigravity"] {
        let tx = Tx::new();
        tx.begin(agent, "t1");
        tx.edit_as(agent, &tx.readme(), "# foo\n\nMore.\n", "t1");
        let out = tx.stop_as(agent, false, json!({}));
        let reason = reason(&out);
        let command = reason
            .split("then run `")
            .nth(1)
            .and_then(|rest| rest.split('`').next())
            .unwrap_or_else(|| panic!("{agent}: {reason}"));
        put(&tx.target(), "# foo（日本語訳）\n\nもっと。\n");
        // As the agent runs it: by a shell in the checkout, with the command
        // on its PATH.
        let bin = tx.at("bin");
        let exe = format!("{bin}/oss-sidecar");
        if fs::metadata(&exe).is_err() {
            fs::copy(env!("CARGO_BIN_EXE_oss-sidecar"), &exe).unwrap();
        }
        let mut shell = tx.isolated(std::process::Command::new("/bin/sh"));
        let (code, out, err) = told(shell.args(["-c", command]).current_dir(tx.at("foo")));
        assert_eq!(code, Some(0), "{agent}: {command}: {out}{err}");
        let (code, out, _) = tx.run("foo", &["tr", "status"]);
        assert_eq!(code, Some(0), "{agent}: {out}");
        assert!(out.starts_with("matching "), "{agent}: {out}");
        // The turn ends with nothing more to ask.
        let out = tx.stop_as(agent, true, json!({}));
        assert_eq!(decision(&out), None, "{agent}");
        assert!(
            !out.notices().contains("no matching translation"),
            "{agent}"
        );
    }
}

#[test]
fn stop_continues_the_turn_once() {
    for agent in ["claude", "codex"] {
        let tx = Tx::new();
        let readme = tx.readme();
        assert_eq!(
            tx.edit_as(agent, &readme, "# foo\n\nMore.\n", "t1").json,
            json!({})
        );
        let out = tx.stop_as(agent, false, json!({}));
        assert_eq!(decision(&out), Some("block"), "{agent}");
        assert!(reason(&out).contains(&readme));
        let asks = format!("write {}, then run {}", tx.target(), tx.record_command());
        assert!(reason(&out).contains(&asks), "{}", reason(&out));
        // Not again, whether or not the agent says the turn went on.
        for active in [true, false] {
            let out = tx.stop_as(agent, active, json!({}));
            assert_eq!(decision(&out), None, "{agent}");
            let notices = out.notices();
            let still = lines_with(
                &notices,
                "still has no matching translation after the turn went on",
            );
            assert_eq!(still.len(), 1, "{notices}");
            tx.assert_a_fact(&still[0]);
            // Told to the user only: the model has the path and command
            // from the continuation.
            let context = tx.call(agent, "UserPromptSubmit", json!({})).context();
            assert!(lines_with(&context.join("\n"), "no matching translation").is_empty());
            assert_eq!(tx.stop_as(agent, false, json!({})).json, json!({}));
            tx.edit_as(agent, &readme, &format!("# foo\n\n{active}.\n"), "t2");
            assert_eq!(
                decision(&tx.stop_as(agent, false, json!({}))),
                Some("block")
            );
        }
    }
}

#[test]
fn after_another_hook_continued_only_a_notice() {
    let tx = Tx::new();
    tx.edit("# foo\n\nMore.\n");
    let out = tx.stop(true);
    assert_eq!(decision(&out), None);
    let told = lines_with(
        &out.notices(),
        "which this session wrote, has no matching translation",
    );
    assert_eq!(told.len(), 1, "{:?}", out.json);
    tx.assert_a_fact(&told[0]);
    assert_eq!(tx.stop(true).json, json!({}));
    // Held for the next turn, since the model has not heard of it.
    let context = tx.begin("claude", "p2").context().join("\n");
    let held = lines_with(&context, "no matching translation");
    assert_eq!(held.len(), 1, "{context}");
    tx.assert_a_fact(&held[0]);
    assert_eq!(decision(&tx.stop(false)), Some("block"));
    // And after a block, for a write since.
    tx.edit("# foo\n\nOther.\n");
    let out = tx.stop(true);
    assert_eq!(decision(&out), None);
    assert!(
        out.notices()
            .contains("which this session wrote, has no matching translation")
    );
    assert_eq!(decision(&tx.stop(false)), Some("block"));
}

#[test]
fn a_stop_that_cannot_tell_whether_the_turn_went_on_never_blocks() {
    let tx = Tx::new();
    tx.edit("# foo\n\nMore.\n");
    let out = tx.claude("Stop", json!({}));
    assert_eq!(decision(&out), None);
    assert!(
        out.notices().contains("has no matching translation"),
        "{:?}",
        out.json
    );
    let out = tx.claude("Stop", json!({"stop_hook_active": "false"}));
    assert_eq!(decision(&out), None);
}

#[test]
fn a_document_changed_since_the_write_gets_a_notice() {
    let tx = Tx::new();
    tx.edit("# foo\n\nMore.\n");
    tx.change("# foo\n\nChanged by a shell.\n");
    let out = tx.stop(false);
    assert_eq!(decision(&out), None);
    assert!(
        out.notices()
            .contains("changed after this session wrote it"),
        "{:?}",
        out.json
    );
    assert_eq!(tx.stop(false).json, json!({}));
}

#[test]
fn a_rename_destination_or_a_new_document_blocks() {
    let tx = Tx::new();
    let moved = tx.at("foo/GUIDE.md");
    fs::rename(tx.readme(), &moved).unwrap();
    put(&moved, "# foo\n\nMoved.\n");
    let lines = "*** Update File: README.md\n*** Move to: GUIDE.md";
    assert_eq!(tx.patch(lines, "t1").json, json!({}));
    let out = tx.stop_as("codex", false, json!({}));
    assert_eq!(decision(&out), Some("block"));
    assert!(reason(&out).contains(&moved));
    assert!(!reason(&out).contains(&format!("{}:", tx.readme())));
    let tx = Tx::new();
    let new = tx.at("foo/docs/new.md");
    assert_eq!(tx.edit_as("claude", &new, "# New\n", "p1").json, json!({}));
    assert!(reason(&tx.stop(false)).contains(&new));
}

#[test]
fn a_document_changed_or_gone_during_the_check_does_not_block() {
    let tx = Tx::new();
    tx.edit("# foo\n\nMore.\n");
    let readme = tx.readme();
    let out = tx.stop_at_the_check(&format!("printf changed > '{readme}'"), ROOMY);
    assert_eq!(decision(&out), None);
    assert!(
        out.notices()
            .contains("changed after this session wrote it"),
        "{:?}",
        out.json
    );
    // One that cannot be read again waits for the next Stop.
    let tx = Tx::new();
    tx.edit("# foo\n\nMore.\n");
    let readme = tx.readme();
    let kept = tx.at("kept.md");
    let hide = format!("/bin/mv '{readme}' '{kept}' && /bin/ln -s '{kept}' '{readme}'");
    let out = tx.stop_at_the_check(&hide, ROOMY);
    assert_eq!(decision(&out), None);
    assert!(
        out.notices().contains("could not be read again"),
        "{:?}",
        out.json
    );
    fs::remove_file(&readme).unwrap();
    fs::rename(kept, &readme).unwrap();
    assert_eq!(decision(&tx.stop(false)), Some("block"));
}

#[test]
fn a_failure_never_blocks() {
    let tx = Tx::new();
    tx.edit("# foo\n\nMore.\n");
    if !tx.as_root() {
        let sessions = "foo-local/.state/sessions";
        tx.chmod(sessions, 0o500);
        let out = tx.stop(false);
        tx.chmod(sessions, 0o700);
        assert_eq!(decision(&out), None);
        assert!(
            out.notices().contains("the hook failed ("),
            "{:?}",
            out.json
        );
    }
    let out = tx.stop_at_the_check("/bin/sleep 30", "2000");
    assert_eq!(decision(&out), None);
    out.assert_timed_out();
    assert_eq!(decision(&tx.stop(false)), Some("block"));
}

#[test]
fn documents_of_another_worktree_wait() {
    let tx = Tx::new();
    tx.edit("# foo\n\nMore.\n");
    let other = tx.at("wt");
    tx.git(&["-C", "foo", "worktree", "add", "-q", "-b", "topic", &other]);
    let fields = payload("claude", &other, json!({"stop_hook_active": false})).to_string();
    let out = run(&mut tx.command("claude", "Stop", &other), fields.as_bytes());
    assert_eq!(decision(&out), None);
    assert_eq!(decision(&tx.stop(false)), Some("block"));
}

#[test]
fn antigravity_continues() {
    let tx = Tx::new();
    let readme = tx.readme();
    tx.invocation(0);
    assert_eq!(
        tx.edit_as("antigravity", &readme, "# foo\n\nMore.\n", "")
            .json,
        json!({})
    );
    assert_eq!(tx.invocation(1).json, json!({}));
    let out = tx.stop_as("antigravity", false, json!({}));
    assert_eq!(decision(&out), Some("continue"));
    assert!(reason(&out).contains(&readme));
    assert_eq!(tx.stop_as("antigravity", true, json!({})).json, json!({}));
    let context = antigravity_context(&tx.invocation(0));
    assert!(!context.contains("no matching translation"), "{context}");
}

#[test]
fn antigravity_continues_only_a_turn_that_stopped_normally() {
    let tx = Tx::new();
    tx.invocation(0);
    tx.edit_as("antigravity", &tx.readme(), "# foo\n\nMore.\n", "");
    let out = tx.stop_as("antigravity", false, json!({"terminationReason": "ERROR"}));
    assert_eq!(decision(&out), None);
    let context = antigravity_context(&tx.invocation(0));
    let held = lines_with(&context, "no matching translation");
    assert_eq!(held.len(), 1, "{context}");
    tx.assert_a_fact(&held[0]);
    let tx = Tx::new();
    tx.edit_as("antigravity", &tx.readme(), "# foo\n\nMore.\n", "");
    let out = tx.call("antigravity", "Stop", json!({"executionNum": 0}));
    assert_eq!(decision(&out), None);
}

#[test]
fn hand_edited_state_is_dropped_rather_than_read() {
    let tx = Tx::new();
    tx.edit("# foo\n\nMore.\n");
    let root = tx.real(&tx.at("foo"));
    let sha = "0".repeat(64);
    let bad = json!({
        format!("{root}/a.md"): {"sha": "x", "worktree": root},
        format!("{root}/b.md"): {"sha": sha, "worktree": root, "stop": "odd"},
        "": {"sha": sha, "worktree": root},
    });
    tx.edit_state(|state| {
        let written = state["written"].as_object_mut().unwrap();
        written.extend(bad.as_object().unwrap().clone());
    });
    assert_eq!(decision(&tx.stop(false)), Some("block"));
    let written = tx.state("claude")["written"].clone();
    for key in bad.as_object().unwrap().keys() {
        assert!(written.get(key).is_none(), "{key}");
    }
    // What another version wrote stays, as it wrote it.
    tx.edit_state(|state| {
        state["unchecked"] = json!({root.clone(): "earlier", "/elsewhere": "other"});
        state["x"] = json!(1);
    });
    tx.stop(true);
    let state = tx.state("claude");
    assert_eq!(state["unchecked"], json!({"/elsewhere": "other"}));
    assert_eq!(state["x"], 1);
}

#[test]
fn a_block_the_python_version_gave_is_not_repeated() {
    // The state as the Python version leaves it after it blocked.
    let tx = Tx::new();
    tx.edit("# foo\n\nMore.\n");
    let real = tx.real(&tx.readme());
    let root = tx.real(&tx.at("foo"));
    let entry = json!({"sha": tx.digest(), "worktree": root, "stop": "blocked"});
    tx.edit_state(|state| state["written"] = json!({real.clone(): entry}));
    let out = tx.stop(false);
    assert_eq!(decision(&out), None);
    assert!(
        out.notices().contains("still has no matching translation"),
        "{:?}",
        out.json
    );
    assert_eq!(tx.stop(false).json, json!({}));
    // And the shapes the Rust version writes are those Python reads.
    let tx = Tx::new();
    let real = tx.real(&tx.readme());
    let root = tx.real(&tx.at("foo"));
    tx.begin("claude", "p1");
    tx.edit("# foo\n\nMore.\n");
    tx.stop(false);
    let state = tx.state("claude");
    assert_eq!(
        state["written"][&real],
        json!({"sha": tx.digest(), "worktree": root, "stop": "blocked"})
    );
    let base = &state["turn_base"];
    assert_eq!(base["turn"], "p1");
    assert_eq!(base["worktree"], root.as_str());
    assert_eq!(base["stopped"], true);
    assert_eq!(base["head"], tx.head().as_str());
    assert_eq!(base["docs"], json!({"README.md": tx.digest()}));
}

// --- What a shell command changed --------------------------------------------

#[test]
fn a_shell_write_continues_the_turn_once() {
    let tx = Tx::new();
    tx.begin("claude", "p1");
    tx.change("# foo\n\nMore.\n");
    let out = tx.stop(false);
    assert_eq!(decision(&out), Some("block"));
    let asks = format!("write {}, then run {}", tx.target(), tx.record_command());
    assert!(reason(&out).contains(&asks), "{}", reason(&out));
    let out = tx.stop(true);
    assert_eq!(decision(&out), None);
    tx.assert_a_fact(&out.notices());
    // A third Stop in the turn neither adds it again nor tells it again.
    assert_eq!(tx.stop(true).json, json!({}));
    assert_eq!(tx.begin("claude", "p2").json, json!({}));
    assert_eq!(
        tx.stop_as("claude", false, json!({"prompt_id": "p2"})).json,
        json!({})
    );
}

#[test]
fn a_recorded_translation_ends_it() {
    let tx = Tx::new();
    tx.begin("claude", "p1");
    tx.change("# foo\n\nMore.\n");
    tx.translate();
    assert_eq!(tx.stop(false).json, json!({}));
    assert!(tx.state("claude").get("written").is_none());
    let tx = Tx::new();
    tx.edit("# foo\n\nMore.\n");
    tx.translate();
    assert_eq!(tx.stop(false).json, json!({}));
    assert!(tx.state("claude").get("written").is_none());
}

#[test]
fn codex_and_antigravity_count_shell_writes() {
    let tx = Tx::new();
    tx.begin("codex", "t1");
    tx.change("# foo\n\nMore.\n");
    let out = tx.stop_as("codex", false, json!({"turn_id": "t1"}));
    assert_eq!(decision(&out), Some("block"));
    tx.begin("antigravity", "");
    tx.change("# foo\n\nOther.\n");
    assert_eq!(
        decision(&tx.stop_as("antigravity", false, json!({}))),
        Some("continue")
    );
}

#[test]
fn only_the_base_of_this_turn_counts() {
    // Without a base, nothing.
    let tx = Tx::new();
    tx.change("# foo\n\nMore.\n");
    assert_eq!(tx.stop(false).json, json!({}));
    // Another turn's base is not used.
    let tx = Tx::new();
    tx.begin("claude", "p1");
    tx.change("# foo\n\nMore.\n");
    assert_eq!(
        tx.stop_as("claude", false, json!({"prompt_id": "p2"})).json,
        json!({})
    );
    // A start within the turn keeps the first one.
    let tx = Tx::new();
    tx.begin("claude", "p1");
    tx.change("# foo\n\nMore.\n");
    tx.begin("claude", "p1");
    assert_eq!(decision(&tx.stop(false)), Some("block"));
    // Antigravity's next turn whose start was not seen does not move the
    // count, and so does not use the earlier turn's base.
    let tx = Tx::new();
    tx.begin("antigravity", "");
    assert_eq!(tx.stop_as("antigravity", false, json!({})).json, json!({}));
    tx.change("# foo\n\nMore.\n");
    assert_eq!(tx.stop_as("antigravity", false, json!({})).json, json!({}));
    tx.assert_no_base("antigravity");
}

#[test]
fn only_what_the_turn_changed_counts() {
    // Changed before the turn.
    let tx = Tx::new();
    tx.change("# foo\n\nBefore.\n");
    tx.begin("claude", "p1");
    assert_eq!(tx.stop(false).json, json!({}));
    tx.begin("claude", "p2");
    tx.change("# foo\n\nIn the turn.\n");
    let out = tx.stop_as("claude", false, json!({"prompt_id": "p2"}));
    assert_eq!(decision(&out), Some("block"));
    // Changed between turns.
    let tx = Tx::new();
    tx.begin("claude", "p1");
    assert_eq!(tx.stop(false).json, json!({}));
    tx.change("# foo\n\nBy hand.\n");
    tx.begin("claude", "p2");
    assert_eq!(
        tx.stop_as("claude", false, json!({"prompt_id": "p2"})).json,
        json!({})
    );
    // Deleted, or changed in mode or tracking only.
    let tx = Tx::new();
    tx.begin("claude", "p1");
    fs::remove_file(tx.readme()).unwrap();
    assert_eq!(tx.stop(false).json, json!({}));
    let tx = Tx::new();
    tx.begin("claude", "p1");
    tx.chmod("foo/README.md", 0o755);
    assert_eq!(tx.stop(false).json, json!({}));
    tx.begin("claude", "p2");
    tx.git(&["-C", "foo", "rm", "-q", "--cached", "README.md"]);
    assert_eq!(
        tx.stop_as("claude", false, json!({"prompt_id": "p2"})).json,
        json!({})
    );
}

#[test]
fn a_new_or_renamed_document_counts() {
    let tx = Tx::new();
    tx.begin("claude", "p1");
    put(&tx.guide(), "# Guide\n");
    assert!(reason(&tx.stop(false)).contains(&tx.guide()));
    let tx = Tx::new();
    tx.begin("claude", "p1");
    tx.git(&["-C", "foo", "mv", "README.md", "Read me.md"]);
    assert!(reason(&tx.stop(false)).contains(&tx.at("foo/Read me.md")));
}

#[test]
fn commits_in_the_turn_count_against_head_at_its_start() {
    let tx = Tx::new();
    tx.begin("claude", "p1");
    tx.change("# foo\n\nMore.\n");
    tx.commit(&["-am", "more"]);
    assert_eq!(tx.stop(false).json, json!({}));
    let tx = Tx::new();
    tx.begin("claude", "p1");
    tx.change("# foo\n\nMore.\n");
    tx.commit(&["-am", "more"]);
    tx.change("# foo\n\nAgain.\n");
    assert_eq!(decision(&tx.stop(false)), Some("block"));
    // A soft reset to what HEAD held at the start.
    let tx = Tx::new();
    tx.change("# foo\n\nMore.\n");
    tx.commit(&["-am", "more"]);
    tx.begin("claude", "p1");
    tx.git(&["-C", "foo", "reset", "-q", "--soft", "HEAD~1"]);
    assert_eq!(tx.stop(false).json, json!({}));
}

#[test]
fn an_unmerged_document_is_left() {
    let tx = Tx::new();
    tx.git(&["-C", "foo", "checkout", "-q", "-b", "other"]);
    tx.change("# foo\n\nOther.\n");
    tx.commit(&["-am", "other"]);
    tx.git(&["-C", "foo", "checkout", "-q", "main"]);
    tx.change("# foo\n\nMain.\n");
    tx.commit(&["-am", "main"]);
    tx.begin("claude", "p1");
    let merge = std::process::Command::new(tx.at("bin/git"))
        .args(["-C", &tx.at("foo")])
        .args(IDENTITY)
        .args(["merge", "-q", "other"])
        .output()
        .unwrap();
    assert!(!merge.status.success());
    assert!(fs::read_to_string(tx.readme()).unwrap().contains("<<<<<<<"));
    assert_eq!(tx.stop(false).json, json!({}));
}

#[test]
fn no_base_where_it_cannot_be_had() {
    // Too many changed files.
    let tx = Tx::new();
    for i in 0..=200 {
        put(&tx.at(&format!("foo/many/{i}.md")), "x\n");
    }
    tx.begin("claude", "p1");
    tx.assert_no_base("claude");
    tx.change("# foo\n\nMore.\n");
    assert_eq!(tx.stop(false).json, json!({}));
    // A detached HEAD.
    let tx = Tx::new();
    tx.detach();
    tx.begin("claude", "p1");
    tx.assert_no_base("claude");
    // Git out of time: the turn's other context still comes.
    let tx = Tx::new();
    let first = "case \"$*\" in *porcelain=v2*) /bin/sleep 5;; esac";
    let out = tx.call_with(
        "claude",
        "UserPromptSubmit",
        json!({"prompt_id": "p1"}),
        first,
        ROOMY,
    );
    assert!(
        out.context()[0].contains("The handoff note for this branch"),
        "{:?}",
        out.json
    );
    tx.assert_no_base("claude");
    // A look at the next turn's start that fails drops the earlier turn's.
    let tx = Tx::new();
    tx.begin("claude", "p0");
    assert!(tx.state("claude").get("turn_base").is_some());
    let fields = json!({"prompt_id": "p1"});
    tx.call_with("claude", "UserPromptSubmit", fields, first, ROOMY);
    tx.assert_no_base("claude");
    // A look at Stop that fails drops it.
    let tx = Tx::new();
    tx.begin("claude", "p1");
    tx.change("# foo\n\nMore.\n");
    let first = "case \"$*\" in *porcelain=v2*) exit 128;; esac";
    let out = tx.call_with("claude", "Stop", json!({"prompt_id": "p1"}), first, ROOMY);
    assert_eq!(out.json, json!({}));
    tx.assert_no_base("claude");
}

#[test]
fn pathspec_settings_are_ignored() {
    let tx = Tx::new();
    let begin = payload("claude", &tx.at("foo"), json!({"prompt_id": "p1"})).to_string();
    let mut command = tx.command("claude", "UserPromptSubmit", &tx.at("foo"));
    run(command.env("GIT_LITERAL_PATHSPECS", "1"), begin.as_bytes());
    tx.change("# foo\n\nMore.\n");
    let stop = payload(
        "claude",
        &tx.at("foo"),
        json!({"prompt_id": "p1", "stop_hook_active": false}),
    );
    let mut command = tx.command("claude", "Stop", &tx.at("foo"));
    let out = run(
        command.env("GIT_LITERAL_PATHSPECS", "1"),
        stop.to_string().as_bytes(),
    );
    assert_eq!(decision(&out), Some("block"));
}

#[test]
fn a_reason_told_after_a_write_is_not_repeated() {
    let tx = Tx::new();
    put(&tx.obstruction(), "x\n");
    tx.begin("claude", "p1");
    let guide = tx.guide();
    let context = tx.edit_as("claude", &guide, "# Guide\n", "p1").context();
    assert!(context[0].contains("is no directory"), "{context:?}");
    put(&guide, "# Guide\n\nMore.\n");
    assert_eq!(tx.stop(false).json, json!({}));
}

#[test]
fn a_later_stop_counts_what_changed_since() {
    let tx = Tx::new();
    tx.begin("claude", "p1");
    tx.change("# foo\n\nMore.\n");
    assert_eq!(decision(&tx.stop(false)), Some("block"));
    tx.stop(true);
    tx.change("# foo\n\nOther.\n");
    let out = tx.stop(true);
    let notices = out.notices();
    assert!(
        notices.contains("which this session wrote, has no matching translation"),
        "{notices}"
    );
    // Antigravity's, however it ended.
    let tx = Tx::new();
    tx.begin("antigravity", "");
    assert_eq!(tx.stop_as("antigravity", false, json!({})).json, json!({}));
    tx.change("# foo\n\nMore.\n");
    tx.call("antigravity", "Stop", json!({"executionNum": 1}));
    let written = tx.state("antigravity")["written"].clone();
    assert!(written.get(tx.real(&tx.readme())).is_some(), "{written}");
}

#[test]
fn a_file_tool_write_is_counted_once() {
    let tx = Tx::new();
    tx.begin("claude", "p1");
    tx.edit("# foo\n\nMore.\n");
    let reason = reason(&tx.stop(false));
    let listed = reason.lines().filter(|line| line.starts_with("- ")).count();
    assert_eq!(listed, 1, "{reason}");
}

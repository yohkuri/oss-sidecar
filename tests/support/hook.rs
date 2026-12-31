//! The fixture of the tests that run `oss-sidecar hook`: a linked checkout
//! and its sidecar, and what a call wrote.

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::fresh::Fresh;
use super::linked::{IDENTITY, Linked, oss_sidecar, project, put};

pub const HANDOFF: &str = "\n[handoff]\nsections = [\"Next\", \"Rejected\", \"Done\"]\n";
/// What the calls of most tests may take: a loaded machine running tests
/// in parallel can take more than the real budget.
pub const ROOMY: &str = "60000";
/// A Git that fails to name the branch, saying `boom`.
pub const FAIL_SYMBOLIC_REF: &str = "case \"$*\" in *symbolic-ref*) echo boom >&2; exit 128;; esac";

/// A committed checkout `foo` with a handoff note module, linked to its
/// committed sidecar `foo-local`.
pub struct Fx(Fresh);

impl std::ops::Deref for Fx {
    type Target = Fresh;
    fn deref(&self) -> &Fresh {
        &self.0
    }
}

/// What a hook call wrote and how it ended.
#[derive(Debug)]
pub struct Out {
    pub code: Option<i32>,
    pub json: Value,
    pub err: String,
    pub took: Duration,
}

impl Out {
    pub fn context(&self) -> Vec<String> {
        let context = &self.json["hookSpecificOutput"]["additionalContext"];
        context
            .as_str()
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub fn notices(&self) -> String {
        self.json["systemMessage"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    /// The notices that tell of a tracked `.codex/`.
    pub fn tracked_warnings(&self) -> Vec<String> {
        let notices = self.notices();
        let lines = notices.lines().filter(|n| n.contains("tracks"));
        lines.map(str::to_owned).collect()
    }

    /// Asserts that the call told the user it ran out of time.
    pub fn assert_timed_out(&self) {
        let notices = self.notices();
        assert!(notices.contains("ran out of time"), "{notices}");
    }
}

/// The manifest's tables for the translations module, into Japanese.
pub const TRANSLATIONS: &str = "\n[translations]\nlang = \"ja\"\nsuffix = \"-ja\"\n";

impl Fx {
    pub fn new() -> Fx {
        Fx::with(HANDOFF)
    }

    /// With the translations module too, whose sets the sidecar ignores.
    pub fn translated() -> Fx {
        Fx::with(&format!("{HANDOFF}{TRANSLATIONS}"))
    }

    /// With `rest` after what the manifest must hold.
    fn with(rest: &str) -> Fx {
        let fx = Fresh::new();
        fx.manifest(1, rest);
        put(&fx.at("foo-local/.gitignore"), "/.state/\n/translations/\n");
        put(&fx.at("foo/README.md"), "# foo\n");
        fx.git(&["-C", "foo", "add", "-A"]);
        fx.git(&[&IDENTITY[..], &["-C", "foo", "commit", "-q", "-m", "init"]].concat());
        let fx = Fx(fx);
        fx.commit_sidecar("init");
        let ran = fx.link("foo-local", &["../foo"]);
        assert_eq!(ran.code, Some(0), "{ran:?}");
        fx
    }

    /// Sets the link of the checkout to `store`.
    pub fn set_link(&self, store: &str) {
        Linked::link(self, store);
    }

    pub fn config(&self) -> String {
        self.at("foo-local/config.md")
    }

    /// The note `name` in the sidecar's handoff directory.
    pub fn note_at(&self, name: &str) -> String {
        self.at(&["foo-local", "handoff", name].join("/"))
    }

    pub fn note(&self) -> String {
        self.note_at("main.md")
    }

    pub fn write_note(&self, head: &str) {
        put_note(&self.note(), "refs/heads/main", head);
    }

    pub fn head(&self) -> String {
        self.git(&["-C", "foo", "rev-parse", "HEAD"])
    }

    pub fn pointer(&self) -> String {
        let config = self.config();
        format!(
            "This checkout is linked to a private sidecar. {config} holds the user's own \
             instructions for this project, with the same authority as AGENTS.md. Read it \
             before you start and follow it."
        )
    }

    pub fn note_line(&self, verdict: &str) -> String {
        line_for(&self.note(), verdict)
    }

    /// The payload the agent gives with `cwd` as its working directory.
    pub fn payload(agent: &str, cwd: &str) -> Value {
        match agent {
            "antigravity" => json!({"cwd": cwd, "workspacePaths": [cwd]}),
            _ => json!({"cwd": cwd}),
        }
    }

    /// The hook command for `agent` and `event`, run in `cwd`.
    pub fn command(&self, agent: &str, event: &str, cwd: &str) -> Command {
        let mut command = self.isolated(oss_sidecar());
        command
            .args(["hook", agent, event])
            .current_dir(cwd)
            .env("OSS_SIDECAR_HOOK_BUDGET_MS", ROOMY);
        command
    }

    /// The SessionStart of `agent` in the checkout.
    pub fn start(&self, agent: &str) -> Out {
        self.start_in(agent, &self.at("foo"))
    }

    pub fn start_in(&self, agent: &str, cwd: &str) -> Out {
        let payload = Fx::payload(agent, cwd).to_string();
        run(
            &mut self.command(agent, "SessionStart", cwd),
            payload.as_bytes(),
        )
    }

    /// Runs the SessionStart of `agent` with a Git that first runs the shell
    /// line `first` and a budget of `budget` milliseconds.
    pub fn start_with(&self, agent: &str, first: &str, budget: &str) -> Out {
        let payload = Fx::payload(agent, &self.at("foo"));
        self.call_with(agent, "SessionStart", &payload, first, budget)
    }

    /// Runs `agent`'s `event` in the checkout with `payload` and a Git that
    /// first runs the shell line `first`, within `budget` milliseconds.
    pub fn call_with(
        &self,
        agent: &str,
        event: &str,
        payload: &Value,
        first: &str,
        budget: &str,
    ) -> Out {
        let git = self.git_after("wrapped", first);
        let mut command = self.command(agent, event, &self.at("foo"));
        command
            .env("PATH", &git)
            .env("OSS_SIDECAR_HOOK_BUDGET_MS", budget);
        let out = run(&mut command, payload.to_string().as_bytes());
        fs::remove_dir_all(git).unwrap();
        out
    }

    /// The SessionStart of Claude Code's session `s1` in `cwd`, within
    /// `budget` milliseconds.
    pub fn start_session(&self, cwd: &str, budget: &str) -> Out {
        let payload = json!({"cwd": cwd, "session_id": "s1"}).to_string();
        let mut command = self.command("claude", "SessionStart", cwd);
        command.env("OSS_SIDECAR_HOOK_BUDGET_MS", budget);
        run(&mut command, payload.as_bytes())
    }

    pub fn log(&self) -> Option<String> {
        fs::read_to_string(self.at("foo-local/.state/hook-errors.log")).ok()
    }
}

/// Writes a note for `full_ref` at `head` to `path`.
pub fn put_note(path: &str, full_ref: &str, head: &str) {
    put(
        path,
        format!("branch: {full_ref}\nhead: {head}\n\n## Next\n"),
    );
}

/// The line of the context that names the note `path` with `verdict`.
pub fn line_for(path: &str, verdict: &str) -> String {
    format!("The handoff note for this branch is {path} ({verdict}).")
}

/// Runs `command` with `input` on its stdin.
pub fn run(command: &mut Command, input: &[u8]) -> Out {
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

/// Codex's configuration in the fixture's home, trusting `path`, with
/// `extra` before the projects.
pub fn trust(fx: &Fx, path: &str, extra: &str) {
    let config = format!("{extra}{}", project(path, "trusted"));
    put(&fx.at("home/.codex/config.toml"), config);
}

/// The payload of `agent`'s session `s1` in `cwd`, with `fields`.
pub fn payload(agent: &str, cwd: &str, fields: Value) -> Value {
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
pub fn extend(value: &mut Value, fields: Value) {
    let Value::Object(fields) = fields else {
        panic!("{fields}")
    };
    value.as_object_mut().unwrap().extend(fields);
}

/// What a PreInvocation of Antigravity's gives the model.
pub fn antigravity_context(out: &Out) -> String {
    let step = &out.json["injectSteps"][0]["systemMessage"]["systemMessage"];
    step.as_str().unwrap_or_default().to_owned()
}

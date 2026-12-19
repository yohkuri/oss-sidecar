//! What differs between the agents: Python's `agents`. What `setup`
//! registers: each agent's events, the time each event may take, and the
//! hooks object to merge into the agent's own configuration. And what the
//! hooks read and write: where the workspace is, which session it is, and
//! the shape of the output. See "Event mapping" in docs/design.md.

use std::ffi::{OsStr, OsString};
use std::time::Duration;

use serde_json::{Map, Value, json};

/// The agents whose hooks the tool answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
    Antigravity,
}

/// The time a hook call may take, counted from the start of the process:
/// ceilings until measured.
const SESSION_BUDGET: Duration = Duration::from_secs(5);
const DEFAULT_BUDGET: Duration = Duration::from_secs(2);

/// How far the agent's own timeout sits above the budget, as a backstop.
const TIMEOUT_MARGIN: u64 = 2;

/// The name of the entry the Antigravity hooks go under.
pub const ANTIGRAVITY_ENTRY: &str = "oss-sidecar";

/// What Codex is told at session start, since the hook cannot tell whether
/// the session was started with the grant.
pub const CODEX_GRANT: &str = "Writing the sidecar needs a grant. If a write there fails with \
     `operation not permitted`, say so and suggest restarting through `oss-sidecar codex`.";

impl Agent {
    pub const ALL: [Agent; 3] = [Agent::Claude, Agent::Codex, Agent::Antigravity];

    /// Its name on the command line and in its state files' names.
    pub fn name(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Antigravity => "antigravity",
        }
    }

    /// The agent of the name `name`.
    pub fn named(name: &OsStr) -> Option<Agent> {
        Agent::ALL.into_iter().find(|agent| name == agent.name())
    }

    /// Where the workspace may be, in order, from the hook's `payload`,
    /// environment `env` and working directory `cwd`: the first one inside
    /// a linked worktree counts. Each is a non-empty path, given once.
    ///
    /// Claude Code's `cwd` follows the model's `cd`, while
    /// `CLAUDE_PROJECT_DIR` stays at the project. Codex runs the hook in the
    /// session's working directory. Antigravity runs it in the directory of
    /// its hooks.json, so the workspace comes from the payload alone.
    pub fn workspaces(
        self,
        payload: &Map<String, Value>,
        env: &[(OsString, OsString)],
        cwd: &str,
    ) -> Vec<String> {
        let mut paths: Vec<String> = Vec::new();
        let mut add = |path: Option<&str>| {
            if let Some(path) = path.filter(|path| !path.is_empty())
                && !paths.iter().any(|known| known == path)
            {
                paths.push(path.to_owned());
            }
        };
        let text = |key| payload.get(key).and_then(Value::as_str);
        match self {
            Agent::Claude => {
                add(Some(
                    text("cwd").filter(|given| !given.is_empty()).unwrap_or(cwd),
                ));
                let project = env.iter().rfind(|(key, _)| key == "CLAUDE_PROJECT_DIR");
                add(project.and_then(|(_, value)| value.to_str()));
            }
            Agent::Codex => add(Some(cwd)),
            Agent::Antigravity => {
                add(text("cwd"));
                let paths = payload.get("workspacePaths").and_then(Value::as_array);
                for path in paths.into_iter().flatten() {
                    add(path.as_str());
                }
            }
        }
        paths
    }

    /// The id of the session that the hook's `payload` is about.
    pub fn session_id(self, payload: &Map<String, Value>) -> Option<&Value> {
        payload.get(match self {
            Agent::Claude | Agent::Codex => "session_id",
            Agent::Antigravity => "conversationId",
        })
    }

    /// What the agent is told at session start besides the pointer and the
    /// note.
    pub fn grant(self) -> Option<&'static str> {
        (self == Agent::Codex).then_some(CODEX_GRANT)
    }

    /// Whether notices at session start reach the user. Nothing at
    /// Antigravity's does.
    pub fn start_notices(self) -> bool {
        self != Agent::Antigravity
    }

    /// The paths a tool call wrote, as `payload` gives them: Claude Code's
    /// file tools, Codex's `apply_patch`, where relative paths are relative
    /// to the session's working directory, and Antigravity's file tools.
    /// None for a call that failed, where the agent says so.
    pub fn written(self, payload: &Map<String, Value>) -> Vec<&str> {
        fn text(value: Option<&Value>) -> Option<&str> {
            value
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        }
        match self {
            Agent::Claude => {
                let tool = payload.get("tool_name").and_then(Value::as_str);
                if !tool.is_some_and(|tool| CLAUDE_WRITE_TOOLS.contains(&tool)) {
                    return Vec::new();
                }
                let args = payload.get("tool_input").and_then(Value::as_object);
                text(args.and_then(|args| args.get("file_path")))
                    .into_iter()
                    .collect()
            }
            Agent::Codex => {
                if payload.get("tool_name").and_then(Value::as_str) != Some("apply_patch") {
                    return Vec::new();
                }
                let args = payload.get("tool_input").and_then(Value::as_object);
                let patch = args.and_then(|args| args.get("command")?.as_str());
                let response = payload.get("tool_response").and_then(Value::as_str);
                match patch {
                    Some(patch) if !response.is_some_and(patch_failed) => patch_paths(patch),
                    _ => Vec::new(),
                }
            }
            Agent::Antigravity => {
                if payload.get("error").is_some_and(truthy) {
                    return Vec::new();
                }
                let call = payload.get("toolCall").and_then(Value::as_object);
                let tool = call.and_then(|call| call.get("name")?.as_str());
                if !tool.is_some_and(|tool| ANTIGRAVITY_WRITE_TOOLS.contains(&tool)) {
                    return Vec::new();
                }
                let args = call.and_then(|call| call.get("args")?.as_object());
                text(args.and_then(|args| args.get("Path")))
                    .into_iter()
                    .collect()
            }
        }
    }

    /// Whether the call for `event` starts a turn: Antigravity's
    /// PreInvocation with `invocationNum` 0, or the others' UserPromptSubmit.
    pub fn turn_start(self, event: &str, payload: &Map<String, Value>) -> bool {
        match self {
            Agent::Claude | Agent::Codex => event == "UserPromptSubmit",
            Agent::Antigravity => {
                let num = payload.get("invocationNum").and_then(Value::as_i64);
                event == "PreInvocation" && num == Some(0)
            }
        }
    }

    /// The id that tells this turn from others in `payload`: Claude Code's
    /// `prompt_id` and Codex's `turn_id`, the same through a Stop
    /// continuation. Outer None for Antigravity, which gives none, so that
    /// its turns are counted; inner None when the payload lacks it.
    pub fn turn_id(self, payload: &Map<String, Value>) -> Option<Option<&str>> {
        let key = match self {
            Agent::Claude => "prompt_id",
            Agent::Codex => "turn_id",
            Agent::Antigravity => return None,
        };
        let id = payload.get(key).and_then(Value::as_str);
        Some(id.filter(|id| !id.is_empty()))
    }

    /// Whether a Stop hook already continued this turn, from the Stop's
    /// `payload`; None when that cannot be told, which never counts as no.
    /// Claude Code and Codex keep `stop_hook_active` true for the rest of
    /// the turn. Antigravity tells only whether an earlier Stop came in the
    /// turn ([`Agent::later_stop`]), and counts only when the turn stopped
    /// normally, with `terminationReason` `NO_TOOL_CALL`.
    pub fn continued(self, payload: &Map<String, Value>) -> Option<bool> {
        match self {
            Agent::Claude | Agent::Codex => payload.get("stop_hook_active")?.as_bool(),
            Agent::Antigravity => {
                let reason = payload.get("terminationReason").and_then(Value::as_str);
                if reason == Some("NO_TOOL_CALL") {
                    self.later_stop(payload)
                } else {
                    None
                }
            }
        }
    }

    /// Whether an earlier Stop came in this turn, however the turn stopped:
    /// Antigravity's `executionNum` counts the turn's Stops from 0. None
    /// for the others, and when it is no count.
    pub fn later_stop(self, payload: &Map<String, Value>) -> Option<bool> {
        if self != Agent::Antigravity {
            return None;
        }
        let num = payload.get("executionNum")?.as_i64()?;
        (num >= 0).then_some(num > 0)
    }

    /// Whether context returned after a tool call reaches the model within
    /// the turn. Antigravity's does not, so its notices wait for the next
    /// PreInvocation.
    pub fn write_notice_now(self) -> bool {
        self != Agent::Antigravity
    }

    /// Whether the call for `event` compares the tool's `.codex/` and
    /// restores its `config.toml`: Claude Code's after a tool call and at
    /// Stop, since it does not keep its tools out of `.codex/`. Codex keeps
    /// `.codex/` read-only, and Antigravity's is restored at session start.
    pub fn watches_codex(self, event: &str) -> bool {
        self == Agent::Claude && matches!(event, "PostToolUse" | "Stop")
    }

    /// The hook's output for `event`: `context` for the model, `notices`
    /// for the user, and `block`, the reason for the model to go on, at
    /// Stop.
    ///
    /// Claude Code and Codex take the context as `additionalContext` and
    /// show `systemMessage` to the user; `decision: block` continues the
    /// turn. Antigravity takes the context as a `systemMessage` step and
    /// `decision: continue`, and has no channel for notices at these events,
    /// so they are left out.
    pub fn render(
        self,
        event: &str,
        context: Option<&str>,
        notices: &[String],
        block: Option<&str>,
    ) -> Value {
        let mut out = Map::new();
        let context = context.filter(|context| !context.is_empty());
        if let Some(reason) = block.filter(|block| !block.is_empty()) {
            let decision = match self {
                Agent::Claude | Agent::Codex => "block",
                Agent::Antigravity => "continue",
            };
            out.insert("decision".into(), decision.into());
            out.insert("reason".into(), reason.into());
        }
        match self {
            Agent::Claude | Agent::Codex => {
                if !notices.is_empty() {
                    out.insert("systemMessage".into(), notices.join("\n").into());
                }
                if let Some(context) = context {
                    let specific = json!({"hookEventName": event, "additionalContext": context});
                    out.insert("hookSpecificOutput".into(), specific);
                }
            }
            Agent::Antigravity => {
                if let Some(context) = context {
                    let step = json!({"systemMessage": {"systemMessage": context}});
                    out.insert("injectSteps".into(), Value::Array(vec![step]));
                }
            }
        }
        Value::Object(out)
    }

    /// The events the global hook registers, in order.
    pub fn events(self) -> [&'static str; 4] {
        match self {
            Agent::Claude | Agent::Codex => {
                ["SessionStart", "UserPromptSubmit", "PostToolUse", "Stop"]
            }
            Agent::Antigravity => ["SessionStart", "PreInvocation", "PostToolUse", "Stop"],
        }
    }

    /// The object to merge into the agent's user configuration, with
    /// `handler(event)` as each event's hook.
    ///
    /// Claude Code's PostToolUse runs only for the tools whose writes count;
    /// its SessionStart has no matcher, so it also runs on resume, clear and
    /// compact. Codex hashes the timeout into the hook's identity, so
    /// changing it means reviewing the hook again. Antigravity's entry is
    /// named, and only its PostToolUse takes a matcher.
    pub fn snippet(self, handler: impl Fn(&str) -> Value) -> Value {
        // An entry of a matcher, when there is one, and the hooks, in this
        // order.
        let entry = |matcher: Option<&str>, hooks: Value| {
            let mut entry = Map::new();
            if let Some(matcher) = matcher {
                entry.insert("matcher".into(), matcher.into());
            }
            entry.insert("hooks".into(), hooks);
            Value::Array(vec![Value::Object(entry)])
        };
        let hooks = self.events().into_iter().map(|event| {
            let hooks = Value::Array(vec![handler(event)]);
            let entries = match (self, event) {
                (Agent::Claude, "PostToolUse") => entry(Some("Write|Edit|Bash"), hooks),
                (Agent::Claude | Agent::Codex, _) => entry(None, hooks),
                (Agent::Antigravity, "PostToolUse") => entry(Some("*"), hooks),
                (Agent::Antigravity, _) => hooks,
            };
            (event.to_owned(), entries)
        });
        let name = match self {
            Agent::Claude | Agent::Codex => "hooks",
            Agent::Antigravity => ANTIGRAVITY_ENTRY,
        };
        let mut snippet = Map::new();
        snippet.insert(name.into(), Value::Object(hooks.collect()));
        Value::Object(snippet)
    }
}

/// Claude Code's file tools whose paths count.
const CLAUDE_WRITE_TOOLS: [&str; 2] = ["Write", "Edit"];
/// Antigravity's: `edit_file` names its file `Path` too.
const ANTIGRAVITY_WRITE_TOOLS: [&str; 2] = ["write_file", "edit_file"];
/// The file lines of an `apply_patch` patch.
const PATCH_HEADERS: [&str; 4] = ["Add File", "Update File", "Delete File", "Move to"];

/// The paths that the file lines of the patch `patch` name, trimmed as
/// Codex trims them.
fn patch_paths(patch: &str) -> Vec<&str> {
    patch
        .split('\n')
        .filter_map(|line| {
            let (header, path) = line.strip_prefix("*** ")?.split_once(": ")?;
            let path = path.trim();
            (PATCH_HEADERS.contains(&header) && !path.is_empty()).then_some(path)
        })
        .collect()
}

/// Whether Codex's `tool_response` says the patch failed: it starts with
/// `Exit code: ` and a code other than 0.
fn patch_failed(response: &str) -> bool {
    let Some(rest) = response.strip_prefix("Exit code: ") else {
        return false;
    };
    let code = rest.split(|c: char| !c.is_ascii_digit()).next();
    code.is_some_and(|code| !code.is_empty() && code != "0")
}

/// Whether `value` counts as true, as Python takes it: anything but null,
/// false, zero and what is empty.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// The time a call for `event` may take.
pub fn budget(event: &str) -> Duration {
    match event {
        "SessionStart" | "Stop" => SESSION_BUDGET,
        _ => DEFAULT_BUDGET,
    }
}

/// The agent's own timeout for `event`, in whole seconds.
pub fn timeout(event: &str) -> u64 {
    timeout_after(budget(event))
}

fn timeout_after(budget: Duration) -> u64 {
    let rounded_up = budget.as_secs() + u64::from(budget.subsec_nanos() > 0);
    rounded_up + TIMEOUT_MARGIN
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn timeouts_sit_above_the_budget_rounded_up() {
        assert_eq!(timeout("SessionStart"), 7);
        assert_eq!(timeout("Stop"), 7);
        assert_eq!(timeout("UserPromptSubmit"), 4);
        assert_eq!(timeout("PreInvocation"), 4);
        assert_eq!(timeout_after(Duration::from_millis(4200)), 7);
        assert_eq!(timeout_after(Duration::from_nanos(4_000_000_001)), 7);
    }

    #[test]
    fn codex_patch_paths_are_trimmed_and_a_failed_patch_wrote_nothing() {
        let patch = "*** Begin Patch\n*** Add File: a.md  \n+x\n*** Delete File: b.md\n\
                     *** Update File: c.md\n*** Move to: d.md\r\n@@\n-x\n+y\n*** Add File:   \n\
                     *** End Patch";
        let call = |fields: Value| {
            let mut payload = json!({"tool_name": "apply_patch", "tool_input": {"command": patch}});
            payload
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            let written = Agent::Codex.written(payload.as_object().unwrap());
            written.into_iter().map(str::to_owned).collect::<Vec<_>>()
        };
        let all = ["a.md", "b.md", "c.md", "d.md"];
        assert_eq!(call(json!({})), all);
        let applied = "Exit code: 0\nOutput:\nSuccess.";
        assert_eq!(call(json!({"tool_response": applied})), all);
        let failed = "Exit code: 1\nOutput:\nfailed to find context";
        assert!(call(json!({"tool_response": failed})).is_empty());
        assert!(call(json!({"tool_name": "Bash"})).is_empty());
    }

    #[test]
    fn a_turn_starts_at_the_first_invocation_only() {
        let at = |num: Value| {
            let payload = json!({"invocationNum": num});
            Agent::Antigravity.turn_start("PreInvocation", payload.as_object().unwrap())
        };
        assert!(at(json!(0)));
        for other in [json!(1), json!(false), json!(0.0), json!("0"), Value::Null] {
            assert!(!at(other.clone()), "{other}");
        }
        let empty = Map::new();
        assert!(Agent::Claude.turn_start("UserPromptSubmit", &empty));
        assert!(!Agent::Claude.turn_start("PreInvocation", &empty));
    }

    #[test]
    fn only_a_stop_that_says_so_counts_as_continued() {
        let ask = |agent: Agent, payload: Value| {
            let payload = payload.as_object().unwrap();
            (agent.continued(payload), agent.later_stop(payload))
        };
        for agent in [Agent::Claude, Agent::Codex] {
            assert_eq!(
                ask(agent, json!({"stop_hook_active": true})),
                (Some(true), None)
            );
            assert_eq!(
                ask(agent, json!({"stop_hook_active": false})),
                (Some(false), None)
            );
            for odd in [
                json!({}),
                json!({"stop_hook_active": 0}),
                json!({"stop_hook_active": "false"}),
            ] {
                assert_eq!(ask(agent, odd.clone()), (None, None), "{odd}");
            }
        }
        let normal = |num: Value| json!({"terminationReason": "NO_TOOL_CALL", "executionNum": num});
        let agy = Agent::Antigravity;
        assert_eq!(ask(agy, normal(json!(0))), (Some(false), Some(false)));
        assert_eq!(ask(agy, normal(json!(2))), (Some(true), Some(true)));
        for odd in [json!(-1), json!(1.0), json!(true), json!("1"), Value::Null] {
            assert_eq!(ask(agy, normal(odd.clone())), (None, None), "{odd}");
        }
        let ended = json!({"terminationReason": "ERROR", "executionNum": 1});
        assert_eq!(ask(agy, ended), (None, Some(true)));
        assert_eq!(ask(agy, json!({"executionNum": 0})), (None, Some(false)));
    }

    #[test]
    fn a_turn_is_named_by_its_id_or_counted() {
        let id = |agent: Agent, payload: Value| {
            agent
                .turn_id(payload.as_object().unwrap())
                .map(|id| id.map(str::to_owned))
        };
        assert_eq!(
            id(Agent::Claude, json!({"prompt_id": "p1"})),
            Some(Some("p1".into()))
        );
        assert_eq!(
            id(Agent::Codex, json!({"turn_id": "t1"})),
            Some(Some("t1".into()))
        );
        assert_eq!(id(Agent::Claude, json!({"prompt_id": ""})), Some(None));
        assert_eq!(id(Agent::Codex, json!({"prompt_id": "p1"})), Some(None));
        assert_eq!(id(Agent::Antigravity, json!({"turn_id": "t1"})), None);
    }

    #[test]
    fn each_snippet_takes_the_agents_events_in_order() {
        let handler = |event: &str| json!(event);
        let claude = Agent::Claude.snippet(handler);
        let names: Vec<_> = claude["hooks"].as_object().unwrap().keys().collect();
        assert_eq!(names, Agent::Claude.events());
        assert_eq!(
            claude["hooks"]["PostToolUse"],
            json!([{"matcher": "Write|Edit|Bash", "hooks": ["PostToolUse"]}])
        );
        assert_eq!(claude["hooks"]["Stop"], json!([{"hooks": ["Stop"]}]));
        let codex = Agent::Codex.snippet(handler);
        assert_eq!(
            codex["hooks"]["PostToolUse"],
            json!([{"hooks": ["PostToolUse"]}])
        );
        let antigravity = Agent::Antigravity.snippet(handler);
        let named = &antigravity[ANTIGRAVITY_ENTRY];
        let names: Vec<_> = named.as_object().unwrap().keys().collect();
        assert_eq!(names, Agent::Antigravity.events());
        assert_eq!(
            named["PostToolUse"],
            json!([{"matcher": "*", "hooks": ["PostToolUse"]}])
        );
        assert_eq!(named["PreInvocation"], json!(["PreInvocation"]));
    }
}

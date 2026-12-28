//! What differs between the agents: Python's `agents`. What `setup`
//! registers: each agent's hooks, the time each may take, and the hooks
//! object to merge into the agent's own configuration. And what the hooks
//! read and write: where the workspace is, which session it is, and the
//! shape of the output. See "Event mapping" in docs/design.md.

use std::ffi::{OsStr, OsString};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::base::env::var;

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
/// The user's own scripts take most of these.
const AFTER_WRITE_BUDGET: Duration = Duration::from_secs(60);
const BEFORE_STOP_BUDGET: Duration = Duration::from_secs(600);

/// The tool's own names for the hooks that run the user's scripts, each a
/// hook of its own beside the tool's other one at PostToolUse and at Stop.
pub const AFTER_WRITE_EVENT: &str = "AfterWrite";
pub const BEFORE_STOP_EVENT: &str = "BeforeStop";

/// A hook that an agent's user configuration registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hook {
    /// The event of the agent's that it is registered for.
    pub on: &'static str,
    /// The event that the tool is called with: the same, or one of the
    /// tool's own.
    pub event: &'static str,
    /// The tools that it runs for, where the event has any and it does not
    /// run for all.
    matcher: Option<&'static str>,
    /// The time that a call may take.
    pub budget: Duration,
}

impl Hook {
    const fn new(event: &'static str, budget: Duration) -> Hook {
        Hook {
            on: event,
            event,
            matcher: None,
            budget,
        }
    }

    const fn matching(self, matcher: Option<&'static str>) -> Hook {
        Hook { matcher, ..self }
    }

    const fn on(self, on: &'static str) -> Hook {
        Hook { on, ..self }
    }

    /// The agent's own timeout for it, in whole seconds.
    pub fn timeout(&self) -> u64 {
        self.budget.as_secs() + TIMEOUT_MARGIN
    }
}

/// How far the agent's own timeout sits above the budget, as a backstop.
const TIMEOUT_MARGIN: u64 = 2;

/// The name of the entry the Antigravity hooks go under.
pub const ANTIGRAVITY_ENTRY: &str = "oss-sidecar";

/// What Codex is told at session start, since the hook cannot tell whether
/// the session was started with the grant.
pub const CODEX_GRANT: &str = "Writing the sidecar needs a grant. If a write there fails with \
     `operation not permitted`, say so and suggest a new session with `oss-sidecar codex`.";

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
                add(var(env, "CLAUDE_PROJECT_DIR").and_then(OsStr::to_str));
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
                let failed = |error: &Value| !error.is_null() && error != "";
                if payload.get("error").is_some_and(failed) {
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

    /// Whether the turn that the Stop's `payload` is about came to its end:
    /// not when it was cut off, nor while work of its own goes on in the
    /// background, which brings another Stop once it ends. Claude Code lists
    /// that work, also what does not end with the turn, such as a server in
    /// a shell.
    pub fn finished(self, payload: &Map<String, Value>) -> bool {
        match self {
            Agent::Claude => {
                let tasks = payload.get("background_tasks").and_then(Value::as_array);
                let mut kinds = tasks.into_iter().flatten().map(|task| &task["type"]);
                !kinds.any(|kind| kind == "subagent" || kind == "workflow")
            }
            Agent::Codex => true,
            Agent::Antigravity => {
                let is = |key: &str, value: Value| payload.get(key) == Some(&value);
                is("terminationReason", "NO_TOOL_CALL".into()) && is("fullyIdle", true.into())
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
        Some(payload.get("executionNum")?.as_u64()? > 0)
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
        context: &str,
        notices: &[String],
        block: Option<&str>,
    ) -> Value {
        let mut out = Map::new();
        let context = Some(context).filter(|context| !context.is_empty());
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

    /// The hooks that the agent's user configuration registers, in order.
    ///
    /// Claude Code's PostToolUse runs only for the tools whose writes count;
    /// its SessionStart has no matcher, so it also runs on resume, clear and
    /// compact. Codex hashes the timeout into the hook's identity, so
    /// changing a budget means reviewing the hook again.
    pub fn hooks(self) -> [Hook; 6] {
        let (turn, tools, file_tools) = match self {
            Agent::Claude => ("UserPromptSubmit", Some("Write|Edit|Bash"), "Write|Edit"),
            Agent::Codex => ("UserPromptSubmit", None, "apply_patch"),
            Agent::Antigravity => ("PreInvocation", Some("*"), "write_file|edit_file"),
        };
        [
            Hook::new("SessionStart", SESSION_BUDGET),
            Hook::new(turn, DEFAULT_BUDGET),
            Hook::new("PostToolUse", DEFAULT_BUDGET).matching(tools),
            Hook::new(AFTER_WRITE_EVENT, AFTER_WRITE_BUDGET)
                .on("PostToolUse")
                .matching(Some(file_tools)),
            Hook::new("Stop", SESSION_BUDGET),
            Hook::new(BEFORE_STOP_EVENT, BEFORE_STOP_BUDGET).on("Stop"),
        ]
    }

    /// The hook of the agent that calls the tool with `event`.
    pub fn hook(self, event: &str) -> Option<Hook> {
        self.hooks().into_iter().find(|hook| hook.event == event)
    }

    /// What the agent's user configuration holds for `hook` with `handler`
    /// as what it runs: a matcher group, or, for the events of Antigravity
    /// that take no matcher, the handler itself.
    pub fn entry(self, hook: &Hook, handler: Value) -> Value {
        match (self, hook.matcher) {
            (_, Some(matcher)) => json!({"matcher": matcher, "hooks": [handler]}),
            (Agent::Claude | Agent::Codex, None) => json!({"hooks": [handler]}),
            (Agent::Antigravity, None) => handler,
        }
    }

    /// The object to merge into the agent's user configuration, with
    /// `handler(hook)` as what each hook runs. Antigravity's has a name.
    pub fn snippet(self, handler: impl Fn(&Hook) -> Value) -> Value {
        let mut hooks = Map::new();
        for hook in self.hooks() {
            let entry = self.entry(&hook, handler(&hook));
            let entries = hooks.entry(hook.on).or_insert_with(|| json!([]));
            entries.as_array_mut().expect("made above").push(entry);
        }
        let name = match self {
            Agent::Claude | Agent::Codex => "hooks",
            Agent::Antigravity => ANTIGRAVITY_ENTRY,
        };
        let mut snippet = Map::new();
        snippet.insert(name.into(), Value::Object(hooks));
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn timeouts_sit_above_the_budget() {
        for agent in Agent::ALL {
            let timeouts = agent.hooks().map(|hook| hook.timeout());
            assert_eq!(timeouts, [7, 4, 4, 62, 7, 602]);
        }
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
        assert!(!at(json!(1)));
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
        assert_eq!(ask(agy, normal(Value::Null)), (None, None));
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
    fn a_turn_has_not_finished_while_its_own_work_goes_on() {
        let finished = |agent: Agent, payload: Value| agent.finished(payload.as_object().unwrap());
        let tasks = |kinds: &[&str]| {
            let tasks = kinds.iter().map(|kind| json!({"type": kind}));
            json!({"background_tasks": tasks.collect::<Vec<_>>()})
        };
        for (kinds, expected) in [
            (&[][..], true),
            (&["shell", "teammate", "monitor"], true),
            (&["shell", "subagent"], false),
            (&["workflow"], false),
        ] {
            assert_eq!(finished(Agent::Claude, tasks(kinds)), expected, "{kinds:?}");
        }
        for agent in [Agent::Claude, Agent::Codex] {
            assert!(finished(agent, json!({})));
        }
        let agy = |reason: &str, idle: Value| {
            let payload = json!({"terminationReason": reason, "fullyIdle": idle});
            finished(Agent::Antigravity, payload)
        };
        assert!(agy("NO_TOOL_CALL", json!(true)));
        assert!(!agy("NO_TOOL_CALL", json!(false)));
        assert!(!agy("NO_TOOL_CALL", Value::Null));
        assert!(!agy("ERROR", json!(true)));
    }

    #[test]
    fn each_snippet_has_the_agents_hooks_in_order() {
        let handler = |hook: &Hook| json!(hook.event);
        for agent in Agent::ALL {
            let snippet = agent.snippet(handler);
            let (_, by_event) = snippet.as_object().unwrap().iter().next().unwrap();
            let names: Vec<_> = by_event.as_object().unwrap().keys().collect();
            let mut events = agent.hooks().map(|hook| hook.on).to_vec();
            events.dedup();
            assert_eq!(names, events);
        }
        let claude = &Agent::Claude.snippet(handler)["hooks"];
        assert_eq!(
            claude["PostToolUse"],
            json!([
                {"matcher": "Write|Edit|Bash", "hooks": ["PostToolUse"]},
                {"matcher": "Write|Edit", "hooks": ["AfterWrite"]},
            ])
        );
        assert_eq!(
            claude["Stop"],
            json!([{"hooks": ["Stop"]}, {"hooks": ["BeforeStop"]}])
        );
        let codex = &Agent::Codex.snippet(handler)["hooks"];
        assert_eq!(
            codex["PostToolUse"],
            json!([
                {"hooks": ["PostToolUse"]},
                {"matcher": "apply_patch", "hooks": ["AfterWrite"]},
            ])
        );
        let antigravity = &Agent::Antigravity.snippet(handler)[ANTIGRAVITY_ENTRY];
        assert_eq!(
            antigravity["PostToolUse"],
            json!([
                {"matcher": "*", "hooks": ["PostToolUse"]},
                {"matcher": "write_file|edit_file", "hooks": ["AfterWrite"]},
            ])
        );
        assert_eq!(antigravity["PreInvocation"], json!(["PreInvocation"]));
        assert_eq!(antigravity["Stop"], json!(["Stop", "BeforeStop"]));
    }
}

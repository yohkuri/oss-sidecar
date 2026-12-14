//! What differs between the agents: Python's `agents`. Only what `setup`
//! registers so far: each agent's events, the time each event may take,
//! and the hooks object to merge into the agent's own configuration.

use std::time::Duration;

use serde_json::{Map, Value};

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

//! Whether the global hooks are registered with each agent as `setup` prints
//! them, and whether the agent runs them.

use std::ffi::{OsStr, OsString};
use std::io;
use std::time::Duration;

use serde_json::{Value, json};

use super::note_others;
use crate::NAME;
use crate::agents::{Agent, Hook};
use crate::base::env::var;
use crate::base::json;
use crate::base::posix_path::{isabs, join, utf8};
use crate::base::which::{executable_file, which};
use crate::codex::live::{self, Status};
use crate::codex::trust;
use crate::fsx::read_file;
use crate::prelude;
use crate::report::Report;
use crate::rt::Deadline;
use crate::rt::proc::{self, Options};

/// The plugins whose option is Claude Code's Project instructions, and what
/// it is unless set.
const INSTRUCTIONS_PLUGINS: [&str; 2] = ["agents-md@builtin", "cc-plugin-agents-md@builtin"];
const DEFAULT_INSTRUCTIONS: &str = "claude-md-or-agents-md";

const RETRUST: &str = "restart Codex and trust the hooks in /hooks";

const SHELL_TIMEOUT: Duration = Duration::from_secs(10);

type Env<'a> = &'a [(OsString, OsString)];

/// Checks the registration in the configuration of the user whose
/// environment is `env` and home directory `home`, for each agent that has
/// any.
pub fn check(env: Env, home: &str, report: &mut Report) {
    for agent in Agent::ALL {
        let (directory, file) = match agent {
            Agent::Claude => {
                let set = var(env, "CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty());
                let directory = match set.map(|dir| utf8(dir.to_owned())) {
                    Some(Ok(dir)) => dir,
                    Some(Err(why)) => {
                        report.unchecked("invalid", format!("claude: CLAUDE_CONFIG_DIR: {why}"));
                        continue;
                    }
                    None => join(home, ".claude"),
                };
                (directory, "settings.json")
            }
            Agent::Codex => match trust::home(env) {
                Ok(directory) => (directory, "hooks.json"),
                Err(why) => {
                    let why = format!("codex: {why}; Codex refuses to start with it");
                    report.problem("invalid", why);
                    continue;
                }
            },
            Agent::Antigravity => (join(home, ".gemini/config"), "hooks.json"),
        };
        let name = agent.name();
        match std::fs::metadata(&directory) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let note = format!("{name}: {directory} does not exist; skipped");
                report.add("note", note);
                continue;
            }
            Err(e) => {
                report.unchecked("invalid", format!("{name}: {directory}: {e}"));
                continue;
            }
        }
        let registered = match registered(agent, &directory, file, home, report) {
            Ok(registered) => registered,
            Err(why) => {
                report.unchecked("invalid", why);
                continue;
            }
        };
        check_events(agent, &registered, home, report);
        if agent == Agent::Codex && !registered.hits.is_empty() {
            ask_codex(&registered.hits, env, report);
            check_shell(env, report);
        }
    }
}

/// A registered handler that runs this tool.
struct Hit {
    /// What it calls the tool for.
    hook: Hook,
    /// The agent's event that it is registered for.
    on: String,
    /// The executable it runs.
    exe: String,
    /// The file that registers it.
    file: String,
    handler: Value,
    matcher: Option<Value>,
    /// The index of its entry among the event's, and its own in the entry's
    /// `hooks`; None when the entry is the handler itself.
    entry: usize,
    index: Option<usize>,
}

/// What an agent's configuration says of this tool's hooks.
struct Registered {
    /// Where its hooks may be, for a message.
    place: String,
    hits: Vec<Hit>,
    /// The hooks registered in an entry that is disabled.
    disabled: Vec<Hook>,
}

/// Reads the hooks of `agent` from `file` in `directory`, and for Codex from
/// its `config.toml` too; or says why a file does not read. What else there
/// keeps the hooks from running goes to `report`.
fn registered(
    agent: Agent,
    directory: &str,
    file: &str,
    home: &str,
    report: &mut Report,
) -> Result<Registered, String> {
    let path = join(directory, file);
    let data = load(&path).map_err(|why| format!("{path}: {why}"))?;
    let hits = |path: &str, lists: &Value| hits(agent, path, lists, home);
    let mut found = Registered {
        place: path.clone(),
        hits: Vec::new(),
        disabled: Vec::new(),
    };
    match agent {
        Agent::Claude => {
            check_claude_settings(&path, &data, report);
            found.hits = hits(&path, &data["hooks"]);
        }
        Agent::Codex => {
            found.hits = hits(&path, &data["hooks"]);
            let path = join(directory, "config.toml");
            let config = trust::read(&path).map_err(|why| why.to_string())?;
            if let Some(hooks) = config.get("hooks").filter(|hooks| hooks.is_table()) {
                let lists = serde_json::to_value(hooks).map_err(|e| format!("{path}: {e}"))?;
                found.hits.extend(hits(&path, &lists));
                found.place += &format!(" or {path}");
            }
        }
        // Its hooks are in entries that have names, whichever they are.
        Agent::Antigravity => {
            for (name, entry) in data.as_object().into_iter().flatten() {
                let ours = hits(&path, entry);
                if entry["enabled"] != false {
                    found.hits.extend(ours);
                } else if !ours.is_empty() {
                    let why = format!("antigravity: the entry {name} in {path} is disabled");
                    report.problem("disabled", why);
                    found.disabled.extend(ours.iter().map(|hit| hit.hook));
                }
            }
        }
    }
    Ok(found)
}

/// The JSON object in the file at `path`, empty when there is none.
fn load(path: &str) -> Result<Value, String> {
    let Some(data) = read_file(path).map_err(|e| e.to_string())? else {
        return Ok(json!({}));
    };
    let data = json::loads_bytes(&data).map_err(|e| e.to_string())?;
    match data.is_object() {
        true => Ok(data),
        false => Err("not a JSON object".to_owned()),
    }
}

/// The handlers that run this tool in `lists`, which holds each event's
/// entries by its name.
fn hits(agent: Agent, path: &str, lists: &Value, home: &str) -> Vec<Hit> {
    let mut found = Vec::new();
    for hook in agent.hooks() {
        // Under every event, since the command alone says what the tool does.
        for (on, entries) in lists.as_object().into_iter().flatten() {
            let entries = entries.as_array().into_iter().flatten();
            for (entry, content) in entries.enumerate() {
                let mut add = |handler: &Value, index: Option<usize>| {
                    let command = handler["command"].as_str();
                    let exe = command.and_then(|c| prelude::agent_exe(c, agent, hook.event, home));
                    if let Some(exe) = exe {
                        found.push(Hit {
                            hook,
                            on: on.clone(),
                            exe,
                            file: path.to_owned(),
                            handler: handler.clone(),
                            matcher: content.get("matcher").cloned(),
                            entry,
                            index,
                        });
                    }
                };
                match content["hooks"].as_array() {
                    Some(handlers) => {
                        for (index, handler) in handlers.iter().enumerate() {
                            add(handler, Some(index));
                        }
                    }
                    None => add(content, None),
                }
            }
        }
    }
    found
}

/// What Claude Code's `settings.json` at `path` says besides the hooks.
fn check_claude_settings(path: &str, data: &Value, report: &mut Report) {
    let set = INSTRUCTIONS_PLUGINS.iter().filter_map(|plugin| {
        let value = &data["pluginConfigs"][plugin]["options"]["instructionFiles"];
        Some(format!("{} (pluginConfigs.{plugin})", value.as_str()?))
    });
    let mut set: Vec<String> = set.collect();
    if set.is_empty() {
        set.push(format!("{DEFAULT_INSTRUCTIONS} (the default)"));
    }
    let set = set.join(", ");
    report.add("note", format!("claude: Project instructions is {set}"));
    if data["disableAllHooks"] == true {
        let why = format!("claude: disableAllHooks is set in {path}, so no hook runs");
        report.problem("disabled", why);
    }
}

/// Compares what is registered for each event with what `setup` prints.
fn check_events(agent: Agent, registered: &Registered, home: &str, report: &mut Report) {
    let Registered {
        place,
        hits,
        disabled,
    } = registered;
    let name = agent.name();
    let prints = format!("{NAME} setup {name} prints");
    if hits.is_empty() && disabled.is_empty() {
        let why = format!("{name}: no {NAME} hook in {place}; {prints} them");
        report.problem("unregistered", why);
        return;
    }
    let mut exes = Vec::new();
    for hook in agent.hooks() {
        let event = hook.event;
        let hits: Vec<&Hit> = hits.iter().filter(|hit| hit.hook == hook).collect();
        if hits.is_empty() && !disabled.contains(&hook) {
            let why = format!("{name} {event}: no {NAME} hook in {place}; {prints} it");
            report.problem("unregistered", why);
        }
        if hits.len() > 1 {
            let why = format!("{name} {event}: registered {} times in {place}", hits.len());
            report.problem("duplicate", why);
        }
        for hit in hits {
            if isabs(&hit.exe) && !executable_file(&hit.exe) {
                let why = format!(
                    "{name} {event}: {} is not an executable file, so the hook does nothing",
                    hit.exe
                );
                report.problem("missing", why);
            } else if agent == Agent::Codex && hit.index.is_none() {
                let why = format!(
                    "{name} {event}: not inside a matcher group, so Codex does not load it; \
                     replace it with what {prints}"
                );
                report.problem("outdated", why);
            } else if hit.on != hook.on {
                let why = format!(
                    "{name} {event}: registered for {} instead of {}; {prints} it",
                    hit.on, hook.on
                );
                report.problem("misplaced", why);
            } else if !as_printed(agent, hit, home) {
                let why = format!("{name} {event}: differs from what {prints} now; replace it");
                report.problem("outdated", why);
            } else {
                report.add("ok", format!("{name} {event}"));
                exes.push(hit.exe.clone());
            }
        }
    }
    note_others(name, exes, report);
}

/// Whether `hit` is what `setup` prints for its executable, whose path is
/// absolute there: a hook runs wherever the agent does. Other handlers may
/// be beside it, and an empty matcher is none.
fn as_printed(agent: Agent, hit: &Hit, home: &str) -> bool {
    let matcher = hit.matcher.as_ref().filter(|matcher| *matcher != "");
    let printed = |exe: &String| {
        let entry = agent.entry(&hit.hook, prelude::handler(agent, &hit.hook, exe));
        let handler = match hit.index {
            Some(_) => &entry["hooks"][0],
            None => &entry,
        };
        hit.handler == *handler && matcher == entry.get("matcher")
    };
    isabs(&hit.exe) && prelude::words(&hit.exe, home).iter().any(printed)
}

/// Reports whether Codex runs each of `hits`, as Codex says itself.
fn ask_codex(hits: &[Hit], env: Env, report: &mut Report) {
    // It loads none outside a matcher group.
    let grouped = hits.iter().filter_map(|hit| Some((hit, hit.index?)));
    let hits: Vec<_> = grouped.collect();
    if hits.is_empty() {
        return;
    }
    let Some(exe) = which("codex", var(env, "PATH")) else {
        let why = "codex: no codex on PATH to ask whether it runs the hooks";
        report.unchecked("unchecked", why);
        return;
    };
    let answer = match live::ask(&exe, env) {
        Ok(answer) => answer,
        Err(why) => {
            let why = format!("codex: could not ask {exe} whether it runs the hooks: {why}");
            report.unchecked("unchecked", why);
            return;
        }
    };
    match answer.feature {
        Ok(Some(false)) => {
            report.problem("disabled", "codex: features.hooks is off, so no hook runs");
            return;
        }
        Ok(_) => {}
        // What it says of each hook holds only if that is on.
        Err(ref why) => {
            let why = format!("codex: could not ask {exe} whether features.hooks is on: {why}");
            report.unchecked("unchecked", why);
        }
    }
    let mut unloaded = false;
    for (hit, index) in hits {
        let event = hit.hook.event;
        let Some(status) = answer.status(&hit.file, &hit.on, hit.entry, index) else {
            let why = format!("codex {event}: Codex does not load this hook, so it does not run");
            report.problem("undiscovered", why);
            unloaded = true;
            continue;
        };
        match status {
            Status::Off => {
                report.problem("disabled", format!("codex {event}: turned off in /hooks"));
            }
            Status::Trusted => {
                report.add("ok", format!("codex {event}: enabled and trusted in Codex"));
            }
            Status::Modified => {
                let why = format!(
                    "codex {event}: Codex holds a trust record for another definition, \
                     so it does not run it; {RETRUST}"
                );
                report.problem("modified", why);
            }
            Status::Untrusted => {
                let why =
                    format!("codex {event}: not trusted, so Codex does not run it; {RETRUST}");
                report.problem("untrusted", why);
            }
            Status::Unknown { enabled, trust } => {
                let why = format!(
                    "codex {event}: Codex lists it with enabled {enabled} and trustStatus {trust}, \
                     which {NAME} does not know"
                );
                report.unchecked("unchecked", why);
            }
        }
    }
    if unloaded {
        for warning in answer.warnings {
            report.add("note", format!("codex: Codex warns: {warning}"));
        }
    }
}

/// Codex runs hook commands through the user's shell with `-c`, and anything
/// its startup prints joins the hook's output. `$SHELL` stands in for it.
fn check_shell(env: Env, report: &mut Report) {
    let Some(shell) = var(env, "SHELL").filter(|shell| !shell.is_empty()) else {
        let note = "SHELL is not set; what the shell of Codex's hooks prints is not checked";
        report.add("note", note);
        return;
    };
    let options = Options {
        env: Some(env),
        timeout: Some(SHELL_TIMEOUT),
        ..Options::default()
    };
    let argv = [shell, OsStr::new("-c"), OsStr::new("true")];
    let ran = proc::run(&Deadline::unarmed(), &argv, options);
    let run = format!("{} -c true", shell.to_string_lossy());
    let start = |data: &[u8]| String::from_utf8_lossy(&data[..data.len().min(200)]).into_owned();
    match ran {
        Err(why) => report.unchecked("shell", format!("{run}: {why}")),
        Ok(output) if !output.stdout.is_empty() => {
            let shown = start(&output.stdout);
            let why = format!(
                "{run} printed '{shown}'; Codex runs hooks this way if it uses this shell, \
                 and the text turns their JSON into plain context"
            );
            report.problem("shell", why);
        }
        Ok(output) if output.code != 0 => {
            let stderr = start(&output.stderr);
            let why = match stderr.trim() {
                "" => String::new(),
                stderr => format!(": {stderr}"),
            };
            let why = format!(
                "{run} exited {}{why}; Codex runs hooks this way if it uses this shell",
                output.code
            );
            report.problem("shell", why);
        }
        Ok(_) => report.add("ok", format!("{run} prints nothing")),
    }
}

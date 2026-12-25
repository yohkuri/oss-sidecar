//! Whether Git runs the guard, from hooks in its config registered as
//! `setup git` prints them.

use std::collections::HashMap;

use super::note_others;
use crate::NAME;
use crate::base::posix_path::isabs;
use crate::base::which::executable_file;
use crate::git::{self, Git};
use crate::prelude::{self, GUARD_EVENTS};
use crate::report::Report;

/// A hook in Git's config that runs the guard.
struct Hook {
    /// Its key there, without what is set of it.
    key: String,
    /// The executable it runs.
    exe: String,
    command: String,
    off: Option<Off>,
}

/// Why Git runs no hook that it lists.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Off {
    /// `hook.<name>.enabled` is false.
    Hook,
    /// `hook.<event>.enabled` is false, which turns off every hook of the
    /// event, since Git 2.55.
    Event,
}

/// Checks the hooks that Git runs in `cwd`: in a repository, those from its
/// own config too. `home` is the user's home directory.
///
/// What only the environment sets does not show, since `git` runs without
/// the variables that hold it.
pub fn check(git: &Git, cwd: &str, home: &str, report: &mut Report) {
    let found = match registered(git, cwd, home) {
        Ok(found) => found,
        Err(why) => {
            let why = format!("git: whether it runs the guard is unknown; {why}");
            return report.unchecked("unchecked", why);
        }
    };
    if found.iter().all(|(_, hooks)| hooks.is_empty()) {
        let why =
            format!("git: no hook in the config runs the guard; {NAME} setup git prints them");
        return report.problem("unregistered", why);
    }
    let keys = |hooks: &[Hook]| {
        let keys: Vec<&str> = hooks.iter().map(|hook| hook.key.as_str()).collect();
        keys.join(", ")
    };
    let mut exes = Vec::new();
    for (event, hooks) in found {
        let (disabled, running): (Vec<_>, Vec<_>) =
            hooks.into_iter().partition(|hook| hook.off.is_some());
        match (&running[..], &disabled[..]) {
            ([], []) => {
                let why = format!(
                    "git {event}: no hook in the config runs the guard; {NAME} setup git prints it"
                );
                report.problem("unregistered", why);
            }
            ([], [hook, ..]) if hook.off == Some(Off::Event) => {
                let why = format!(
                    "git {event}: hook.{event}.enabled is false, so Git runs no hook there, and \
                     the guard neither"
                );
                report.problem("disabled", why);
            }
            ([], disabled) => {
                let keys = keys(disabled);
                let why = format!("git {event}: disabled, so the guard does not run: {keys}");
                report.problem("disabled", why);
            }
            ([_], _) => {}
            (running, _) => {
                let (times, keys) = (running.len(), keys(running));
                let why = format!("git {event}: the guard is registered {times} times: {keys}");
                report.problem("duplicate", why);
            }
        }
        for hook in &running {
            if check_hook(event, hook, home, report) {
                exes.push(hook.exe.clone());
            }
        }
    }
    note_others("git", exes, report);
}

/// Compares `hook`, which Git runs for `event`, with what `setup git`
/// prints, and returns whether it is that.
fn check_hook(event: &str, hook: &Hook, home: &str, report: &mut Report) -> bool {
    let Hook {
        key, exe, command, ..
    } = hook;
    let printed = |exe: &String| *command == prelude::git_guard(event, exe);
    if isabs(exe) && !executable_file(exe) {
        let why = format!(
            "git {event}: {exe}, which {key} runs, is not an executable file; a hook that {NAME} \
             setup git printed then stops Git in each clone that the guard checks"
        );
        report.problem("missing", why);
    } else if isabs(exe) && prelude::words(exe, home).iter().any(printed) {
        report.add("ok", format!("git {event}"));
        return true;
    } else {
        let why =
            format!("git {event}: {key} differs from what {NAME} setup git prints now; replace it");
        report.problem("outdated", why);
    }
    false
}

/// The hooks that run the guard in `cwd`, of each event.
fn registered(
    git: &Git,
    cwd: &str,
    home: &str,
) -> Result<Vec<(&'static str, Vec<Hook>)>, git::Error> {
    let commands = commands(git, cwd)?;
    let hooks = |event| Ok((event, hooks(git, cwd, home, event, &commands)?));
    GUARD_EVENTS.into_iter().map(hooks).collect()
}

/// The command of each hook in the config that Git reads in `cwd`, by the
/// hook's name.
fn commands(git: &Git, cwd: &str) -> Result<HashMap<String, String>, git::Error> {
    let args = ["config", "-z", "--get-regexp", r"^hook\..*\.command$"];
    let entries = git.ask_text(&args, cwd)?.unwrap_or_default();
    // Git runs the last command given.
    let named = entries.split('\0').filter_map(|entry| {
        let (key, command) = entry.split_once('\n')?;
        let name = key.strip_prefix("hook.")?.strip_suffix(".command")?;
        Some((name.to_owned(), command.to_owned()))
    });
    Ok(named.collect())
}

/// The hooks among `commands` that Git has for `event` in `cwd` and that run
/// the guard. A script in the hook directory, which Git lists too, has no
/// command.
fn hooks(
    git: &Git,
    cwd: &str,
    home: &str,
    event: &str,
    commands: &HashMap<String, String>,
) -> Result<Vec<Hook>, git::Error> {
    let listed = git.ask_text(&["hook", "list", "-z", event], cwd)?;
    let listed = listed.unwrap_or_default();
    let ours = listed.split('\0').filter_map(|listed| {
        let marks = [("event-disabled\t", Off::Event), ("disabled\t", Off::Hook)];
        let marked = marks
            .into_iter()
            .find_map(|(mark, off)| Some((listed.strip_prefix(mark)?, Some(off))));
        let (name, off) = marked.unwrap_or((listed, None));
        let command = commands.get(name)?;
        Some(Hook {
            key: format!("hook.{name}"),
            exe: prelude::git_guard_exe(command, home)?,
            command: command.clone(),
            off,
        })
    });
    Ok(ours.collect())
}

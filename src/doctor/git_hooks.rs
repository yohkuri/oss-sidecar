//! Whether Git runs the guard, from hooks in its config registered as
//! `setup git` prints them.

use std::collections::HashMap;

use crate::NAME;
use crate::base::posix_path::isabs;
use crate::git::{self, Git};
use crate::modules::guard::EVENTS;
use crate::prelude;
use crate::report::Report;

/// A hook in Git's config that runs the guard.
struct Hook {
    /// Its key there, without what is set of it.
    key: String,
    /// The executable it runs.
    exe: String,
    command: String,
    disabled: bool,
}

/// Checks the hooks that Git runs in `cwd`: in a repository, those from its
/// own config too. `home` is the user's home directory. An error is that
/// Git could not tell, before anything went to `report`.
///
/// What only the environment sets does not show, since `git` runs without
/// the variables that hold it.
pub fn check(git: &Git, cwd: &str, home: &str, report: &mut Report) -> Result<(), git::Error> {
    let commands = commands(git, cwd)?;
    let mut found = Vec::new();
    for event in EVENTS {
        found.push((event, hooks(git, cwd, home, event, &commands)?));
    }
    let prints = format!("{NAME} setup git prints");
    if found.iter().all(|(_, hooks)| hooks.is_empty()) {
        let why = format!("git: no hook in the config runs the guard; {prints} them");
        report.problem("unregistered", why);
        return Ok(());
    }
    for (event, hooks) in found {
        let (disabled, running): (Vec<_>, Vec<_>) =
            hooks.into_iter().partition(|hook| hook.disabled);
        let keys = |hooks: &[Hook]| {
            let keys: Vec<&str> = hooks.iter().map(|hook| hook.key.as_str()).collect();
            keys.join(", ")
        };
        match running.len() {
            0 if disabled.is_empty() => {
                let why = format!("git {event}: no hook in the config runs the guard; {prints} it");
                report.problem("unregistered", why);
            }
            0 => {
                let keys = keys(&disabled);
                let why = format!("git {event}: disabled, so the guard does not run: {keys}");
                report.problem("disabled", why);
            }
            1 => {}
            times => {
                let keys = keys(&running);
                let why = format!("git {event}: the guard runs {times} times: {keys}");
                report.problem("duplicate", why);
            }
        }
        for Hook {
            key, exe, command, ..
        } in running
        {
            if isabs(&exe) && !prelude::executable_file(&exe) {
                let why = format!(
                    "git {event}: {exe} is not an executable file, so {key} stops every Git \
                     command it runs for in a clone the guard checks"
                );
                report.problem("missing", why);
            } else if !isabs(&exe)
                || command != prelude::git_guard(event, &prelude::word(&exe, home))
            {
                let why = format!("git {event}: {key} differs from what {prints} now; replace it");
                report.problem("outdated", why);
            } else {
                report.add("ok", format!("git {event}"));
            }
        }
    }
    Ok(())
}

/// The command of each hook in the config that Git reads in `cwd`, by the
/// hook's name.
fn commands(git: &Git, cwd: &str) -> Result<HashMap<String, String>, git::Error> {
    let args = ["config", "-z", "--get-regexp", r"^hook\..*\.command$"];
    let Some(output) = git.ask(&args, cwd)? else {
        return Ok(HashMap::new());
    };
    // Git runs the last command given.
    let entries = git::decode(&output.stdout)?.split('\0');
    let named = entries.filter_map(|entry| {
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
    let Some(output) = git.ask(&["hook", "list", "-z", event], cwd)? else {
        return Ok(Vec::new());
    };
    let listed = git::decode(&output.stdout)?.split('\0');
    let ours = listed.filter_map(|listed| {
        let disabled = listed.strip_prefix("disabled\t");
        let name = disabled.unwrap_or(listed);
        let command = commands.get(name)?;
        Some(Hook {
            key: format!("hook.{name}"),
            exe: prelude::git_guard_exe(command, event, home)?,
            command: command.clone(),
            disabled: disabled.is_some(),
        })
    });
    Ok(ours.collect())
}

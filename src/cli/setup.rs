//! `setup`: the hooks object to merge into an agent's user configuration,
//! or the Git config that registers the guard. The tool never writes
//! either itself (I5).

use std::env;
use std::error::Error;
use std::ffi::OsStr;

use super::{Printed, Target};
use crate::agents::{self, Agent};
use crate::base::json::{self, Dumps};
use crate::base::posix_path;
use crate::base::which::which;
use crate::git::Git;
use crate::modules::guard;
use crate::prelude;
use crate::rt::Deadline;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub(super) fn run(target: Target, exe: Option<&str>) -> Result<Printed> {
    let home = env::var_os("HOME");
    let path = env::var_os("PATH");
    let found = |exe| -> Result<String> {
        let exe = executable(exe, home.as_deref(), path.as_deref())?;
        // The home the snippet writes as $HOME: the shell's, not the one a
        // `~` in --exe named.
        let home = posix_path::expanduser("~", home.as_deref())?;
        Ok(prelude::word(&exe, &home))
    };
    let agent = match target {
        Target::Claude => Agent::Claude,
        Target::Codex => Agent::Codex,
        Target::Antigravity => Agent::Antigravity,
        Target::Git => {
            // Before the executable, as in Python: a Git that cannot answer
            // is reported first.
            let env: Vec<_> = env::vars_os().collect();
            let (major, minor, _) = Git::new(&Deadline::unarmed(), &env).version()?;
            let old = (major, minor) < guard::CONFIG_HOOKS;
            let exe = found(exe)?;
            return Ok(Printed {
                stdout: git_config(&exe, old) + "\n",
                stderr: if old { old_git(&exe) } else { String::new() },
            });
        }
    };
    let exe = found(exe)?;
    Ok(Printed {
        stdout: snippet(agent, &exe) + "\n",
        stderr: String::new(),
    })
}

/// The absolute path of the executable the registered hooks run: `exe`,
/// with a `~` at its start expanded, when it has a slash, and else the
/// program of that name, or `oss-sidecar`, found on `path` (PATH when
/// None). Made absolute without reading symlinks.
fn executable(exe: Option<&str>, home: Option<&OsStr>, path: Option<&OsStr>) -> Result<String> {
    let name = exe.unwrap_or(crate::NAME);
    let found = match exe {
        Some(exe) if exe.contains('/') => posix_path::expanduser(exe, home)?,
        _ => which(name, path)
            .ok_or_else(|| format!("{name} is not on PATH; pass --exe with its path"))?,
    };
    let exe = posix_path::abspath(&found)?;
    // The registered command exits 0 when the executable is missing, so a
    // wrong path would fail unnoticed.
    if !prelude::executable_file(&exe) {
        return Err(format!("{exe} is not an executable file").into());
    }
    Ok(exe)
}

/// The JSON for `agent`, as Python's `json.dumps(..., indent=2)` writes it,
/// with `exe` the executable as `prelude::word` writes it.
pub fn snippet(agent: Agent, exe: &str) -> String {
    let snippet = agent.snippet(|event| {
        serde_json::json!({
            "type": "command",
            "command": prelude::agent(agent, event, exe),
            "timeout": agents::timeout(event),
        })
    });
    let options = Dumps {
        pretty: true,
        ..Dumps::DEFAULT
    };
    json::dumps(&snippet, options)
}

/// `value` quoted for a Git config file, where `;` and `#` would start a
/// comment, with the escapes Git reads back.
fn config_value(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\t', "\\t");
    format!("\"{escaped}\"")
}

/// The lines to add to the global Git config (`git config --global
/// --edit`), or with `scripts`, for a Git older than 2.54, one hook script
/// per event instead. Git appends `"$@"` to a config-based command; a
/// script passes its own arguments on the same way.
pub fn git_config(exe: &str, scripts: bool) -> String {
    if scripts {
        let scripts: Vec<_> = guard::EVENTS
            .iter()
            .map(|event| format!("# {event}\n{}", prelude::git_guard_script(event, exe)))
            .collect();
        return scripts.join("\n\n");
    }
    let mut lines = Vec::new();
    for event in guard::EVENTS {
        lines.push(format!("[hook \"{}{event}\"]", guard::HOOK_PREFIX));
        lines.push(format!("\tevent = {event}"));
        let command = prelude::git_guard(event, exe);
        lines.push(format!("\tcommand = {}", config_value(&command)));
    }
    lines.join("\n")
}

/// What `setup git` says on stderr below the scripts for a Git without
/// config-based hooks: how to place them.
pub fn old_git(exe: &str) -> String {
    let (major, minor) = guard::CONFIG_HOOKS;
    format!(
        "{} setup: this Git is older than {major}.{minor} and runs no hooks from the config. \
         Put each command above in the hook of that name in your global core.hooksPath, as the \
         whole script after #!/bin/sh. Where pre-commit, pre-merge-commit or commit-msg is \
         already there, rename it and run it first from the new script, keeping its failure: a \
         line such as `\"$(dirname \"$0\")\"/commit-msg.orig \"$@\" || exit $?` before the \
         command. Not so for pre-push: the hook already there would use up the refs on standard \
         input and leave the guard none to check. Rename it to pre-push.orig and use the script \
         below after #!/bin/sh instead, which gives both hooks the same standard input. A global \
         core.hooksPath replaces each repository's .git/hooks, and a repository's own \
         core.hooksPath replaces it.\n\n{}\n",
        crate::NAME,
        prelude::chained_pre_push(exe)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::testdir::{TestDir, executable as write_executable, file};

    #[test]
    fn the_executable_is_an_absolute_path_to_a_file_that_may_be_run() {
        let dir = TestDir::new();
        let bin = format!("{}/bin", dir.path());
        std::fs::create_dir(&bin).unwrap();
        let exe = format!("{bin}/oss-sidecar");
        write_executable(&exe, "#!/bin/sh\n", 0o755);
        file(&format!("{bin}/plain"), 0o644);
        let path = Some(OsStr::new(&bin));
        let home = Some(OsStr::new(dir.path()));
        let found = |exe: Option<&str>| executable(exe, home, path).map_err(|e| e.to_string());
        assert_eq!(found(None), Ok(exe.clone()));
        assert_eq!(found(Some("oss-sidecar")), Ok(exe.clone()));
        assert_eq!(found(Some("~/bin/oss-sidecar")), Ok(exe.clone()));
        assert_eq!(
            found(Some(&format!("{bin}/../bin//oss-sidecar"))),
            Ok(exe.clone())
        );
        assert_eq!(
            found(Some("plain")),
            Err("plain is not on PATH; pass --exe with its path".into())
        );
        assert_eq!(
            found(Some("~/bin/plain")),
            Err(format!("{bin}/plain is not an executable file"))
        );
        assert_eq!(
            found(Some(&bin)),
            Err(format!("{bin} is not an executable file"))
        );
        let nowhere = executable(None, home, Some(OsStr::new(""))).unwrap_err();
        assert_eq!(
            nowhere.to_string(),
            "oss-sidecar is not on PATH; pass --exe with its path"
        );
    }

    #[test]
    fn config_values_escape_what_git_reads_back() {
        assert_eq!(config_value("a;b # c"), "\"a;b # c\"");
        assert_eq!(config_value("\\\"\n\t"), r#""\\\"\n\t""#);
    }

    #[test]
    fn git_reads_the_config_back_as_the_guards_commands() {
        let fx = crate::git::fixture::Fixture::new();
        let exe = prelude::word("/opt/side\ncar \\ \"x\"\t;#", "");
        let file = format!("{}/snippet", fx.path());
        std::fs::write(&file, git_config(&exe, false) + "\n").unwrap();
        for event in guard::EVENTS {
            let name = format!("hook.{}{event}", guard::HOOK_PREFIX);
            let get = |key: &str| {
                let args = ["config", "--file", &file, "--get", &format!("{name}.{key}")];
                fx.git()
                    .out(&args, fx.path(), crate::git::Call::CHECKED)
                    .unwrap()
            };
            assert_eq!(get("event"), event);
            assert_eq!(get("command"), prelude::git_guard(event, &exe));
        }
    }

    #[test]
    fn an_old_git_gets_scripts_and_where_to_put_them() {
        let scripts = git_config("/x", true);
        assert!(scripts.starts_with("# pre-commit\noss_sidecar_guard() {"));
        assert_eq!(scripts.matches("\n\n# ").count(), 3);
        let note = old_git("/x");
        assert!(note.starts_with("oss-sidecar setup: this Git is older than 2.54 "));
        assert!(note.ends_with(&format!("\n\n{}\n", prelude::chained_pre_push("/x"))));
    }
}

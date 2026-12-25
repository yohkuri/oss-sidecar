//! `setup`: the hooks object to merge into an agent's user configuration,
//! or the Git config that registers the guard. The tool never writes
//! either itself (I5).

use std::env;
use std::ffi::OsStr;

use super::{Printed, Result, Target};
use crate::agents::Agent;
use crate::base::posix_path;
use crate::base::which::{executable_file, which};
use crate::git::Git;
use crate::prelude;
use crate::rt::Deadline;

pub(super) fn run(target: Target, exe: Option<&str>) -> Result<Printed> {
    if target == Target::Git {
        // An older Git would pass over the config without a word.
        let env: Vec<_> = env::vars_os().collect();
        Git::new(&Deadline::unarmed(), &env).require()?;
    }
    let home = env::var_os("HOME");
    let exe = executable(exe, home.as_deref(), None)?;
    // The snippet writes $HOME for the shell's own, not for the home that a
    // `~` in --exe takes where HOME is empty or unset.
    let home = home.as_deref().and_then(OsStr::to_str).unwrap_or_default();
    let exe = prelude::word(&exe, home);
    let snippet = match target {
        Target::Agent(agent) => snippet(agent, &exe),
        Target::Git => git_config(&exe),
    };
    Ok(Printed {
        stdout: snippet + "\n",
        ..Printed::default()
    })
}

/// The absolute path of the executable the registered hooks run: `exe`,
/// with a `~` at its start expanded, when it has a slash, and else the
/// program of that name, or `oss-sidecar`, found on `path` (PATH when
/// None). Made absolute without reading symlinks.
fn executable(exe: Option<&str>, home: Option<&OsStr>, path: Option<&OsStr>) -> Result<String> {
    let name = exe.unwrap_or(crate::NAME);
    let found = if name.contains('/') {
        posix_path::expanduser(name, home)?
    } else {
        which(name, path)
            .ok_or_else(|| format!("'{name}' is not on PATH; pass --exe with its path"))?
    };
    let exe = posix_path::abspath(&found)?;
    // The registered command exits 0 when the executable is missing, so a
    // wrong path would fail unnoticed.
    if !executable_file(&exe) {
        return Err(format!("{exe} is not an executable file").into());
    }
    Ok(exe)
}

/// The JSON for `agent`, with `exe` the executable as `prelude::word` writes
/// it.
pub fn snippet(agent: Agent, exe: &str) -> String {
    let snippet = agent.snippet(|event| prelude::handler(agent, event, exe));
    format!("{snippet:#}")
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
/// --edit`). Git appends `"$@"` to each command.
pub fn git_config(exe: &str) -> String {
    let mut lines = Vec::new();
    for event in prelude::GUARD_EVENTS {
        lines.push(format!("[hook \"{}{event}\"]", prelude::GUARD_HOOK_PREFIX));
        lines.push(format!("\tevent = {event}"));
        let command = prelude::git_guard(event, exe);
        lines.push(format!("\tcommand = {}", config_value(&command)));
    }
    lines.join("\n")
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
            Err("'plain' is not on PATH; pass --exe with its path".into())
        );
        assert_eq!(
            found(Some("")),
            Err("'' is not on PATH; pass --exe with its path".into())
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
            "'oss-sidecar' is not on PATH; pass --exe with its path"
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
        std::fs::write(&file, git_config(&exe) + "\n").unwrap();
        for event in prelude::GUARD_EVENTS {
            let name = format!("hook.{}{event}", prelude::GUARD_HOOK_PREFIX);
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
}

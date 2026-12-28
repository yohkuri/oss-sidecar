//! AfterWrite: runs the `after-write` that the sidecar brings, as the user
//! approved it, for each file that a tool call wrote.
//!
//! The script gets the file's content on its stdin and prints what the file
//! should hold. It never writes the file itself: what it printed takes the
//! file's place only if the file still holds what the script got. A script
//! that fails, or prints nothing, leaves the file as it is and nothing is
//! said, since a file that is half written fails to format again and again;
//! one that could not run, or ran out of time, is logged for `doctor`. See
//! "Project hooks" in docs/design.md.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::time::Duration;

use serde_json::{Map, Value};

use super::translations::time_for;
use super::workspace::{Found, find_link, home, verify};
use super::{Call, Result, log};
use crate::approval::{self, AFTER_WRITE, OWN};
use crate::base::env::var;
use crate::base::posix_path::{dirname, join, realpath};
use crate::fsx::{Dir, Edit, FileType, edit_file, path_kind};
use crate::git::{Git, environment_fetching};
use crate::rt::proc::Output;
use crate::rt::script::{self, Script, Streams};

/// Turns the project's hooks off for a session that is started with it as
/// `off`, such as one that only reviews.
const SWITCH: &str = "OSS_SIDECAR_PROJECT_HOOKS";
/// Tells the script which agent the call is from.
const AGENT: &str = "OSS_SIDECAR_AGENT";
/// The time that the scripts leave the call to stop one and to log it.
const RESERVE: Duration = Duration::from_secs(5);
const OUT_OF_TIME: &str = "ran out of time";

/// Formats each file that the tool call in `payload` wrote, in the worktree
/// that the file is in, wherever the session is.
pub(super) fn after_write(
    call: &mut Call,
    payload: &Map<String, Value>,
    git: &Git,
    env: &[(OsString, OsString)],
    cwd: &str,
) -> Result<()> {
    if var(env, SWITCH).is_some_and(|switch| switch == "off") {
        return Ok(());
    }
    let agent = call.agent;
    let candidates = agent.workspaces(payload, env, cwd);
    let base = candidates.first().map_or(cwd, String::as_str);
    let files = written_files(&agent.written(payload), base);
    // The script gets the user's own environment, without what the tool sets
    // for its own Git commands.
    let mut env_for_script = environment_fetching();
    env_for_script.push((AGENT.into(), agent.name().into()));
    let mut formatters: Vec<(String, Option<Formatter>)> = Vec::new();
    for file in &files {
        let Some(found) = find_link(git, &[dirname(file).to_owned()])? else {
            continue;
        };
        let known = formatters.iter().position(|(top, _)| *top == found.top);
        let index = match known {
            Some(index) => index,
            None => {
                let formatter = formatter(call, git, env, &found, &env_for_script)?;
                formatters.push((found.top, formatter));
                formatters.len() - 1
            }
        };
        let Some(formatter) = &formatters[index].1 else {
            continue;
        };
        if let Err(why) = formatter.format(git, file) {
            let why = format!("{AFTER_WRITE} for {file}: {why}");
            let _ = log(git, &formatter.store, agent, &call.event, &why);
            if time_for(git, Duration::MAX, RESERVE).is_none() {
                break;
            }
        }
    }
    Ok(())
}

/// The real paths of the regular files among `written`, once each; a
/// relative one is from `base`. A tool call also names what it deleted or
/// moved away.
fn written_files(written: &[&str], base: &str) -> Vec<String> {
    let mut found = Vec::new();
    for path in written {
        if let Ok(real) = realpath(&join(base, path))
            && matches!(path_kind(&real), Ok(Some(FileType::RegularFile)))
            && !found.contains(&real)
        {
            found.push(real);
        }
    }
    found
}

/// The approved `after-write` of a worktree.
struct Formatter<'e> {
    program: String,
    /// The worktree's root, where it runs.
    top: String,
    /// Where the files for its streams are made.
    own: Dir,
    /// The sidecar, where failures are logged.
    store: String,
    env: &'e [(OsString, OsString)],
}

/// The formatter of the worktree `found`: None without an approved one, when
/// the sidecar no longer has one or needs a newer tool, and when the link
/// does not check out, which a notice then tells.
fn formatter<'e>(
    call: &mut Call,
    git: &Git,
    env: &[(OsString, OsString)],
    found: &Found,
    env_for_script: &'e [(OsString, OsString)],
) -> Result<Option<Formatter<'e>>> {
    // First, since most calls end here.
    let Some(program) = approval::runnable(&found.common_dir, AFTER_WRITE) else {
        return Ok(None);
    };
    call.linked = true;
    call.publish();
    let Some(linked) = verify(call, git, &home(env)?, found)? else {
        return Ok(None);
    };
    let target = linked.target;
    if target.manifest.newer() || !approval::still_offered(&target.store, AFTER_WRITE) {
        return Ok(None);
    }
    Ok(Some(Formatter {
        program,
        top: found.top.clone(),
        own: Dir::open_under(&found.common_dir, &[OWN], None)?,
        store: target.store,
        env: env_for_script,
    }))
}

impl Formatter<'_> {
    /// Puts what the script makes of `file` in its place. An error is why
    /// the script could not do its work, not that it failed.
    fn format(&self, git: &Git, file: &str) -> std::result::Result<(), String> {
        let edited = edit_file(file, |content| {
            let Some(content) = content else {
                return (Edit::Keep, Ok(()));
            };
            match self.run(git, file, content) {
                Ok(Some(new)) if new != content => (Edit::Write(new), Ok(())),
                Ok(_) => (Edit::Keep, Ok(())),
                Err(why) => (Edit::Keep, Err(why)),
            }
        });
        edited.map_err(|e| e.to_string())?
    }

    /// What the script prints for `file`, which holds `content`; None when
    /// it failed or printed nothing.
    fn run(
        &self,
        git: &Git,
        file: &str,
        content: &[u8],
    ) -> std::result::Result<Option<Vec<u8>>, String> {
        let limit = time_for(git, Duration::MAX, RESERVE).ok_or(OUT_OF_TIME)?;
        let output = self
            .captured(file, content, limit)
            .map_err(|e| format!("could not run: {e}"))?
            .ok_or(OUT_OF_TIME)?;
        match output.code {
            0 => Ok(Some(output.stdout).filter(|new| !new.is_empty())),
            // As a shell has it, what the script names cannot be run.
            code @ (126 | 127) => {
                let said = String::from_utf8_lossy(&output.stderr);
                let said = said.lines().rfind(|line| !line.trim().is_empty());
                let said = said.map_or_else(String::new, |said| format!(": {said}"));
                Err(format!("exited with {code}{said}"))
            }
            _ => Ok(None),
        }
    }

    /// What the script leaves, given `content` on its stdin; None when it
    /// took longer than `limit`.
    fn captured(&self, file: &str, content: &[u8], limit: Duration) -> io::Result<Option<Output>> {
        let mut stdin = self.own.unnamed()?;
        stdin.write_all(content)?;
        stdin.rewind()?;
        let (stdout, stderr) = (self.own.unnamed()?, self.own.unnamed()?);
        let script = Script {
            program: &self.program,
            args: &[file],
            cwd: &self.top,
            env: self.env,
        };
        let streams = Streams {
            stdin,
            stdout: stdout.try_clone()?,
            stderr: stderr.try_clone()?,
        };
        let Some(code) = script::run(script, streams, limit)? else {
            return Ok(None);
        };
        let read = |mut file: File| {
            let mut data = Vec::new();
            file.rewind()?;
            file.read_to_end(&mut data)?;
            io::Result::Ok(data)
        };
        Ok(Some(Output {
            code,
            stdout: read(stdout)?,
            stderr: read(stderr)?,
        }))
    }
}

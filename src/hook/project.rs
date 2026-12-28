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

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Seek, Write};

use serde_json::{Map, Value};

use super::workspace::{Found, find_link, home, verify, written_files};
use super::{Call, Result, log};
use crate::approval::{self, AFTER_WRITE, OWN};
use crate::base::env::var;
use crate::base::posix_path::{basename, dirname, join};
use crate::connection::{codex, settings};
use crate::fsx::{Component, Dir, Edit, FileType, path_kind};
use crate::git::{Git, environment_fetching};
use crate::rt::script::{self, Script};

/// Turns the project's hooks off for a session that is started with it as
/// `off`, such as one that only reviews.
const SWITCH: &str = "OSS_SIDECAR_PROJECT_HOOKS";
/// Tells the script which agent the call is from.
const AGENT: &str = "OSS_SIDECAR_AGENT";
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
    // A tool call also names what it deleted or moved away.
    let regular = |path: &str| matches!(path_kind(path), Ok(Some(FileType::RegularFile)));
    let files = written_files(&agent.written(payload), &candidates, cwd, regular);
    let mut formatters = BTreeMap::new();
    let mut failed = None;
    for file in &files {
        let formatter = match find(call, git, env, &mut formatters, file) {
            Ok(Some(formatter)) => formatter,
            Ok(None) => continue,
            // The others are formatted all the same.
            Err(e) => {
                failed.get_or_insert(e);
                continue;
            }
        };
        if let Err(why) = formatter.format(git, file) {
            let why = format!("{AFTER_WRITE} for {file}: {why}");
            let _ = log(git, &formatter.store, agent, &call.event, &why);
            if script::out_of_time(git.deadline()) {
                break;
            }
        }
    }
    // Not logged: the files may be of several sidecars.
    failed.map_or(Ok(()), Err)
}

/// The formatter for `file`, out of those `known` by the root of their
/// worktree, which it joins there. None when nothing is to be run for the
/// file.
fn find<'f>(
    call: &mut Call,
    git: &Git,
    env: &[(OsString, OsString)],
    known: &'f mut BTreeMap<String, Option<Formatter>>,
    file: &str,
) -> Result<Option<&'f Formatter>> {
    let Some(found) = find_link(git, &[dirname(file).to_owned()])? else {
        return Ok(None);
    };
    // The tool keeps a digest of the one, and Claude Code saves the other
    // whenever it likes. By name alone, since a save makes another file of
    // it, and in any case, which the file system may ignore.
    let theirs = [codex::CONFIG_PATH, settings::PATH].map(|path| join(&found.top, path));
    if theirs.iter().any(|path| path.eq_ignore_ascii_case(file)) {
        return Ok(None);
    }
    let formatter = match known.entry(found.top.clone()) {
        Entry::Occupied(known) => known.into_mut(),
        Entry::Vacant(new) => new.insert(formatter(call, git, env, &found)?),
    };
    Ok(formatter.as_ref())
}

/// The approved `after-write` of a worktree.
struct Formatter {
    program: String,
    /// The worktree's root, where it runs.
    top: String,
    /// The common Git directory, in whose [`OWN`] the files for its streams
    /// and its result are made.
    common_dir: String,
    /// The sidecar, where failures are logged.
    store: String,
    /// The script's environment.
    env: Vec<(OsString, OsString)>,
}

/// The formatter of the worktree `found`: None without an approved one, when
/// the sidecar needs a newer tool, and when the link does not check out,
/// which a notice then tells.
fn formatter(
    call: &mut Call,
    git: &Git,
    env: &[(OsString, OsString)],
    found: &Found,
) -> Result<Option<Formatter>> {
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
    if target.manifest.newer() {
        return Ok(None);
    }
    // The user's own, without what the tool sets for its own Git commands.
    let mut env = environment_fetching();
    env.push((AGENT.into(), call.agent.name().into()));
    Ok(Some(Formatter {
        program,
        top: found.top.clone(),
        common_dir: found.common_dir.clone(),
        store: target.store,
        env,
    }))
}

impl Formatter {
    /// Puts what the script makes of `file` in its place. An error is why
    /// the script could not do its work, not that it failed.
    fn format(&self, git: &Git, file: &str) -> std::result::Result<(), String> {
        let failed = |e: io::Error| e.to_string();
        let own = Dir::open_under(&self.common_dir, &[OWN], None).map_err(failed)?;
        // It was a real path: a symlink on the way took the place of a
        // directory since, and is not followed.
        let parent = dirname(file);
        // Git may write the root in another case than the file has it.
        let below = parent.strip_prefix(&self.top);
        let (root, below) = below.map_or(("/", parent), |below| (&self.top, below));
        let parents = below.split('/').filter(|name| !name.is_empty());
        let parents: Vec<Component> = parents.map(Component::of).collect();
        let dir = Dir::open_under(root, &parents, None).map_err(failed)?;
        let change = |content: Option<&[u8]>| {
            let Some(content) = content else {
                return (Edit::Keep, Ok(()));
            };
            match self.run(git, &own, file, content) {
                Ok(edit) => (edit, Ok(())),
                Err(why) => (Edit::Keep, Err(why)),
            }
        };
        dir.edit_from(&own, Component::of(basename(file)), change)
            .map_err(failed)?
    }

    /// What the script makes of `file`, which holds `content`: nothing when
    /// it fails or prints nothing, or when the sidecar has none by now.
    fn run(
        &self,
        git: &Git,
        own: &Dir,
        file: &str,
        content: &[u8],
    ) -> std::result::Result<Edit, String> {
        if !approval::still_offered(&self.store, AFTER_WRITE) {
            return Ok(Edit::Keep);
        }
        let failed = |e: io::Error| format!("could not run: {e}");
        let unnamed = || own.unnamed().map_err(failed);
        let (mut stdin, stdout, stderr) = (unnamed()?, unnamed()?, unnamed()?);
        let given = stdin.write_all(content).and_then(|()| stdin.rewind());
        given.map_err(failed)?;
        let script = Script {
            program: &self.program,
            args: &[file],
            cwd: &self.top,
            env: &self.env,
            stdin: &stdin,
            stdout: &stdout,
            stderr: &stderr,
        };
        let code = script::run(git.deadline(), script).map_err(failed)?;
        match code.ok_or(OUT_OF_TIME)? {
            0 => match read(stdout).map_err(failed)? {
                new if new.is_empty() => Ok(Edit::Keep),
                new => Ok(Edit::Write(new)),
            },
            // As a shell has it, what the script names cannot be run.
            code @ (126 | 127) => {
                let said = read(stderr).map_err(failed)?;
                let said = String::from_utf8_lossy(&said);
                let said = said.lines().rfind(|line| !line.trim().is_empty());
                let said = said.map_or_else(String::new, |said| format!(": {said}"));
                Err(format!("exited with {code}{said}"))
            }
            _ => Ok(Edit::Keep),
        }
    }
}

/// All that `file` holds, from its start.
fn read(mut file: File) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    file.rewind()?;
    file.read_to_end(&mut data)?;
    Ok(data)
}

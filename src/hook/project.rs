//! The scripts that the sidecar brings, as the user approved them: what
//! AfterWrite and BeforeStop share, and AfterWrite, which runs `after-write`
//! for each file that a tool call wrote. BeforeStop is in
//! [`super::before_stop`].
//!
//! `after-write` gets the file's content on its stdin and prints what the file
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
use crate::agents::Agent;
use crate::approval::{self, AFTER_WRITE, OWN};
use crate::base::env::var;
use crate::base::posix_path::{basename, dirname, join};
use crate::base::which::executable_file;
use crate::connection::{codex, settings};
use crate::fsx::{Component, Dir, Edit, FileType, path_kind};
use crate::git::{Git, environment_fetching};
use crate::rt::Deadline;
use crate::rt::script::{self, End, Script};

/// Turns the project's hooks off for a session that is started with it as
/// `off`, such as one that only reviews.
const SWITCH: &str = "OSS_SIDECAR_PROJECT_HOOKS";
/// Tells the script which agent the call is from.
const AGENT: &str = "OSS_SIDECAR_AGENT";

/// Whether the session was started without the project's hooks.
pub(super) fn off(env: &[(OsString, OsString)]) -> bool {
    var(env, SWITCH).is_some_and(|switch| switch == "off")
}

/// The sidecar that the link of the worktree `found` leads to, for one of its
/// scripts: None when it needs a newer tool, and when the link does not check
/// out, which a notice then tells.
pub(super) fn sidecar(
    call: &mut Call,
    git: &Git,
    env: &[(OsString, OsString)],
    found: &Found,
) -> Result<Option<String>> {
    call.linked = true;
    call.publish();
    let linked = verify(call, git, &home(env)?, found)?;
    let target = linked.map(|linked| linked.target);
    let known = target.filter(|target| !target.manifest.newer());
    Ok(known.map(|target| target.store))
}

/// An approved script, to run in a worktree.
pub(super) struct Runner {
    /// Its name.
    name: &'static str,
    /// The approved copy.
    program: String,
    /// The worktree's root, where it runs.
    pub top: String,
    /// The sidecar that it came from.
    pub store: String,
    /// The script's environment.
    env: Vec<(OsString, OsString)>,
    /// The common Git directory, in whose [`OWN`] the files for its streams
    /// and its result are made.
    common_dir: String,
}

/// The files that a script reads and writes.
pub(super) struct Streams<'s> {
    pub stdin: &'s File,
    pub stdout: &'s File,
    pub stderr: &'s File,
}

impl Runner {
    /// The approved copy of `name`, for the worktree `found` and `agent`, if
    /// there is one that runs. `store` is the sidecar.
    pub fn new(agent: Agent, found: &Found, store: String, name: &'static str) -> Option<Runner> {
        let program = approval::runnable(&found.common_dir, name)?;
        // The user's own, without what the tool sets for its own Git
        // commands.
        let mut env = environment_fetching();
        env.push((AGENT.into(), agent.name().into()));
        Some(Runner {
            name,
            program,
            top: found.top.clone(),
            store,
            env,
            common_dir: found.common_dir.clone(),
        })
    }

    /// Whether the approval still holds: the sidecar has the script, and the
    /// clone the copy.
    pub fn in_force(&self) -> bool {
        approval::still_offered(&self.store, self.name) && executable_file(&self.program)
    }

    /// What the approved copy holds.
    pub fn content(&self) -> io::Result<Vec<u8>> {
        std::fs::read(&self.program)
    }

    /// The directory for the files of its streams, and of its result.
    pub fn own(&self) -> io::Result<Dir> {
        Dir::open_under(&self.common_dir, &[OWN], None)
    }

    pub fn run(&self, deadline: &Deadline, args: &[&str], streams: Streams) -> io::Result<End> {
        let script = Script {
            program: &self.program,
            args,
            cwd: &self.top,
            env: &self.env,
            stdin: streams.stdin,
            stdout: streams.stdout,
            stderr: streams.stderr,
        };
        script::run(deadline, script)
    }
}

/// Formats each file that the tool call in `payload` wrote, in the worktree
/// that the file is in, wherever the session is.
pub(super) fn after_write(
    call: &mut Call,
    payload: &Map<String, Value>,
    git: &Git,
    env: &[(OsString, OsString)],
    cwd: &str,
) -> Result<()> {
    if off(env) {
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
        if let Err(why) = format(formatter, git, file) {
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
    known: &'f mut BTreeMap<String, Option<Runner>>,
    file: &str,
) -> Result<Option<&'f Runner>> {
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

/// The approved `after-write` of the worktree `found`, if any is to run.
fn formatter(
    call: &mut Call,
    git: &Git,
    env: &[(OsString, OsString)],
    found: &Found,
) -> Result<Option<Runner>> {
    // First, since most calls end here.
    if approval::runnable(&found.common_dir, AFTER_WRITE).is_none() {
        return Ok(None);
    }
    let Some(store) = sidecar(call, git, env, found)? else {
        return Ok(None);
    };
    Ok(Runner::new(call.agent, found, store, AFTER_WRITE))
}

/// Puts what the script makes of `file` in its place. An error is why the
/// script could not do its work, not that it failed.
fn format(formatter: &Runner, git: &Git, file: &str) -> std::result::Result<(), String> {
    let failed = |e: io::Error| e.to_string();
    let own = formatter.own().map_err(failed)?;
    // It was a real path: a symlink on the way took the place of a directory
    // since, and is not followed.
    let parent = dirname(file);
    // Git may write the root in another case than the file has it.
    let below = parent.strip_prefix(&formatter.top);
    let (root, below) = below.map_or(("/", parent), |below| (&formatter.top, below));
    let parents = below.split('/').filter(|name| !name.is_empty());
    let parents: Vec<Component> = parents.map(Component::of).collect();
    let dir = Dir::open_under(root, &parents, None).map_err(failed)?;
    let change = |content: Option<&[u8]>| {
        let Some(content) = content else {
            return (Edit::Keep, Ok(()));
        };
        match formatted(formatter, &own, git, file, content) {
            Ok(edit) => (edit, Ok(())),
            Err(why) => (Edit::Keep, Err(why)),
        }
    };
    dir.edit_from(&own, Component::of(basename(file)), change)
        .map_err(failed)?
}

/// What the script makes of `file`, which holds `content`: nothing when it
/// fails or prints nothing, or when it is no longer to run.
fn formatted(
    formatter: &Runner,
    own: &Dir,
    git: &Git,
    file: &str,
    content: &[u8],
) -> std::result::Result<Edit, String> {
    if !formatter.in_force() {
        return Ok(Edit::Keep);
    }
    let failed = |e: io::Error| format!("could not run: {e}");
    let stream = || own.unnamed().map_err(failed);
    let (mut stdin, stdout, stderr) = (stream()?, stream()?, stream()?);
    let given = stdin.write_all(content).and_then(|()| stdin.rewind());
    given.map_err(failed)?;
    let streams = Streams {
        stdin: &stdin,
        stdout: &stdout,
        stderr: &stderr,
    };
    match formatter
        .run(git.deadline(), &[file], streams)
        .map_err(failed)?
    {
        End::Exited(0) => match read(stdout).map_err(failed)? {
            new if new.is_empty() => Ok(Edit::Keep),
            new => Ok(Edit::Write(new)),
        },
        End::Exited(_) | End::Killed(_) => Ok(Edit::Keep),
        End::OutOfTime => Err("ran out of time".to_owned()),
        End::NotRun { why, said: None } => Err(why),
        End::NotRun {
            why,
            said: Some(said),
        } => Err(format!("{why}: {said}")),
    }
}

/// All that `file` holds, from its start.
fn read(mut file: File) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    file.rewind()?;
    file.read_to_end(&mut data)?;
    Ok(data)
}

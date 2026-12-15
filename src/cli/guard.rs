//! `guard`: the command that Git's hooks run.

use std::env;
use std::ffi::OsString;

use super::{Printed, Result};
use crate::base::{posix_path, text};
use crate::git::Git;
use crate::modules::guard;
use crate::rt::Deadline;

/// Checks what Git is about to do for its hook `hook`, and exits 0 to let it
/// go on and 1 to stop it.
pub(super) fn run(hook: &str, args: &[OsString]) -> Result<Printed> {
    let name = crate::NAME;
    let stopped = match check(hook, args) {
        Ok(problems) if problems.is_empty() => return Ok(Printed::default()),
        Ok(mut problems) => {
            problems.push(format!(
                "{hook} stopped: the commit would carry the sidecar's traces into the public \
                 repository. Remove them, or, for a directory name meant to be public, run \
                 {name} link --allow-name"
            ));
            problems
        }
        Err(why) => vec![format!(
            "{hook} stopped, since the guard cannot check it: {why}"
        )],
    };
    let line = |problem: &String| format!("{name} guard: {}\n", text::one_line(problem));
    Ok(Printed {
        stderr: stopped.iter().map(line).collect(),
        status: 1,
        ..Printed::default()
    })
}

/// Runs the guard in Git's environment as the hook got it, but with objects
/// as stored, without replace refs and grafts. In a partial clone, Git may
/// fetch what is missing: refusing would stop every commit that touches it.
fn check(hook: &str, args: &[OsString]) -> Result<Vec<String>> {
    let mut env: Vec<_> = env::vars_os().collect();
    env.push(("GIT_NO_REPLACE_OBJECTS".into(), "1".into()));
    // Below a file, so that Git finds none.
    env.push(("GIT_GRAFT_FILE".into(), "/dev/null/grafts".into()));
    let deadline = Deadline::unarmed();
    let git = Git::new(&deadline, &env);
    let home = posix_path::expanduser("~", env::var_os("HOME").as_deref())?;
    let cwd = posix_path::abspath(".")?;
    guard::run(&git, &home, hook, args, &cwd).map_err(|stop| stop.to_string().into())
}

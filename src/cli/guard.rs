//! `guard`: the command that Git's hooks run.

use std::env;
use std::ffi::OsString;
use std::io::{self, Read};

use super::{Printed, Result};
use crate::base::{posix_path, text};
use crate::git::Git;
use crate::manifest::MANIFEST_PATH;
use crate::modules::guard::{self, Problem, WayOut};
use crate::rt::Deadline;

/// Checks what Git is about to do for its hook `hook`, and exits 0 to let it
/// go on and 1 to stop it.
pub(super) fn run(hook: &str, args: &[OsString]) -> Result<Printed> {
    let name = crate::NAME;
    let stopped = match check(hook, args) {
        Ok(problems) if problems.is_empty() => return Ok(Printed::default()),
        Ok(problems) => {
            let has = |way| problems.iter().any(|problem| problem.way_out == Some(way));
            let mut allow = String::new();
            if has(WayOut::AllowName) {
                allow += &format!(
                    ", or, if the directory name is meant to be public, run {name} link --allow-name"
                );
            }
            if has(WayOut::NotForbidden) {
                allow += &format!(
                    ", or, if the forbidden word is meant to be public, take it out of [guard] \
                     forbid in the sidecar's {MANIFEST_PATH}"
                );
            }
            let (what, remedy) = if hook == "pre-push" {
                let remedy = "For a ref, push to another name; for a commit that is public \
                              already, fetch from the public repository's remote, which counts \
                              only while oss-sidecar doctor finds the link in order; for another \
                              commit or a tag, rewrite it and each tag that names it, since a \
                              later commit that removes them leaves them in the history";
                ("push", remedy)
            } else {
                ("commit", "Remove them")
            };
            let last = format!(
                "{hook} stopped: the {what} would carry the sidecar's traces into the public \
                 repository. {remedy}{allow}"
            );
            let problems = problems.into_iter().map(|problem| problem.text);
            problems.chain([last]).collect()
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
fn check(hook: &str, args: &[OsString]) -> Result<Vec<Problem>> {
    let mut env: Vec<_> = env::vars_os().collect();
    env.push(("GIT_NO_REPLACE_OBJECTS".into(), "1".into()));
    // Below a file, so that Git finds none.
    env.push(("GIT_GRAFT_FILE".into(), "/dev/null/grafts".into()));
    let deadline = Deadline::unarmed();
    let git = Git::new(&deadline, &env);
    let home = posix_path::home(env::var_os("HOME").as_deref())?;
    let cwd = posix_path::abspath(".")?;
    let mut input = Vec::new();
    if hook == "pre-push" {
        io::stdin().read_to_end(&mut input)?;
    }
    Ok(guard::run(&git, &home, hook, args, &input, &cwd)?)
}

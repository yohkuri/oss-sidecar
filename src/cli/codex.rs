//! `codex`: checks what Codex would load from `.codex/`, then becomes Codex,
//! with the sidecar writable in a new session.

use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::process::Command;

use super::roots::{Place, checked_link, place};
use super::{Printed, Result, line, told, with_git};
use crate::NAME;
use crate::base::posix_path::{below, utf8};
use crate::base::shlex::quote;
use crate::base::which::which;
use crate::codex::args::{self, DIRECTLY, Launch};
use crate::codex::layers::{self, Loaded};
use crate::codex::trust::{self, MARKERS};
use crate::git::Git;
use crate::ownership::Record;

/// Starts Codex with `args`, and so returns only when it did not. Codex gets
/// the environment and the descriptors as they are here; SIGCHLD and SIGPIPE
/// have their defaults, as a shell leaves them.
pub(super) fn run(args: &[OsString]) -> Result<Printed> {
    // An option or subcommand that is not UTF-8 is none that Codex has.
    let words: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
    let launch = args::parse(&words)?;
    let (store, loaded) = with_git(|git, cwd| check(git, cwd, &launch))?;
    // `exec` takes it from the top level too.
    let grant = ["--add-dir", &store];
    let grant = if launch.new { &grant[..] } else { &[] };
    if !loaded.foreign.is_empty() {
        return Ok(refused(&loaded.foreign, grant));
    }
    let codex = which("codex", None).ok_or("codex is not on PATH")?;
    if !loaded.tracked.is_empty() {
        let warning = format!(
            "Git tracks {}; Codex loads it where it trusts the checkout, \
             and the tool never overwrites it",
            loaded.tracked.join(", ")
        );
        io::stderr().write_all(told("codex", &warning).as_bytes())?;
    }
    if !launch.new {
        let why = "a session that is resumed or forked keeps its own permissions, so nothing \
                   was added; to write to the sidecar, start a new one";
        io::stderr().write_all(told("codex", why).as_bytes())?;
    }
    let failed = Command::new(&codex).args(grant).args(args).exec();
    Err(format!("{codex}: {failed}").into())
}

/// The sidecar of the checkout that holds `cwd`, and what Codex would load
/// there.
fn check(git: &Git, cwd: &str, launch: &Launch) -> Result<(String, Loaded)> {
    let Place::Checkout { top, linked } = place(git, cwd)? else {
        return Err(format!("this is the sidecar; run {NAME} codex in a linked checkout").into());
    };
    let linked = checked_link(git, &linked, &top)?;
    let store = linked.target.store;
    if Record::load(&linked.common_dir)?.store() != Some(&store) {
        return Err(format!("{NAME} link has not verified {store}; run {NAME} link").into());
    }
    check_markers(launch)?;
    let real = |path| utf8(std::fs::canonicalize(path)?.into_os_string());
    let (real_cwd, real_top) = (real(cwd)?, real(&top)?);
    let inside = match real_cwd == real_top {
        true => "",
        false => below(&real_cwd, &real_top)
            .ok_or_else(|| format!("Git finds {top}, which does not hold {cwd}"))?,
    };
    let loaded = layers::load(git, &top, inside, &store)?;
    Ok((store, loaded))
}

/// Refuses when [`MARKERS`] are set: then Codex may take another directory
/// for the project's root, and load what is not checked here.
fn check_markers(launch: &Launch) -> Result<()> {
    let env: Vec<_> = env::vars_os().collect();
    let found = match launch.markers {
        true => Err(trust::Error::Markers("a -c option".to_owned())),
        false => trust::check_markers(&env, &launch.profiles),
    };
    found.map_err(|e| {
        let then = match e {
            trust::Error::NoHome(_) => "Codex refuses to start with it".to_owned(),
            trust::Error::Config(_) => {
                format!("{NAME} codex cannot tell whether it sets {MARKERS}")
            }
            trust::Error::Markers(_) => format!(
                "Codex may then load .codex/ directories other than those {NAME} codex checks"
            ),
        };
        format!("{e}; {then}").into()
    })
}

/// Says what is `foreign` in `.codex/`, a line each, and how to start Codex
/// all the same, with the arguments `grant` before those given.
fn refused(foreign: &[String], grant: &[&str]) -> Printed {
    let mut stderr = line(&format!(
        "{NAME} codex: the tool did not write all there is in .codex/, which Codex may load:"
    ));
    for why in foreign {
        stderr += &line(&format!("  {why}"));
    }
    let grant: String = grant
        .iter()
        .map(|word| format!(" {}", quote(word)))
        .collect();
    stderr += &line(&format!(
        "Move it out, which {NAME} link does in the tool's own .codex/, \
         or, if the project needs it there, {DIRECTLY}{grant}"
    ));
    Printed {
        stderr,
        status: 2,
        ..Printed::default()
    }
}

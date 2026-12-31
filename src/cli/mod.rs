//! The `oss-sidecar` command line: Python's `cli`.
//!
//! Every command exits 0 when nothing needs attention, 1 when something
//! does and 2 when it could not do all of its work, which includes a usage
//! error, an unexpected failure (a panic) and output that cannot be written,
//! as when whoever read it has gone. An interrupted one exits 130, saying
//! nothing. Its own diagnostics go to stderr on one line, after the
//! command's name. `codex` ends as Codex does once it has started it.

mod approve;
mod codex;
mod doctor;
mod guard;
mod handoff;
mod link;
mod new;
mod roots;
pub mod setup;
mod tr;
mod unlink;

use std::env;
use std::ffi::OsString;
use std::fmt::Display;
use std::io::{self, Write};
use std::panic;
use std::path::Path;

use clap::builder::PossibleValuesParser;
use clap::error::ContextKind;
use clap::{Arg, ArgAction, Command, value_parser};

use crate::agents::Agent;
use crate::base::{posix_path, text};
use crate::git::{Git, environment, environment_fetching};
use crate::link::new::Wanted;
use crate::manifest::{self, Manifest};
use crate::prelude::GUARD_EVENTS;
use crate::report::Report;
use crate::rt::{Deadline, interrupt};

/// A command's result; its error is what stopped it, to be told on stderr.
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// What `setup` registers: an agent's hooks, or the guard in Git.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Agent(Agent),
    Git,
}

/// The parser. The builder rather than clap's derive, which would bring
/// in proc-macro crates.
fn command() -> Command {
    let targets: Vec<&str> = Agent::ALL.iter().map(|agent| agent.name()).collect();
    let setup = Command::new("setup")
        .about("Print the global hook snippet for an agent, or the Git config for the guard")
        .arg(
            Arg::new("target")
                .required(true)
                .value_parser(PossibleValuesParser::new([targets, vec!["git"]].concat()))
                .help("The agent, or git for the guard"),
        )
        .arg(
            Arg::new("exe")
                .long("exe")
                .value_name("path")
                .help("The oss-sidecar executable the hooks run (default: the one on PATH)"),
        );
    let guard = Command::new("guard")
        .about("Check what Git is about to commit or push, run from Git's hooks")
        // Git passes a remote's name on, and one such as -h must not print
        // the help and let the push go on.
        .disable_help_flag(true)
        .arg(
            Arg::new("hook")
                .required(true)
                .value_parser(PossibleValuesParser::new(GUARD_EVENTS))
                .help("The Git hook that runs it"),
        )
        .arg(
            Arg::new("args")
                .num_args(0..)
                .trailing_var_arg(true)
                .allow_hyphen_values(true)
                .value_parser(value_parser!(OsString))
                .help("What Git passes the hook"),
        );
    let new = Command::new("new")
        .about("Create a sidecar from a template beside the checkout, and link it")
        .arg(
            Arg::new("checkout")
                .required(true)
                .help("The public checkout"),
        )
        .arg(
            Arg::new("public")
                .long("public")
                .value_name("id")
                .help("The public repository as host/owner/name"),
        )
        .arg(
            Arg::new("name")
                .long("name")
                .value_name("dir")
                .help("The sidecar's directory name (default: the checkout's, with -local)"),
        )
        .arg(
            Arg::new("template")
                .long("template")
                .value_name("name")
                .help("A template in ~/.config/oss-sidecar/templates/ (default: the built-in one)"),
        )
        .arg(
            Arg::new("remote")
                .long("remote")
                .action(ArgAction::SetTrue)
                .help("Also create its private repository on GitHub with gh, and push to it"),
        );
    let link = Command::new("link")
        .about("Create or repair the connection between a checkout and its sidecar")
        .arg(Arg::new("checkout").help(
            "The checkout, needed in the sidecar (default: the one it runs in, \
             whose clone is repaired)",
        ));
    let dry_run = Arg::new("dry-run")
        .long("dry-run")
        .action(ArgAction::SetTrue)
        .help("Print what it would do, and change nothing");
    let unlink = Command::new("unlink")
        .about("Remove the clone's link and the items the tool owns; the sidecar stays")
        .arg(dry_run.clone());
    let approve = Command::new("approve").about(
        "Show the sidecar's hook scripts and, once you agree, let hooks run them in this clone",
    );
    let roots = Command::new("where")
        .about("Print the sidecar's or the checkout's root, for scripts in the sidecar")
        .subcommand_required(true)
        .subcommand(Command::new("store").about("Print the root of the linked sidecar"))
        .subcommand(
            Command::new("public")
                .about("Print the root of the checkout")
                .arg(Arg::new("checkout").help(
                    "Check this checkout and print its root (needed in the sidecar; \
                     default: the one it runs in)",
                )),
        );
    let handoff = Command::new("handoff")
        .about("Check the current branch's handoff note, or lint every note")
        .subcommand_required(true)
        .subcommand(Command::new("check").about("Check the current branch's note"))
        .subcommand(Command::new("lint").about("Lint every note"));
    let sources = Arg::new("src").num_args(0..).help("Only these documents");
    let tr = Command::new("tr")
        .about("List, record, promote or prune the translations of the public documents")
        .subcommand_required(true)
        .subcommand(
            Command::new("status")
                .about("List each public document with the state of its translation")
                .arg(sources.clone()),
        )
        .subcommand(
            Command::new("record")
                .about(
                    "Record the translation of a document, made for the source with this SHA-256",
                )
                .arg(
                    Arg::new("src")
                        .required(true)
                        .help("The public document translated"),
                )
                .arg(
                    Arg::new("source-sha")
                        .long("source-sha")
                        .required(true)
                        .value_name("sha")
                        .help("The SHA-256 of the source bytes translated"),
                ),
        )
        .subcommand(
            Command::new("promote")
                .about("Copy the translations that match in other sets into the branch's set")
                .arg(sources)
                .arg(dry_run.clone()),
        )
        .subcommand(
            Command::new("prune")
                .about("Remove from the sets that no branch derives what other sets make redundant")
                .arg(dry_run),
        );
    // For the help: `run` takes all else before the parser.
    let codex = Command::new("codex")
        .about("Check .codex/, then start Codex with the sidecar writable")
        .arg(
            Arg::new("args")
                .num_args(0..)
                .help("Codex's arguments, but none that start a session elsewhere"),
        )
        .after_help(
            "A new session gets --add-dir with the sidecar; one that is resumed or forked keeps\n\
             its own permissions. Refused are -C, --cd, --worktree, --remote and --cloud, and\n\
             subcommands that start no session. For Codex's own options, run codex --help.",
        );
    let doctor = Command::new("doctor")
        .about(
            "Say what is wrong with the link, the sidecar and the guard's hooks, \
             and change nothing",
        )
        .arg(
            Arg::new("global")
                .long("global")
                .action(ArgAction::SetTrue)
                .help(
                    "Also check the hooks of each agent, and Git's outside a linked clone, \
                     asking Codex which it runs",
                ),
        );
    Command::new(crate::NAME)
        .about("Link a public checkout to a private sidecar repository")
        .version(crate::VERSION)
        .disable_help_subcommand(true)
        .args_override_self(true)
        .subcommand_required(true)
        .subcommand(new)
        .subcommand(link)
        .subcommand(unlink)
        .subcommand(approve)
        .subcommand(setup)
        .subcommand(guard)
        .subcommand(roots)
        .subcommand(handoff)
        .subcommand(tr)
        .subcommand(codex)
        .subcommand(doctor)
}

/// Runs the command line `args`, without the program's name, and returns
/// its exit status.
pub fn main(args: Vec<OsString>) -> u8 {
    interrupt::take_over();
    exit_status(panic::catch_unwind(|| run(args)))
}

/// A panic, which the panic hook has already reported, exits 2.
fn exit_status(result: std::thread::Result<u8>) -> u8 {
    result.unwrap_or(2)
}

fn run(args: Vec<OsString>) -> u8 {
    // All that follows is Codex's, a `--` that the parser would take away
    // included. Alone, --help asks what this command does.
    let help = |args: &[OsString]| matches!(args, [arg] if arg == "--help" || arg == "-h");
    if args.first().is_some_and(|first| first == "codex") && !help(&args[1..]) {
        return finish("codex", codex::run(&args[1..]));
    }
    let args = std::iter::once(OsString::from(crate::NAME)).chain(args);
    let matches = match command().try_get_matches_from(args) {
        Ok(matches) => matches,
        // Help and the version go to stdout and exit 0, a usage error to
        // stderr with 2; what cannot be written exits 2. clap's tips go:
        // some name a way that does not work, such as `-- -x` for a value
        // of --exe, where `--exe=-x` does (D2).
        Err(mut e) => {
            e.remove(ContextKind::Suggested);
            return match e.print() {
                Ok(()) => u8::try_from(e.exit_code()).unwrap_or(2),
                Err(_) => 2,
            };
        }
    };
    match matches.subcommand() {
        Some(("new", new)) => {
            let arg = |name: &str| new.get_one::<String>(name).map(String::as_str);
            let checkout = arg("checkout").expect("required");
            let wanted = Wanted {
                name: arg("name"),
                public: arg("public"),
                template: arg("template"),
                remote: new.get_flag("remote"),
            };
            finish("new", new::run(checkout, wanted))
        }
        Some(("link", link)) => {
            let checkout = link.get_one::<String>("checkout").map(String::as_str);
            finish("link", link::run(checkout))
        }
        Some(("unlink", unlink)) => finish("unlink", unlink::run(unlink.get_flag("dry-run"))),
        Some(("approve", _)) => finish("approve", approve::run()),
        Some(("setup", setup)) => {
            let target = setup.get_one::<String>("target").expect("required");
            let target = Agent::named(target.as_ref()).map_or(Target::Git, Target::Agent);
            let exe = setup.get_one::<String>("exe").map(String::as_str);
            finish("setup", setup::run(target, exe))
        }
        Some(("guard", hook)) => {
            let args = hook.get_many::<OsString>("args").unwrap_or_default();
            let args: Vec<OsString> = args.cloned().collect();
            let hook = hook.get_one::<String>("hook").expect("required");
            finish("guard", guard::run(hook, &args))
        }
        Some(("where", what)) => finish(
            "where",
            match what.subcommand() {
                Some(("public", public)) => {
                    roots::public(public.get_one::<String>("checkout").map(String::as_str))
                }
                Some(("store", _)) => roots::store(),
                _ => unreachable!("clap requires a known subcommand"),
            },
        ),
        Some(("handoff", action)) => {
            let report = match action.subcommand_name() {
                Some("check") => handoff::check(),
                Some("lint") => handoff::lint(),
                _ => unreachable!("clap requires a known subcommand"),
            };
            finish("handoff", report.map(Printed::from))
        }
        Some(("tr", action)) => {
            let result = match action.subcommand() {
                Some(("status", status)) => tr::status(&paths(status)).map(Printed::from),
                Some(("record", record)) => {
                    let arg =
                        |name: &str| record.get_one::<String>(name).map_or("", String::as_str);
                    tr::record(arg("src"), arg("source-sha")).map(Printed::from)
                }
                Some(("promote", promote)) => {
                    tr::promote(&paths(promote), promote.get_flag("dry-run"))
                }
                Some(("prune", prune)) => tr::prune(prune.get_flag("dry-run")),
                _ => unreachable!("clap requires a known subcommand"),
            };
            finish("tr", result)
        }
        Some(("doctor", doctor)) => finish("doctor", doctor::run(doctor.get_flag("global"))),
        _ => unreachable!("clap requires a known subcommand"),
    }
}

/// The documents a `tr` command names.
fn paths(command: &clap::ArgMatches) -> Vec<&str> {
    let paths = command.get_many::<String>("src").unwrap_or_default();
    paths.map(String::as_str).collect()
}

/// Runs a command that only reads and asks Git, which must be new enough,
/// from the working directory, about the repository there: one that the
/// environment names is that of a Git hook or alias that runs the command, or
/// one in which what the project tracks would not show. In a partial clone,
/// Git says that an object is missing rather than fetching it.
fn with_git<T>(command: impl FnOnce(&Git, &str) -> Result<T>) -> Result<T> {
    run_with_git(environment(), command)
}

/// Runs a command as [`with_git`] does, but one that changes things, for
/// which Git fetches what it needs.
fn with_git_writing<T>(command: impl FnOnce(&Git, &str) -> Result<T>) -> Result<T> {
    run_with_git(environment_fetching(), command)
}

fn run_with_git<T>(
    env: Vec<(OsString, OsString)>,
    command: impl FnOnce(&Git, &str) -> Result<T>,
) -> Result<T> {
    let deadline = Deadline::unarmed();
    let git = Git::new(&deadline, &env);
    git.require()?;
    command(&git, &posix_path::abspath(".")?)
}

/// The root of the working tree that holds `cwd`.
fn worktree_root(git: &Git, cwd: &str) -> Result<String> {
    let top = git.toplevel(cwd)?;
    top.ok_or_else(|| format!("{cwd} is not inside a Git working tree").into())
}

/// The root of the checkout that holds `start`, which must not be a sidecar;
/// `instead`, after the message, is what to do where it is one.
fn checkout_root(git: &Git, start: &str, instead: &str) -> Result<String> {
    let top = worktree_root(git, start)?;
    if manifest::present(&top) {
        return Err(format!("{top} is a sidecar, not a checkout{instead}").into());
    }
    Ok(top)
}

/// The root of the sidecar that holds `cwd`, or None.
fn sidecar_root(git: &Git, cwd: &str) -> Result<Option<String>> {
    Ok(git.toplevel(cwd)?.filter(|top| manifest::present(top)))
}

/// The path that the user gave, which must be a directory. The system follows
/// a `..` after a symlink, so the path stays as it was given.
fn directory(path: &str) -> Result<&str> {
    match Path::new(path).is_dir() {
        true => Ok(path),
        false => Err(format!("{path} is not a directory").into()),
    }
}

/// The user's home directory.
fn home() -> Result<String> {
    Ok(posix_path::home(env::var_os("HOME").as_deref())?)
}

/// The table `[name]` of a manifest, `table`, which must be there and valid
/// for a command about the `kept` of the sidecar. Another module's invalid
/// table does not matter here.
fn module<'m, T>(
    manifest: &Manifest,
    name: &str,
    kept: &str,
    table: Option<&'m T>,
) -> Result<&'m T> {
    manifest.require_supported()?;
    manifest.require_valid(name)?;
    let path = &manifest.path;
    table.ok_or_else(|| format!("{path}: no [{name}] table, so the sidecar keeps no {kept}").into())
}

/// What a command printed: its stdout, what it says on stderr besides, and
/// its exit status once both are written.
#[derive(Debug, Default, PartialEq, Eq)]
struct Printed {
    stdout: String,
    stderr: String,
    status: u8,
}

impl Printed {
    /// What `command` printed when `why` stopped it after the findings in
    /// `report`.
    fn failed(command: &str, report: Report, why: &dyn std::error::Error) -> Printed {
        Printed {
            stderr: told(command, why),
            status: 2,
            ..Printed::from(report)
        }
    }
}

impl From<Report> for Printed {
    fn from(report: Report) -> Printed {
        // Findings may be missing from an incomplete report, which matters
        // more than those that are there.
        let status = if report.incomplete {
            2
        } else {
            u8::from(report.attention)
        };
        Printed {
            stdout: report.to_string(),
            status,
            ..Printed::default()
        }
    }
}

/// Writes what `command` printed, or the error that stopped it, and
/// returns the exit status.
fn finish(command: &str, result: Result<Printed>) -> u8 {
    match result {
        Ok(printed) => write_all(&printed).map_or(2, |()| printed.status),
        Err(why) => {
            let _ = io::stderr().write_all(told(command, &*why).as_bytes());
            2
        }
    }
}

/// What `command` tells the user on stderr, such as what stopped it.
fn told(command: &str, why: &(impl Display + ?Sized)) -> String {
    line(&format!("{} {command}: {why}", crate::NAME))
}

/// `text` as one line of output.
fn line(text: &str) -> String {
    text::one_line(text) + "\n"
}

/// Writes both streams, the second even when the first fails: why a command
/// stopped is no less needed than what it found.
fn write_all(printed: &Printed) -> io::Result<()> {
    let stdout = io::stdout().write_all(printed.stdout.as_bytes());
    let stderr = io::stderr().write_all(printed.stderr.as_bytes());
    stdout.and(stderr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_exits_2() {
        let status = exit_status(panic::catch_unwind(|| -> u8 { panic!("boom") }));
        assert_eq!(status, 2);
        assert_eq!(exit_status(Ok(0)), 0);
    }

    #[test]
    fn the_parser_is_consistent() {
        command().debug_assert();
    }
}

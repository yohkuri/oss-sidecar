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

use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::error::ContextKind;
use clap::{Args, Parser, Subcommand};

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

// The doc comments of the command line, below, are its help.
//
// Two attributes keep the usage line of an error right. Without `group(skip)`,
// clap makes a group of a command's arguments, and may name it there in place
// of them. Without `num_args = 0..`, documents that may be left out show there
// as required.

/// Link a public checkout to a private sidecar repository
#[derive(Parser)]
#[command(
    name = crate::NAME,
    version = crate::VERSION,
    disable_help_subcommand = true,
    args_override_self = true
)]
enum Command {
    /// Create a sidecar from a template beside the main checkout, and link it
    #[group(skip)]
    New {
        /// The public checkout
        #[arg(value_name = "checkout")]
        checkout: String,
        /// The public repository as host/owner/name
        #[arg(long, value_name = "id")]
        public: Option<String>,
        /// The sidecar's directory name (default: the main checkout's, with
        /// -local)
        #[arg(long, value_name = "dir")]
        name: Option<String>,
        /// A template in ~/.config/oss-sidecar/templates/ (default: the
        /// built-in one)
        #[arg(long, value_name = "name")]
        template: Option<String>,
        /// Also create its private repository on GitHub with gh, and push to it
        #[arg(long)]
        remote: bool,
    },
    /// Create or repair the connection between a checkout and its sidecar
    #[group(skip)]
    Link {
        /// The checkout, needed in the sidecar (default: the one it runs in,
        /// whose clone is repaired)
        #[arg(value_name = "checkout")]
        checkout: Option<String>,
    },
    /// Remove the clone's link and the items the tool owns; the sidecar stays
    Unlink(DryRun),
    /// Show the sidecar's hook scripts and, once you agree, let hooks run them
    /// in this clone
    Approve,
    /// Print the global hook snippet for an agent, or the Git config for the
    /// guard
    #[group(skip)]
    Setup {
        /// The agent, or git for the guard
        #[arg(value_name = "target", value_parser = target_parser())]
        target: Target,
        /// The oss-sidecar executable the hooks run (default: the one on PATH)
        #[arg(long, value_name = "path")]
        exe: Option<String>,
    },
    /// Check what Git is about to commit or push, run from Git's hooks
    // Git passes a remote's name on, and one such as -h must not print the
    // help and let the push go on.
    #[command(disable_help_flag = true)]
    #[group(skip)]
    Guard {
        /// The Git hook that runs it
        #[arg(value_name = "hook", value_parser = PossibleValuesParser::new(GUARD_EVENTS))]
        hook: String,
        /// What Git passes the hook
        #[arg(
            value_name = "args",
            trailing_var_arg = true,
            allow_hyphen_values = true
        )]
        args: Vec<OsString>,
    },
    /// Print the sidecar's or the checkout's root, for scripts in the sidecar
    #[command(subcommand)]
    Where(Where),
    /// Check the current branch's handoff note, or lint every note
    #[command(subcommand)]
    Handoff(Handoff),
    /// List, record, promote or prune the translations of the public documents
    #[command(subcommand)]
    Tr(Tr),
    /// Check .codex/, then start Codex with the sidecar writable
    // For the help: `run` takes all else before the parser.
    #[command(after_help = "\
A new session gets --add-dir with the sidecar; one that is resumed or forked keeps
its own permissions. Refused are -C, --cd, --worktree, --remote and --cloud, and
subcommands that start no session.
For Codex's own options, run: command codex --help")]
    #[group(skip)]
    Codex {
        /// Codex's arguments, but none that start a session elsewhere
        #[arg(value_name = "args")]
        args: Vec<OsString>,
    },
    /// Say what is wrong with the link, the sidecar and the guard's hooks, and
    /// change none of them
    #[group(skip)]
    Doctor {
        /// Also check the hooks of each agent, and Git's outside a linked
        /// clone; Codex, asked which it runs, writes logs and databases of its
        /// own
        #[arg(long)]
        global: bool,
    },
}

#[derive(Subcommand)]
enum Where {
    /// Print the root of the linked sidecar
    Store,
    /// Print the root of the checkout
    #[group(skip)]
    Public {
        /// Check this checkout and print its root (needed in the sidecar;
        /// default: the one it runs in)
        #[arg(value_name = "checkout")]
        checkout: Option<String>,
    },
}

#[derive(Subcommand)]
enum Handoff {
    /// Check the current branch's note
    Check,
    /// Lint every note
    Lint,
}

#[derive(Subcommand)]
enum Tr {
    /// List each public document with the state of its translation
    Status(Documents),
    /// Record the translation of a document, made for the source with this
    /// SHA-256
    #[group(skip)]
    Record {
        /// The public document translated
        #[arg(value_name = "src")]
        src: String,
        /// The SHA-256 of the source bytes translated
        #[arg(long, value_name = "sha")]
        source_sha: String,
    },
    /// Copy the translations that match in other sets into the branch's set
    #[group(skip)]
    Promote {
        #[command(flatten)]
        documents: Documents,
        #[command(flatten)]
        dry: DryRun,
    },
    /// Remove from the sets that no branch derives what other sets make
    /// redundant
    Prune(DryRun),
}

#[derive(Args)]
#[group(skip)]
struct Documents {
    /// Only these documents
    #[arg(value_name = "src", num_args = 0..)]
    src: Vec<String>,
}

#[derive(Args)]
#[group(skip)]
struct DryRun {
    /// Print what it would do, and change nothing
    #[arg(long)]
    dry_run: bool,
}

/// Reads what `setup` takes: an agent's name, or `git`.
fn target_parser() -> impl TypedValueParser<Value = Target> {
    let agents = Agent::ALL.into_iter().map(Agent::name);
    PossibleValuesParser::new(agents.chain(["git"]))
        .map(|name| Agent::named(name.as_ref()).map_or(Target::Git, Target::Agent))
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
    let command = match Command::try_parse_from(args) {
        Ok(command) => command,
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
    let (name, result) = match command {
        Command::New {
            checkout,
            public,
            name,
            template,
            remote,
        } => {
            let wanted = Wanted {
                name: name.as_deref(),
                public: public.as_deref(),
                template: template.as_deref(),
                remote,
            };
            ("new", new::run(&checkout, wanted))
        }
        Command::Link { checkout } => ("link", link::run(checkout.as_deref())),
        Command::Unlink(dry) => ("unlink", unlink::run(dry.dry_run)),
        Command::Approve => ("approve", approve::run()),
        Command::Setup { target, exe } => ("setup", setup::run(target, exe.as_deref())),
        Command::Guard { hook, args } => ("guard", guard::run(&hook, &args)),
        Command::Where(root) => (
            "where",
            match root {
                Where::Store => roots::store(),
                Where::Public { checkout } => roots::public(checkout.as_deref()),
            },
        ),
        Command::Handoff(action) => (
            "handoff",
            match action {
                Handoff::Check => handoff::check(),
                Handoff::Lint => handoff::lint(),
            }
            .map(Printed::from),
        ),
        Command::Tr(action) => (
            "tr",
            match action {
                Tr::Status(documents) => tr::status(&documents.src).map(Printed::from),
                Tr::Record { src, source_sha } => tr::record(&src, &source_sha).map(Printed::from),
                Tr::Promote { documents, dry } => tr::promote(&documents.src, dry.dry_run),
                Tr::Prune(dry) => tr::prune(dry.dry_run),
            },
        ),
        Command::Codex { .. } => unreachable!("only its help gets to the parser"),
        Command::Doctor { global } => ("doctor", doctor::run(global)),
    };
    finish(name, result)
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
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn a_panic_exits_2() {
        let status = exit_status(panic::catch_unwind(|| -> u8 { panic!("boom") }));
        assert_eq!(status, 2);
        assert_eq!(exit_status(Ok(0)), 0);
    }

    #[test]
    fn the_parser_is_consistent() {
        Command::command().help_expected(true).debug_assert();
    }

    /// A second paragraph of a doc comment would show in --help alone, and not
    /// in -h; a group would show in the usage line of an error.
    #[test]
    fn each_command_has_one_paragraph_of_help_and_no_group() {
        fn check(command: &clap::Command) {
            assert!(command.get_about().is_some(), "{command}");
            assert!(command.get_long_about().is_none(), "{command}");
            for arg in command.get_arguments() {
                assert!(arg.get_long_help().is_none(), "{command}: {arg}");
            }
            assert!(command.get_groups().next().is_none(), "{command}");
            command.get_subcommands().for_each(check);
        }
        check(&Command::command());
    }
}

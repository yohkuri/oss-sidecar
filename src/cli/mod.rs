//! The `oss-sidecar` command line: Python's `cli`. Only `setup`,
//! `where store` and `--version` so far.
//!
//! Every command exits 0 when nothing needs attention and 2 when it could
//! not do its work, which includes a usage error, an unexpected failure
//! (a panic) and output that cannot be written, as when whoever read it has
//! gone. Its own diagnostics go to stderr on one line, after the command's
//! name.

mod roots;
pub mod setup;

use std::ffi::OsString;
use std::io::{self, Write};
use std::panic;

use clap::builder::PossibleValuesParser;
use clap::error::ContextKind;
use clap::{Arg, ArgAction, Command};

use crate::agents::Agent;
use crate::base::text;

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
    let roots = Command::new("where")
        .about("Print the sidecar's root, for scripts in the sidecar")
        .subcommand_required(true)
        .subcommand(Command::new("store").about("Print the root of the linked sidecar"));
    Command::new(crate::NAME)
        .about("Link a public checkout to a private sidecar repository")
        .version(crate::VERSION)
        .disable_version_flag(true)
        .disable_help_subcommand(true)
        .infer_long_args(true)
        .args_override_self(true)
        .subcommand_required(true)
        // Only the long form, as Python's argparse takes no -V.
        .arg(
            Arg::new("version")
                .long("version")
                .action(ArgAction::Version)
                .help("Print version"),
        )
        .subcommand(setup)
        .subcommand(roots)
}

/// Runs the command line `args`, without the program's name, and returns
/// its exit status.
pub fn main(args: Vec<OsString>) -> u8 {
    exit_status(panic::catch_unwind(|| run(args)))
}

/// A panic, which the panic hook has already reported, exits 2.
fn exit_status(result: std::thread::Result<u8>) -> u8 {
    result.unwrap_or(2)
}

fn run(args: Vec<OsString>) -> u8 {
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
        Some(("setup", setup)) => {
            let target = setup.get_one::<String>("target").expect("required");
            let target = Agent::ALL
                .into_iter()
                .find(|agent| agent.name() == target)
                .map_or(Target::Git, Target::Agent);
            let exe = setup.get_one::<String>("exe").map(String::as_str);
            finish(
                "setup",
                setup::run(target, exe.filter(|exe| !exe.is_empty())),
            )
        }
        // `store` is the only thing to ask for so far.
        Some(("where", _)) => finish("where", roots::store()),
        _ => unreachable!("clap requires a known subcommand"),
    }
}

/// What a command printed: its stdout, and what it says on stderr besides.
#[derive(Debug, Default, PartialEq, Eq)]
struct Printed {
    stdout: String,
    stderr: String,
}

/// Writes what `command` printed, or the error that stopped it, and
/// returns the exit status.
fn finish(command: &str, result: Result<Printed>) -> u8 {
    let written = match result {
        Ok(printed) => write_all(&printed),
        Err(why) => {
            let line = text::one_line(&format!("{} {command}: {why}", crate::NAME));
            let _ = writeln!(io::stderr(), "{line}");
            return 2;
        }
    };
    if written.is_ok() { 0 } else { 2 }
}

/// Writes both streams, the second even when the first fails, as Python
/// does: what `setup git` says on stderr is no less needed.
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

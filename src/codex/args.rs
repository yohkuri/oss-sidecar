//! Codex's command line, read as far as it takes to tell whether the session
//! it starts is a new one in this directory.
//!
//! The options and subcommands are those of the codex-cli version that
//! `codex-args.json` names, from its `--help` and its source, hidden ones
//! included. `probes/codex_args.py` compares the file with an installed
//! Codex. It lists:
//!
//! - `short`: the long name of each one-letter option,
//! - `values`: the options that take a value,
//! - `flags`: those that take none,
//! - `elsewhere`: those that start the session elsewhere than in the
//!   checkout it is started from,
//! - `subcommands`: the top-level ones that are not followed here. Codex no
//!   longer has `apply` and `cloud`, but an older one would run them.

use crate::NAME;
use crate::base::json::{Value, loads_text};
use crate::codex::trust::MARKERS;

const TABLE: &[u8] = include_bytes!("codex-args.json");

/// What a command line asks of Codex.
#[derive(Debug, PartialEq, Eq)]
pub struct Launch {
    /// Whether it starts a new session, which gets the sidecar. One that it
    /// continues may belong to another checkout.
    pub new: bool,
    /// Whether a `-c` option sets [`MARKERS`].
    pub markers: bool,
    /// The profiles given, at any level.
    pub profiles: Vec<String>,
}

/// Where in the command line the next word is.
#[derive(Clone, Copy)]
enum Level {
    Top,
    Exec,
    /// After the last subcommand.
    Inner,
}

/// The codex-cli version whose options are known here.
pub fn version() -> String {
    Table::known().version().to_owned()
}

struct Table(Value);

impl Table {
    fn known() -> Table {
        Table(loads_text(TABLE).expect("the table is JSON"))
    }

    fn has(&self, list: &str, name: &str) -> bool {
        let names = self.0[list].as_array();
        names.is_some_and(|names| names.iter().any(|known| known == name))
    }

    /// The version it follows.
    fn version(&self) -> &str {
        self.0["version"].as_str().unwrap_or_default()
    }
}

/// Reads `args`, Codex's arguments, or says why Codex is not to be started
/// with them.
///
/// An unknown option is refused, since the word after it may be its value or
/// a subcommand. So that no misreading grants a continued session anything,
/// a word `resume` or `fork` counts as the subcommand wherever it is before
/// `--`.
pub fn parse(args: &[impl AsRef<str>]) -> Result<Launch, String> {
    let table = Table::known();
    // Codex takes no `--` for the value of an option.
    let args = args
        .split(|arg| arg.as_ref() == "--")
        .next()
        .unwrap_or_default();
    let mut launch = Launch {
        new: !args
            .iter()
            .any(|arg| matches!(arg.as_ref(), "resume" | "fork")),
        markers: false,
        profiles: Vec::new(),
    };
    let mut level = Level::Top;
    // Whether the words up to the next option are more values of --image.
    let mut images = false;
    let mut words = args.iter().map(AsRef::as_ref);
    while let Some(word) = words.next() {
        if let Some(option) = word.strip_prefix("--") {
            let (name, value) = match option.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (option, None),
            };
            images = takes_value(&table, name, word)? && launch.option(name, value, &mut words);
        } else if let Some(letters) = word.strip_prefix('-').filter(|rest| !rest.is_empty()) {
            images = false;
            for (at, letter) in letters.char_indices() {
                let long = &table.0["short"][letter.to_string()];
                let name = long.as_str().unwrap_or_default();
                if takes_value(&table, name, &format!("-{letter}"))? {
                    let rest = &letters[at + letter.len_utf8()..];
                    let value = Some(rest).filter(|rest| !rest.is_empty());
                    let value = value.map(|value| value.strip_prefix('=').unwrap_or(value));
                    images = launch.option(name, value, &mut words);
                    break;
                }
            }
        } else if !images {
            level = subcommand(&table, level, word)?;
        }
    }
    Ok(launch)
}

impl Launch {
    /// Takes in the option `name` with its value: the one it came with, or
    /// the next of `words`. Returns whether words that follow are values of
    /// it too, as with `--image` when none came with it.
    fn option<'a>(
        &mut self,
        name: &str,
        with: Option<&'a str>,
        words: &mut impl Iterator<Item = &'a str>,
    ) -> bool {
        let value = with.or_else(|| words.next()).unwrap_or_default();
        match name {
            "config" => {
                let key = value.split('=').next().unwrap_or_default();
                self.markers |= key.trim() == MARKERS;
            }
            "profile" => self.profiles.push(value.to_owned()),
            _ => {}
        }
        name == "image" && with.is_none()
    }
}

/// Whether the option `name`, given as `shown`, takes a value. Refuses one
/// that starts the session elsewhere, and one that Codex does not have,
/// unless its value comes with it: then the next word is none.
fn takes_value(table: &Table, name: &str, shown: &str) -> Result<bool, String> {
    if table.has("elsewhere", name) {
        return Err(match name {
            "cd" => format!(
                "-C and --cd start Codex in another directory than the one {NAME} codex checks; \
                 cd there and run it again"
            ),
            "worktree" => format!(
                "--worktree starts Codex in a checkout {NAME} codex has not checked; \
                 run it in that checkout instead"
            ),
            _ => format!(
                "--{name} runs the session outside this machine or on another server, \
                 where {NAME} codex can check nothing; run codex directly"
            ),
        });
    }
    if table.has("values", name) {
        return Ok(true);
    }
    let long = shown.starts_with("--");
    if table.has("flags", name) || long && shown.contains('=') {
        return Ok(false);
    }
    let version = table.version();
    let advice = match long {
        true => format!("; give it as {shown}=<value> if it takes one"),
        false => String::new(),
    };
    Err(format!(
        "{shown} is no option of codex-cli {version}, whose options {NAME} codex knows, \
         so it cannot tell whether the next argument is its value{advice}"
    ))
}

/// The level after `word`, a subcommand or part of a prompt.
fn subcommand(table: &Table, level: Level, word: &str) -> Result<Level, String> {
    Ok(match (level, word) {
        (Level::Top, "exec" | "e") => Level::Exec,
        (Level::Top | Level::Exec, "resume" | "fork") | (Level::Exec, "review") => Level::Inner,
        (Level::Exec, "help") => return Err("run codex exec help directly".to_owned()),
        (Level::Top, _) if table.has("subcommands", word) => {
            return Err(format!(
                "{NAME} codex starts sessions; run codex {word} directly"
            ));
        }
        _ => level,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn read(args: &[&str]) -> Result<Launch, String> {
        parse(args)
    }

    #[track_caller]
    fn is_new(new: bool, args: &[&str]) {
        assert_eq!(read(args).unwrap().new, new, "{args:?}");
    }

    #[track_caller]
    fn refused(args: &[&str], why: &str) {
        let error = read(args).unwrap_err();
        assert!(error.contains(why), "{args:?}: {error}");
    }

    #[test]
    fn a_session_is_new_unless_it_is_resumed_or_forked() {
        for args in [
            &[][..],
            &["-m", "o3", "fix it"],
            &["-c", "x=1", "exec", "--json", "go"],
            &["e", "go"],
            &["exec", "review", "--commit", "abc"],
            &["exec", "review", "--uncommitted"],
            &["--help"],
        ] {
            is_new(true, args);
        }
        for args in [
            &["resume", "--last"][..],
            &["fork", "id"],
            &["exec", "resume", "--last"],
            &["exec", "fork", "id", "go"],
            &["exec", "fix bug", "resume", "--last"],
        ] {
            is_new(false, args);
        }
    }

    #[test]
    fn resume_or_fork_counts_anywhere_before_the_separator() {
        is_new(false, &["-m", "fork"]);
        is_new(false, &["-i", "a.png", "resume"]);
        is_new(true, &["exec", "--", "resume"]);
        is_new(true, &["--", "-C"]);
    }

    /// Each as codex-cli 0.179.0 read it (measured).
    #[test]
    fn an_image_option_alone_takes_words_up_to_the_next_option() {
        is_new(true, &["-i", "a.png", "b.png", "login"]);
        is_new(true, &["--image", "a.png", "-", "login"]);
        is_new(true, &["exec", "-i", "a.png", "-", "help"]);
        refused(&["-i", "a.png", "-m", "o3", "login"], "codex login");
        for one in ["-ia.png", "-i=a.png", "--image=a.png"] {
            refused(&[one, "login"], "codex login");
            refused(&[one, "b.png", "login"], "codex login");
            refused(&["exec", one, "help"], "codex exec help");
        }
    }

    #[test]
    fn a_config_option_that_sets_the_markers_is_noticed() {
        for args in [
            &["-c", "project_root_markers=[]"][..],
            &["-cproject_root_markers=[]"],
            &["-c=project_root_markers=[]"],
            &["--config=project_root_markers = []"],
            &["exec", "--config", "project_root_markers=[]"],
        ] {
            assert!(read(args).unwrap().markers, "{args:?}");
        }
        for args in [
            &["-c", "model=o3"][..],
            &["-m", "project_root_markers=[]"],
            &["--", "-c", "project_root_markers=[]"],
        ] {
            assert!(!read(args).unwrap().markers, "{args:?}");
        }
    }

    #[test]
    fn profiles_are_collected_at_every_level() {
        for (args, profiles) in [
            (&["-p", "a"][..], &["a"][..]),
            (&["-pa"], &["a"]),
            (&["-p=a"], &["a"]),
            (&["--profile", "a"], &["a"]),
            (&["--profile=a"], &["a"]),
            (&["exec", "-pa", "go"], &["a"]),
            (&["-p", "a", "exec", "--profile", "b", "go"], &["a", "b"]),
            (&["resume", "-p", "w", "--last"], &["w"]),
            (&["exec", "-p", "w", "fork", "id"], &["w"]),
            (&["-m", "o3", "--", "-p", "x"], &[]),
        ] {
            assert_eq!(read(args).unwrap().profiles, profiles, "{args:?}");
        }
    }

    #[test]
    fn another_subcommand_is_refused() {
        for name in [
            "login",
            "app",
            "agents",
            "review",
            "help",
            "tcp-tunnel",
            "apply",
            "a",
            "cloud-tasks",
        ] {
            refused(&[name], &format!("run codex {name} directly"));
        }
        refused(&["a prompt", "mcp"], "codex mcp");
        refused(&["exec", "help"], "codex exec help");
        is_new(true, &["exec", "login"]);
    }

    #[test]
    fn a_session_elsewhere_is_refused_in_every_form() {
        for args in [
            &["-C", "x"][..],
            &["-Cx"],
            &["--cd", "x"],
            &["--cd=x"],
            &["-hC", "x"],
            &["exec", "-C", "x"],
            &["resume", "--cd=x"],
        ] {
            refused(args, "-C and --cd");
        }
        refused(&["exec", "--worktree"], "--worktree");
        refused(&["--remote", "ws://h:1"], "--remote");
        refused(&["--remote=ws://h:1"], "--remote");
        refused(&["exec", "--cloud", "go"], "--cloud");
        // In the value of another option it is none.
        is_new(true, &["-mC", "go"]);
    }

    #[test]
    fn an_unknown_option_is_refused_without_its_value() {
        let error = read(&["--new-flag", "go"]).unwrap_err();
        for part in ["--new-flag=<value>", "codex-cli 0."] {
            assert!(error.contains(part), "{error}");
        }
        refused(&["-x"], "-x is no option");
        refused(&["-é"], "-é is no option");
        refused(&["-=x"], "-= is no option");
        is_new(true, &["--new=1", "go"]);
        // Hidden aliases, and options newer than the Python version's table.
        is_new(true, &["--yolo", "--not-so-yolo", "go"]);
        is_new(true, &["exec", "--no-subagents", "--env", "exec", "go"]);
    }

    #[test]
    fn the_table_names_each_option_once() {
        let table: Value = loads_text(TABLE).unwrap();
        let mut options = HashSet::new();
        for list in ["values", "flags", "elsewhere"] {
            for name in table[list].as_array().unwrap() {
                assert!(options.insert(name.as_str().unwrap()), "{name}");
            }
        }
        for name in table["short"].as_object().unwrap().values() {
            assert!(options.contains(name.as_str().unwrap()), "{name}");
        }
    }
}

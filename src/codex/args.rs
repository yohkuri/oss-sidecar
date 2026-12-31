//! Codex's command line, read as far as it takes to tell whether the session
//! it starts is a new one in this directory.
//!
//! An option that is not named here goes to Codex as it is, so that a newer
//! Codex takes its new options. Whether the word after one is its value is not
//! known then, and such a word is never taken for a subcommand.

use crate::NAME;
use crate::codex::trust::MARKERS;

/// How to start Codex itself with what `codex` refuses: with `command`, past
/// the shell function that the README has call this command.
pub const DIRECTLY: &str = "run with the same arguments: command codex";

/// The one-letter options whose value may follow in the same word, whose
/// letters are then no options.
const WITH_VALUE: &str = "acimops";

/// The top-level subcommands, hidden ones and aliases included, that start no
/// session here. Codex no longer has `apply` and `cloud`, but an older one
/// would run them.
const SUBCOMMANDS: [&str; 31] = [
    "a",
    "agents",
    "app",
    "app-server",
    "apply",
    "archive",
    "cloud",
    "cloud-tasks",
    "completion",
    "debug",
    "delete",
    "doctor",
    "exec-server",
    "execpolicy",
    "features",
    "git-credential",
    "help",
    "login",
    "logout",
    "mcp",
    "migrate-nfs-db",
    "migrate-rollouts",
    "plugin",
    "queue",
    "remote-control",
    "responses-api-proxy",
    "review",
    "sandbox",
    "tcp-tunnel",
    "unarchive",
    "update",
];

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

/// Reads `args`, Codex's arguments, or says why Codex is not to be started
/// with them.
///
/// So that no misreading grants a continued session anything, a word `resume`
/// or `fork` counts as the subcommand wherever it is before `--`.
pub fn parse(args: &[impl AsRef<str>]) -> Result<Launch, String> {
    // Codex takes no `--` for the value of an option.
    let args = args
        .split(|arg| arg.as_ref() == "--")
        .next()
        .unwrap_or_default();
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    let mut launch = Launch {
        new: !args.iter().any(|arg| matches!(*arg, "resume" | "fork")),
        markers: false,
        profiles: Vec::new(),
    };
    let mut inner = false;
    // Whether the word may be the value of the option before it.
    let mut value = false;
    for (at, word) in args.iter().enumerate() {
        let next = args.get(at + 1).copied().unwrap_or_default();
        if let Some(option) = word.strip_prefix("--") {
            value = !option.contains('=');
            let (name, given) = option.split_once('=').unwrap_or((option, next));
            launch.option(name, given)?;
        } else if let Some(letters) = word.strip_prefix('-').filter(|rest| !rest.is_empty()) {
            value = launch.letters(letters, next)?;
        } else {
            // Also after an option, which may take none. The words after it
            // are its own.
            inner |= matches!(*word, "exec" | "e" | "resume" | "fork");
            if !inner && !value && SUBCOMMANDS.contains(word) {
                return Err(format!(
                    "{NAME} codex starts sessions; for codex {word}, {DIRECTLY}"
                ));
            }
            value = false;
        }
    }
    Ok(launch)
}

impl Launch {
    /// Takes in the one-letter options `letters`, which `next` follows.
    /// Returns whether that may be the value of the last one.
    fn letters(&mut self, letters: &str, next: &str) -> Result<bool, String> {
        for (at, letter) in letters.char_indices() {
            let rest = &letters[at + letter.len_utf8()..];
            let given = match rest {
                "" => next,
                rest => rest.strip_prefix('=').unwrap_or(rest),
            };
            match letter {
                'C' => self.option("cd", given)?,
                'c' => self.option("config", given)?,
                'p' => self.option("profile", given)?,
                _ => {}
            }
            if !rest.is_empty() && (WITH_VALUE.contains(letter) || rest.starts_with('=')) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Takes in the option `name`, whose value is `value` if it takes one, or
    /// refuses one that starts the session elsewhere.
    fn option(&mut self, name: &str, value: &str) -> Result<(), String> {
        match name {
            "config" => {
                let key = value.split('=').next().unwrap_or_default();
                self.markers |= key.trim() == MARKERS;
            }
            "profile" => self.profiles.push(value.to_owned()),
            "cd" => {
                return Err(format!(
                    "-C and --cd start Codex in another directory than the one {NAME} codex \
                     checks; cd there and run it again"
                ));
            }
            "worktree" => {
                return Err(format!(
                    "--worktree starts Codex in a checkout {NAME} codex has not checked; \
                     run it in that checkout instead"
                ));
            }
            // Codex no longer has `--cloud`.
            "cloud" | "remote" => {
                return Err(format!(
                    "--{name} runs the session outside this machine or on another server, \
                     where {NAME} codex can check nothing; {DIRECTLY}"
                ));
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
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

    /// Codex takes the words up to the next option for more images, where this
    /// takes them for a subcommand: refused in vain, never granted in error.
    #[test]
    fn only_the_first_word_after_an_option_may_be_its_value() {
        is_new(true, &["-i", "login"]);
        is_new(true, &["--image", "login"]);
        refused(&["-i", "a.png", "login"], "codex login");
        for one in ["-ia.png", "-i=a.png", "--image=a.png"] {
            refused(&[one, "login"], "codex login");
        }
        is_new(true, &["exec", "-i", "a.png", "b.png", "login"]);
        is_new(true, &["--oss", "exec", "review"]);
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
            let how = format!("for codex {name}, run with the same arguments: command codex");
            refused(&[name], &how);
        }
        refused(&["a prompt", "mcp"], "codex mcp");
        is_new(true, &["exec", "login"]);
        is_new(true, &["exec", "help"]);
        // The prompt of a session that goes on.
        is_new(false, &["resume", "id", "review"]);
        is_new(false, &["fork", "id", "help"]);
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
    fn an_option_not_named_here_goes_to_codex() {
        for args in [
            &["--new-flag", "go"][..],
            &["--new-flag", "login"],
            &["--new=1", "go"],
            &["-x"],
            &["-é"],
            &["-x=C", "go"],
            &["exec", "--effort", "high", "go"],
            &["--yolo", "--not-so-yolo", "go"],
        ] {
            is_new(true, args);
        }
        // What is known beside it still counts.
        is_new(false, &["--new-flag", "resume"]);
        refused(&["--new-flag", "-C", "x"], "-C and --cd");
        refused(&["-xC", "x"], "-C and --cd");
        assert!(
            read(&["--new-flag", "-c", "project_root_markers=[]"])
                .unwrap()
                .markers
        );
        assert_eq!(read(&["-xp", "w"]).unwrap().profiles, ["w"]);
    }
}

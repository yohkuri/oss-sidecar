//! The POSIX sh preludes inside registered hook commands: Python's
//! `prelude`.
//!
//! An agent's starts the tool wherever it is there. Git's starts it only for a
//! clone with a link, or with an ownership record that is left without one.
//! tests/registration.json pins the strings, since `doctor`
//! compares the registered commands with those written here, and Codex trusts a
//! hook by its command. See "Hooks: one global dispatcher" and "guard" in
//! docs/design.md.

use serde_json::{Value, json};

use crate::agents::{Agent, Hook};
use crate::base::posix_path::{below, join};
use crate::base::shlex::{is_separator, quote, split};

/// The key of the clone's own Git config that links it to its sidecar.
pub const STORE_KEY: &str = "oss-sidecar.store";

/// Where a worktree's ownership record is, under its Git directory.
pub const RECORD_PATH: &str = "oss-sidecar/owned.json";

/// The Git hooks that run the guard, in the order `setup git` prints them.
pub const GUARD_EVENTS: [&str; 4] = ["pre-commit", "pre-merge-commit", "commit-msg", "pre-push"];

/// The start of the name of each config-based hook that `setup git` prints.
pub const GUARD_HOOK_PREFIX: &str = "oss-sidecar-";

/// `word`, an executable of a registered command, with the home directory
/// at its start as [`word`](fn@word) writes it.
fn expand_home(word: &str, home: &str) -> String {
    let rest = word.strip_prefix("$HOME/");
    rest.map_or_else(|| word.to_owned(), |rest| join(home, rest))
}

/// `exe` as one shell word. A path under `home`, the home directory, is
/// written from $HOME, so the same snippet works for any user name.
pub fn word(exe: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    match below(exe, home) {
        Some(rest) if !home.is_empty() => format!("\"$HOME\"/{}", quote(rest)),
        _ => quote(exe).into_owned(),
    }
}

/// Both ways that `setup` writes `exe`: from $HOME, and in full where HOME
/// was empty or unset, which runs whatever HOME is.
pub fn words(exe: &str, home: &str) -> [String; 2] {
    [word(exe, home), word(exe, "")]
}

/// The command to register for one agent event, with `exe` the executable
/// as [`word`] writes it. It starts the tool everywhere, which finds by itself
/// whether what the call is about is linked: a file that a tool wrote may be
/// in another repository than the session.
///
/// A missing executable exits 0 here, since a nonzero exit is not neutral
/// to the agents. The tool itself is started with `exec`, so the agent's
/// timeout reaches it and not only the shell.
pub fn agent(agent: Agent, event: &str, exe: &str) -> String {
    format!(
        "[ -x {exe} ] || exit 0; exec {exe} hook {} {}",
        agent.name(),
        quote(event)
    )
}

/// What to register for `hook` of an agent, with `exe` the executable as
/// [`word`] writes it.
pub fn handler(agent: Agent, hook: &Hook, exe: &str) -> Value {
    json!({
        "type": "command",
        "command": self::agent(agent, hook.event, exe),
        "timeout": hook.timeout(),
    })
}

/// The executable that `command`, registered for one agent event, runs as its
/// hook, whether or not it is what [`agent`] writes: `<exe> hook <agent>
/// <event>` anywhere in it, whatever the shell reads after that. None when it
/// runs none.
pub fn agent_exe(command: &str, agent: Agent, event: &str, home: &str) -> Option<String> {
    let words = split(command)?;
    let mut runs = words.windows(4);
    let run = runs.find(|w| w[1..] == ["hook", agent.name(), event] && !is_separator(&w[0]))?;
    Some(expand_home(&run[0], home))
}

/// The command for a config-based Git hook (`hook.<name>.command`), with
/// `exe` the executable as [`word`] writes it.
///
/// It runs the guard in a clone with a link or with any ownership record,
/// so a partial `unlink` leaves the guard on, and otherwise exits 0, as it
/// does when Git cannot name the common directory (D22). Git runs a command
/// with arguments as `sh -c '<command> "$@"'`, so the body is a function
/// and the appended arguments become the function's. Git does not tell a
/// config-based hook its event, so each event gets its own command.
///
/// Unlike [`agent`]'s, it does not look for a missing executable: what the
/// guard cannot check stops there.
pub fn git_guard(hook: &str, exe: &str) -> String {
    let run = format!("exec {exe} guard {} \"$@\"", quote(hook));
    let record = quote(RECORD_PATH);
    format!(
        "oss_sidecar_guard() {{ \
         d=$(git rev-parse --git-common-dir 2>/dev/null) || exit 0; \
         if git config --local --get {STORE_KEY} >/dev/null 2>&1; then {run}; fi; \
         for f in \"$d\"/{record} \"$d\"/worktrees/*/{record}; do \
         [ -e \"$f\" ] && {run}; \
         done; exit 0; }}; oss_sidecar_guard"
    )
}

/// The executable that `command`, registered in Git, runs as the guard,
/// whether or not it is what [`git_guard`] writes: `<exe> guard <hook>`
/// anywhere in it, for any hook. None when it runs none.
pub fn git_guard_exe(command: &str, home: &str) -> Option<String> {
    let words = split(command)?;
    let mut runs = words.windows(3);
    let run = runs.find(|w| {
        w[1] == "guard" && GUARD_EVENTS.contains(&w[2].as_str()) && !is_separator(&w[0])
    })?;
    Some(expand_home(&run[0], home))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::process::{Command, Output, Stdio};

    use super::*;
    use crate::base::posix_path::dirname;
    use crate::base::testdir::{TestDir, executable, file};
    use crate::git::Call;
    use crate::git::fixture::{Fixture, IDENTITY};

    /// A new repository, and beside it a fake tool that logs each call's
    /// arguments and standard input as one line.
    struct Hooks {
        repo: Fixture,
        tmp: TestDir,
        exe: String,
    }

    impl Hooks {
        fn new() -> Hooks {
            let repo = Fixture::repo();
            let tmp = TestDir::new();
            std::fs::create_dir(format!("{}/bin", tmp.path())).unwrap();
            let exe = format!("{}/bin/fake sidecar", tmp.path());
            let log = quote(&format!("{}/calls.log", tmp.path())).into_owned();
            let body =
                format!("#!/bin/sh\nprintf '%s|' \"$@\" >> {log}\ncat >> {log}\necho >> {log}\n");
            executable(&exe, &body, 0o755);
            Hooks { repo, tmp, exe }
        }

        /// The fake tool as a registered command writes it.
        fn word(&self) -> String {
            word(&self.exe, "")
        }

        fn calls(&self) -> Vec<String> {
            let log = std::fs::read_to_string(format!("{}/calls.log", self.tmp.path()));
            log.map_or_else(
                |_| Vec::new(),
                |log| log.lines().map(String::from).collect(),
            )
        }

        fn link(&self) {
            self.repo
                .setup(&["config", "--local", STORE_KEY, "/somewhere"]);
        }

        /// `program` to run in `cwd` with the fixture's environment alone.
        fn command(&self, program: &str, cwd: &str) -> Command {
            let mut command = Command::new(program);
            command
                .current_dir(cwd)
                .env_clear()
                .envs(self.repo.env.iter().map(|(k, v)| (k, v)));
            command
        }

        /// `command` run by `sh` in `cwd`, as an agent runs it.
        fn hook(&self, command: &str, cwd: &str) -> Output {
            let mut sh = self.command("/bin/sh", cwd);
            sh.args(["-c", command]);
            run_with_input(sh, b"{\"x\":1}")
        }
    }

    #[test]
    fn a_registered_command_names_its_executable() {
        let exe = |command: &str| agent_exe(command, Agent::Codex, "Stop", "/home/me");
        let mine = Some("/home/me/bin/x y".to_owned());
        for word in [
            word("/home/me/bin/x y", "/home/me"),
            "'/home/me/bin/x y'".to_owned(),
        ] {
            assert_eq!(exe(&agent(Agent::Codex, "Stop", &word)), mine);
        }
        // Changed by hand.
        let logged = agent(Agent::Codex, "Stop", "/x") + " 2>> /tmp/log";
        assert_eq!(exe(&logged).as_deref(), Some("/x"));
        for more in [
            "; exit 0",
            ";exit 0",
            "&& echo",
            ">>/tmp/log",
            "</dev/null",
            " | cat",
        ] {
            let command = format!("/x hook codex Stop{more}");
            assert_eq!(exe(&command).as_deref(), Some("/x"), "{command}");
        }
        for command in [
            "/x hook codex Stopped",
            "/x hook codex 'Stop;x'",
            r"/x hook codex Stop\;x",
            "/x hook claude Stop",
            "/x hook codex PostToolUse",
            "hook codex Stop",
            "true;hook codex Stop",
            "echo 'unbalanced",
        ] {
            assert_eq!(exe(command), None, "{command}");
        }
    }

    #[test]
    fn a_registered_git_hook_names_its_executable() {
        let exe = |command: &str| git_guard_exe(command, "/home/me");
        for path in ["/home/me/bin/x y", "/opt/side\ncar", "/opt/it's;x"] {
            let command = git_guard("pre-commit", &word(path, "/home/me"));
            assert_eq!(exe(&command).as_deref(), Some(path));
        }
        // By hand.
        let by_hand = "true && sidecar guard pre-commit \"$@\" || exit 1";
        assert_eq!(exe(by_hand).as_deref(), Some("sidecar"));
        for command in [
            "guard pre-commit",
            "true;guard pre-commit",
            "/x guard post-commit",
            "/x guard",
            "/x guard pre-commit 'unbalanced",
        ] {
            assert_eq!(exe(command), None, "{command}");
        }
    }

    fn run_with_input(mut command: Command, input: &[u8]) -> Output {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // One that starts nothing may exit before it reads.
        if let Err(e) = child.stdin.take().unwrap().write_all(input) {
            assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe, "{e}");
        }
        child.wait_with_output().unwrap()
    }

    #[test]
    fn the_tool_gets_the_arguments_and_input() {
        let h = Hooks::new();
        let command = agent(Agent::Codex, "PostToolUse", &h.word());
        h.hook(&command, h.repo.path());
        assert_eq!(h.calls(), ["hook|codex|PostToolUse|{\"x\":1}"]);
    }

    #[test]
    fn a_missing_executable_exits_0() {
        let h = Hooks::new();
        let plain = format!("{}/bin/plain", h.tmp.path());
        file(&plain, 0o644);
        for exe in [plain, format!("{}/bin/missing", h.tmp.path())] {
            let command = agent(Agent::Codex, "Stop", &word(&exe, ""));
            let out = h.hook(&command, h.repo.path());
            assert_eq!((out.status.code(), out.stdout), (Some(0), vec![]), "{exe}");
        }
    }

    #[test]
    fn the_tool_replaces_the_shell() {
        // The agent's timeout kills the process it started; that must be
        // the tool, not a shell around it.
        let h = Hooks::new();
        executable(&h.exe, "#!/bin/sh\necho $$\n", 0o755);
        let mut sh = h.command("/bin/sh", h.repo.path());
        sh.args(["-c", &agent(Agent::Codex, "Stop", &h.word())])
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let child = sh.spawn().unwrap();
        let pid = child.id();
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            String::from_utf8(out.stdout).unwrap().trim(),
            pid.to_string()
        );
    }

    /// Commits a change with the guard registered for pre-commit and
    /// commit-msg, which must succeed.
    fn commit_with_guard(h: &Hooks) {
        std::fs::write(format!("{}/file.txt", h.repo.path()), "change").unwrap();
        h.repo.setup(&["add", "file.txt"]);
        let mut args = IDENTITY.to_vec();
        let settings: Vec<String> = ["pre-commit", "commit-msg"]
            .iter()
            .flat_map(|event| {
                [
                    format!("hook.g-{event}.event={event}"),
                    format!("hook.g-{event}.command={}", git_guard(event, &h.word())),
                ]
            })
            .collect();
        for setting in &settings {
            args.extend(["-c", setting]);
        }
        args.extend(["commit", "-q", "-m", "change"]);
        let committed = h.repo.git().run(&args, h.repo.path(), Call::CHECKED);
        committed.unwrap_or_else(|e| panic!("{e}"));
    }

    #[test]
    fn the_guard_passes_an_unlinked_repository_without_the_tool() {
        let h = Hooks::new();
        commit_with_guard(&h);
        assert!(h.calls().is_empty());
    }

    #[test]
    fn the_guard_runs_with_a_link_and_gets_the_hook_arguments() {
        let h = Hooks::new();
        // A clone with history, as well as a new one.
        h.repo.commit();
        h.link();
        commit_with_guard(&h);
        let calls = h.calls();
        assert_eq!(calls[0], "guard|pre-commit|");
        assert!(
            calls[1].starts_with("guard|commit-msg|") && calls[1].ends_with("COMMIT_EDITMSG|"),
            "{calls:?}"
        );
    }

    #[test]
    fn the_guard_runs_with_only_a_worktree_record() {
        let h = Hooks::new();
        h.repo.commit();
        let wt = format!("{}/wt", h.tmp.path());
        h.repo.setup(&["worktree", "add", "-q", "-b", "topic", &wt]);
        let record = format!("{}/{RECORD_PATH}", h.repo.git().git_dir(&wt).unwrap());
        std::fs::create_dir_all(dirname(&record)).unwrap();
        std::fs::write(
            &record,
            r#"{"version": 1, "items": [{"path": "GEMINI.md"}]}"#,
        )
        .unwrap();
        commit_with_guard(&h);
        let calls = h.calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0], "guard|pre-commit|");
        assert!(calls[1].starts_with("guard|commit-msg|"), "{calls:?}");
    }

    #[test]
    fn a_path_under_home_is_written_from_home() {
        let home = "/home/u";
        assert_eq!(
            word("/home/u/my bin/sidecar", home),
            "\"$HOME\"/'my bin/sidecar'"
        );
        assert_eq!(word("/home/u/bin/x", "/home/u/"), "\"$HOME\"/bin/x");
        assert_eq!(word("/opt/bin/sidecar", home), "/opt/bin/sidecar");
        assert_eq!(word("/home/ux/sidecar", home), "/home/ux/sidecar");
        assert_eq!(word("/home/u", home), "/home/u");
        // A home of / is no prefix: every path would be under it.
        assert_eq!(word("/bin/x", "/"), "/bin/x");
        assert_eq!(word("/bin/x", ""), "/bin/x");
    }
}

//! The POSIX sh preludes inside registered hook commands: Python's
//! `prelude`.
//!
//! An unlinked repository never starts the tool: the prelude asks Git for
//! the link and exits 0 when there is none. The strings match Python's byte
//! for byte but for the executable, since `doctor` compares the registered
//! commands with them and Codex trusts a hook by its command (D7). See
//! "Hooks: one global dispatcher" and "guard" in docs/design.md.

use std::fs;

use rustix::fs::Access;
use serde_json::{Value, json};

use crate::agents::{self, Agent};
use crate::base::posix_path::{below, join};
use crate::base::shlex::{quote, split};

/// Git's variables that choose the repository, the config or the objects
/// it reads: Python's `git_env.REPO_ENV`. The agent's environment must not
/// choose the repository the lookup reads.
pub const REPO_ENV: [&str; 15] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// The key of the clone's own Git config that links it to its sidecar.
pub const STORE_KEY: &str = "oss-sidecar.store";

/// Where a worktree's ownership record is, under its Git directory.
pub const RECORD_PATH: &str = "oss-sidecar/owned.json";

/// The Git arguments that succeed only in a linked clone.
fn lookup() -> String {
    format!("config --local --get {STORE_KEY} >/dev/null 2>&1")
}

/// Git without the agent's repository variables. `env -u`, not `unset`:
/// Codex may run the command through $SHELL, which may be fish, and fish has
/// no `unset`.
fn git() -> String {
    let mut git = String::from("env");
    for name in REPO_ENV {
        git += " -u ";
        git += name;
    }
    git + " git"
}

/// Whether `path` is a file that may be run: what a registered command
/// needs.
pub fn executable_file(path: &str) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file())
        && rustix::fs::access(path, Access::EXEC_OK).is_ok()
}

/// `word`, a path, as the shell expands the home directory at its start.
fn expand_home(word: &str, home: &str) -> String {
    let starts = ["$HOME/", "${HOME}/", "~/"];
    let rest = starts.iter().find_map(|start| word.strip_prefix(start));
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

/// The command to register for one agent event, with `exe` the executable
/// as [`word`] writes it.
///
/// Claude Code's working directory follows the model's `cd`, so its
/// prelude also looks in CLAUDE_PROJECT_DIR. Antigravity runs hooks in the
/// directory of hooks.json and names the workspace only in the payload, so
/// its prelude always starts the tool.
///
/// A missing executable exits 0 here, since a nonzero exit is not neutral
/// to the agents. The tool itself is started with `exec`, so the agent's
/// timeout reaches it and not only the shell.
pub fn agent(agent: Agent, event: &str, exe: &str) -> String {
    let run = format!(
        "[ -x {exe} ] || exit 0; exec {exe} hook {} {}",
        agent.name(),
        quote(event)
    );
    let (git, lookup) = (git(), lookup());
    match agent {
        Agent::Claude => format!(
            "{git} {lookup} || {{ [ -n \"${{CLAUDE_PROJECT_DIR:-}}\" ] && \
             {git} -C \"$CLAUDE_PROJECT_DIR\" {lookup}; }} || exit 0; {run}"
        ),
        Agent::Codex => format!("{git} {lookup} || exit 0; {run}"),
        Agent::Antigravity => run,
    }
}

/// The hook to register for one agent event, with `exe` the executable as
/// [`word`] writes it.
pub fn handler(agent: Agent, event: &str, exe: &str) -> Value {
    json!({
        "type": "command",
        "command": self::agent(agent, event, exe),
        "timeout": agents::timeout(event),
    })
}

/// The executable that `command`, registered for one agent event, runs as
/// [`agent`] writes it: `<exe> hook <agent> <event>` at its end. None when it
/// is not that hook.
pub fn agent_exe(command: &str, agent: Agent, event: &str, home: &str) -> Option<String> {
    let words = split(command).ok()?;
    let [.., exe, hook, name, last] = &words[..] else {
        return None;
    };
    let ours = hook == "hook" && name == agent.name() && last == event;
    ours.then(|| expand_home(exe, home))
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
pub fn git_guard(hook: &str, exe: &str) -> String {
    let run = format!("exec {exe} guard {} \"$@\"", quote(hook));
    let record = quote(RECORD_PATH);
    format!(
        "oss_sidecar_guard() {{ \
         d=$(git rev-parse --git-common-dir 2>/dev/null) || exit 0; \
         if git {}; then {run}; fi; \
         for f in \"$d\"/{record} \"$d\"/worktrees/*/{record}; do \
         [ -e \"$f\" ] && {run}; \
         done; exit 0; }}; oss_sidecar_guard",
        lookup()
    )
}

/// The body of a file-based hook, which passes its own arguments.
pub fn git_guard_script(hook: &str, exe: &str) -> String {
    format!("{} \"$@\"", git_guard(hook, exe))
}

/// A pre-push script that runs a renamed pre-push hook first, with the same
/// standard input as the guard.
pub fn chained_pre_push(exe: &str) -> String {
    const COPY: &str = r#"in=$(mktemp) || exit
cat >"$in" && "$(dirname "$0")"/pre-push.orig "$@" <"$in" || {
    s=$?
    rm -f "$in"
    exit "$s"
}
exec <"$in"
rm -f "$in"
"#;
    COPY.to_owned() + &git_guard_script("pre-push", exe)
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::process::{Command, Output, Stdio};

    use super::*;
    use crate::base::posix_path::dirname;
    use crate::base::testdir::{TestDir, executable, file};
    use crate::git::Call;
    use crate::git::fixture::Fixture;
    use crate::modules::guard;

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

        /// `command` run by `sh` with `flag` in `cwd`, as an agent runs it,
        /// with the fixture's environment and `env` besides.
        fn run(&self, flag: &str, command: &str, cwd: &str, env: &[(&str, &str)]) -> Output {
            let mut sh = self.command("/bin/sh", cwd);
            sh.args([flag, command]).envs(env.iter().copied());
            run_with_input(sh, b"{\"x\":1}")
        }

        fn hook(&self, command: &str, cwd: &str, env: &[(&str, &str)]) -> Output {
            self.run("-c", command, cwd, env)
        }
    }

    #[test]
    fn a_registered_command_names_its_executable() {
        let exe = |command: &str| agent_exe(command, Agent::Codex, "Stop", "/home/me");
        let mine = Some("/home/me/bin/x y".to_owned());
        for word in [
            word("/home/me/bin/x y", "/home/me"),
            "'/home/me/bin/x y'".to_owned(),
            "~/'bin/x y'".to_owned(),
            "${HOME}/'bin/x y'".to_owned(),
        ] {
            assert_eq!(exe(&agent(Agent::Codex, "Stop", &word)), mine);
        }
        for command in [
            "/x hook claude Stop",
            "/x hook codex PostToolUse",
            "/x hook codex Stop more",
            "hook codex Stop",
            "echo 'unbalanced",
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
        // A prelude that starts nothing may exit before it reads.
        if let Err(e) = child.stdin.take().unwrap().write_all(input) {
            assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe, "{e}");
        }
        child.wait_with_output().unwrap()
    }

    #[test]
    fn codex_in_an_unlinked_repository_starts_nothing() {
        let h = Hooks::new();
        let out = h.hook(
            &agent(Agent::Codex, "SessionStart", &h.word()),
            h.repo.path(),
            &[],
        );
        assert_eq!((out.status.code(), out.stdout), (Some(0), vec![]));
        assert!(h.calls().is_empty());
    }

    #[test]
    fn codex_in_a_linked_repository_passes_the_arguments_and_input() {
        let h = Hooks::new();
        h.link();
        h.hook(
            &agent(Agent::Codex, "PostToolUse", &h.word()),
            h.repo.path(),
            &[],
        );
        assert_eq!(h.calls(), ["hook|codex|PostToolUse|{\"x\":1}"]);
    }

    #[test]
    fn a_global_config_or_the_agents_git_variables_make_no_link() {
        let mut h = Hooks::new();
        let global = format!("{}/gitconfig", h.tmp.path());
        h.repo.set_env("GIT_CONFIG_GLOBAL", &global);
        h.repo
            .setup(&["config", "--global", STORE_KEY, "/somewhere"]);
        let parameters = [("GIT_CONFIG_PARAMETERS", "'oss-sidecar.store=/x'")];
        h.hook(
            &agent(Agent::Codex, "Stop", &h.word()),
            h.repo.path(),
            &parameters,
        );
        // An inherited GIT_DIR names a linked repository; the lookup ignores
        // it.
        let linked = Hooks::new();
        linked.link();
        let git_dir = format!("{}/.git", linked.repo.path());
        let env = [("GIT_DIR", git_dir.as_str())];
        h.hook(&agent(Agent::Codex, "Stop", &h.word()), h.repo.path(), &env);
        assert!(h.calls().is_empty());
    }

    #[test]
    fn outside_any_repository_nothing_starts() {
        let h = Hooks::new();
        let out = h.hook(&agent(Agent::Codex, "Stop", &h.word()), h.tmp.path(), &[]);
        assert_eq!(out.status.code(), Some(0));
        assert!(h.calls().is_empty());
    }

    #[test]
    fn claude_looks_in_the_project_dir_too() {
        let h = Hooks::new();
        h.link();
        let command = agent(Agent::Claude, "Stop", &h.word());
        h.hook(&command, h.tmp.path(), &[("CLAUDE_PROJECT_DIR", "")]);
        assert!(h.calls().is_empty());
        h.hook(
            &command,
            h.tmp.path(),
            &[("CLAUDE_PROJECT_DIR", h.repo.path())],
        );
        assert_eq!(h.calls(), ["hook|claude|Stop|{\"x\":1}"]);
    }

    #[test]
    fn claude_runs_under_nounset() {
        let mut h = Hooks::new();
        h.repo.env.retain(|(k, _)| k != "CLAUDE_PROJECT_DIR");
        let command = agent(Agent::Claude, "Stop", &h.word());
        assert_eq!(
            h.run("-uc", &command, h.repo.path(), &[]).status.code(),
            Some(0)
        );
        let empty = [("CLAUDE_PROJECT_DIR", "")];
        assert_eq!(
            h.run("-uc", &command, h.repo.path(), &empty).status.code(),
            Some(0)
        );
        assert!(h.calls().is_empty());
    }

    #[test]
    fn antigravity_always_starts_the_tool() {
        let h = Hooks::new();
        h.hook(
            &agent(Agent::Antigravity, "PreInvocation", &h.word()),
            h.tmp.path(),
            &[],
        );
        assert_eq!(h.calls(), ["hook|antigravity|PreInvocation|{\"x\":1}"]);
    }

    #[test]
    fn a_missing_executable_exits_0() {
        let h = Hooks::new();
        h.link();
        let plain = format!("{}/bin/plain", h.tmp.path());
        file(&plain, 0o644);
        for exe in [plain, format!("{}/bin/missing", h.tmp.path())] {
            let out = h.hook(
                &agent(Agent::Codex, "Stop", &word(&exe, "")),
                h.repo.path(),
                &[],
            );
            assert_eq!((out.status.code(), out.stdout), (Some(0), vec![]), "{exe}");
        }
    }

    #[test]
    fn the_tool_replaces_the_shell() {
        // The agent's timeout kills the process it started; that must be
        // the tool, not a shell around it.
        let h = Hooks::new();
        h.link();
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

    /// Whether this Git runs hooks named in its config. The CI job pinned
    /// to the first Git that does sets REQUIRE_CONFIG_HOOKS, and the other
    /// jobs set it empty, so that there a Git without them fails the tests
    /// that need them.
    fn config_hooks(h: &Hooks) -> bool {
        let version = h.repo.git().version().unwrap();
        let runs = guard::supports_config_hooks(version);
        assert!(
            runs || std::env::var_os("REQUIRE_CONFIG_HOOKS").is_none_or(|v| v.is_empty()),
            "config-based hooks need Git 2.54, not {version:?}"
        );
        runs
    }

    /// Commits a change with the guard registered for pre-commit and
    /// commit-msg, which must succeed.
    fn commit_with_guard(h: &Hooks) {
        std::fs::write(format!("{}/file.txt", h.repo.path()), "change").unwrap();
        h.repo.setup(&["add", "file.txt"]);
        let mut args = vec!["-c", "user.name=t", "-c", "user.email=t@example.com"];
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
        if !config_hooks(&h) {
            return;
        }
        commit_with_guard(&h);
        assert!(h.calls().is_empty());
    }

    #[test]
    fn the_guard_runs_with_a_link_and_gets_the_hook_arguments() {
        let h = Hooks::new();
        if !config_hooks(&h) {
            return;
        }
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
        if !config_hooks(&h) {
            return;
        }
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
    fn a_chained_pre_push_gives_both_hooks_the_same_input_and_keeps_a_failure() {
        let h = Hooks::new();
        h.link();
        let hooks = format!("{}/hooks", h.tmp.path());
        std::fs::create_dir(&hooks).unwrap();
        let script = format!("{hooks}/pre-push");
        executable(
            &script,
            &format!("#!/bin/sh\n{}", chained_pre_push(&h.word())),
            0o755,
        );
        let orig = format!("{hooks}/pre-push.orig");
        let seen = quote(&format!("{}/orig.log", h.tmp.path())).into_owned();
        let body = |status| {
            format!("#!/bin/sh\nprintf '%s|' \"$@\" >> {seen}\ncat >> {seen}\nexit {status}\n")
        };
        executable(&orig, &body(0), 0o755);
        let refs = b"refs/heads/a 1 refs/heads/a 0\n";
        let push = || {
            let mut hook = h.command(&script, h.repo.path());
            hook.args(["origin", "url"]);
            run_with_input(hook, refs)
        };
        assert!(push().status.success());
        let seen_log = format!("{}/orig.log", h.tmp.path());
        let both = "origin|url|refs/heads/a 1 refs/heads/a 0\n";
        assert_eq!(std::fs::read_to_string(&seen_log).unwrap(), both);
        assert_eq!(
            h.calls(),
            [
                "guard|pre-push|origin|url|refs/heads/a 1 refs/heads/a 0",
                ""
            ]
        );
        // A failing hook stops the push with its status, before the guard.
        executable(&orig, &body(3), 0o755);
        assert_eq!(push().status.code(), Some(3));
        assert_eq!(h.calls().len(), 2);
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

    #[test]
    fn only_a_regular_file_that_may_be_run_is_executable() {
        let dir = TestDir::new();
        let path = |name: &str| format!("{}/{name}", dir.path());
        executable(&path("run"), "#!/bin/sh\n", 0o755);
        file(&path("plain"), 0o644);
        std::os::unix::fs::symlink(path("run"), path("link")).unwrap();
        assert!(executable_file(&path("run")));
        assert!(executable_file(&path("link")));
        assert!(!executable_file(&path("plain")));
        assert!(!executable_file(dir.path()));
        assert!(!executable_file(&path("missing")));
    }
}

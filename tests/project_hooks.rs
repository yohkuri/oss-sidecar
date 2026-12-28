//! The scripts that a sidecar brings for hooks: `approve`, what takes the
//! approval away, and `after-write`, run as the agents run it.

mod support;

use std::fs;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use support::fresh::Ran;
use support::hook::{Fx, Out, run};
use support::linked::{Linked, put};
use support::{ended, executable, gone, mode, names, terminal, written};

const SCRIPT: &str = "foo-local/.sidecar/hooks/after-write";
const COPIES: &str = "foo/.git/oss-sidecar/hooks";
const COPY: &str = "foo/.git/oss-sidecar/hooks/after-write";
/// A formatter that writes in capitals.
const CAPITALS: &str = "exec /usr/bin/tr a-z A-Z";
/// The time that the scripts of a call leave it, in milliseconds.
const RESERVE: u64 = 5000;

/// Gives the sidecar the script `name`, which runs the shell lines `body`.
fn script(fx: &Fx, name: &str, body: &str) {
    let path = fx.at(&format!("foo-local/.sidecar/hooks/{name}"));
    fs::create_dir_all(fx.at("foo-local/.sidecar/hooks")).unwrap();
    executable(&path, &format!("#!/bin/sh\n{body}\n"), 0o755);
}

fn approve_command(fx: &Fx) -> Command {
    Linked::command(fx, "foo", &["approve"])
}

/// Runs `approve` in the checkout at a terminal where `typed` was typed.
fn approve(fx: &Fx, typed: &str) -> Ran {
    terminal::run(approve_command(fx), typed)
}

/// Runs the command `name` in the checkout, with no terminal.
fn in_checkout(fx: &Fx, name: &str) -> Ran {
    Ran::of(&mut Linked::command(fx, "foo", &[name]))
}

/// A linked checkout with the approved `after-write` that `body` is.
fn approved(body: &str) -> Fx {
    let fx = Fx::new();
    script(&fx, "after-write", body);
    let ran = approve(&fx, "y\n");
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fx
}

/// The payload in which `agent`, in `cwd`, says that it wrote `paths`.
fn wrote(agent: &str, cwd: &str, paths: &[&str]) -> Value {
    let mut payload = Fx::payload(agent, cwd);
    let fields = match agent {
        "claude" => json!({"tool_name": "Write", "tool_input": {"file_path": paths[0]}}),
        "codex" => {
            let files = paths
                .iter()
                .map(|path| format!("*** Update File: {path}\n"));
            let patch = format!(
                "*** Begin Patch\n{}*** End Patch",
                files.collect::<String>()
            );
            json!({"tool_name": "apply_patch", "tool_input": {"command": patch}})
        }
        _ => json!({"toolCall": {"name": "write_file", "args": {"Path": paths[0]}}}),
    };
    let fields = fields.as_object().unwrap().clone();
    payload.as_object_mut().unwrap().extend(fields);
    payload
}

/// The AfterWrite of `agent` in `cwd` for `paths`, which says nothing.
fn after_write(fx: &Fx, agent: &str, cwd: &str, paths: &[&str]) -> Out {
    let command = fx.command(agent, "AfterWrite", &fx.at(cwd));
    silent(command, &wrote(agent, &fx.at(cwd), paths))
}

fn silent(mut command: Command, payload: &Value) -> Out {
    let out = run(&mut command, payload.to_string().as_bytes());
    let said = (out.code, &out.json, out.err.as_str());
    assert_eq!(said, (Some(0), &json!({}), ""));
    out
}

/// Writes `text` to the checkout's file `name`, has Claude Code tell of it,
/// and returns what the file holds then.
fn formatted(fx: &Fx, name: &str, text: &str) -> String {
    let path = format!("foo/{name}");
    put(&fx.at(&path), text);
    after_write(fx, "claude", "foo", &[&fx.at(&path)]);
    fx.read(&path)
}

// --- approve --------------------------------------------------------------------

#[test]
fn approve_shows_the_scripts_and_what_it_means_and_keeps_what_it_showed() {
    let fx = Fx::new();
    script(&fx, "after-write", "\texec cat # \u{1b}[2J\r");
    script(&fx, "before-stop", "exec scripts/check");
    let ran = approve(&fx, "y\n");
    assert_eq!(ran.code, Some(0), "{ran:?}");
    for part in [
        &format!("--- {}\n#!/bin/sh\n", fx.at(SCRIPT)),
        "exec cat # \\x1b[2J\\r\n",
        "exec scripts/check\n",
        &format!("in the clone {}:\n", fx.at("foo")),
        "all of its worktrees",
        "codex sandbox",
        "Approve them? [y/N]",
    ] {
        assert!(ran.err.contains(part), "no {part:?} in {}", ran.err);
    }
    assert_eq!(names(&fx.at(COPIES)), ["after-write", "before-stop"]);
    assert_eq!(fx.read(COPY), fx.read(SCRIPT));
    assert_eq!(mode(&fx.at(COPY)), 0o700);
    // Nothing is new, so nothing is asked, here or in another worktree.
    fx.worktree("wt");
    for cwd in ["foo", "wt"] {
        let (code, out, err) = fx.run(cwd, &["approve"]);
        assert_eq!((code, err.as_str()), (Some(0), ""), "{out}");
    }
}

#[test]
fn only_a_yes_at_a_terminal_approves() {
    let fx = Fx::new();
    script(&fx, "after-write", CAPITALS);
    for typed in ["n\n", "\n"] {
        let ran = approve(&fx, typed);
        assert_eq!(ran.code, Some(2), "{ran:?}");
        assert!(ran.err.contains("not approved; nothing was changed"));
    }
    let (code, _, err) = fx.run("foo", &["approve"]);
    assert_eq!(code, Some(2));
    assert!(err.contains("there is no terminal"), "{err}");
    assert!(!fx.exists(COPIES));
    assert_eq!(formatted(&fx, "a.txt", "text\n"), "text\n");
}

#[test]
fn what_cannot_be_shown_or_run_is_refused() {
    let fx = approved(CAPITALS);
    let refused = |why: &str| {
        let (code, _, err) = fx.run("foo", &["approve"]);
        assert_eq!(code, Some(2), "{err}");
        assert!(err.contains(why), "{err}");
        let ran = in_checkout(&fx, "doctor");
        ran.says("unusable", &[&fx.at(SCRIPT), why]);
    };
    fx.chmod(SCRIPT, 0o644);
    refused("not executable");
    fs::write(fx.at(SCRIPT), b"#!/bin/sh\n\xff\n").unwrap();
    fx.chmod(SCRIPT, 0o755);
    refused("not UTF-8 text");
    fs::remove_file(fx.at(SCRIPT)).unwrap();
    symlink("/bin/cat", fx.at(SCRIPT)).unwrap();
    refused("not a regular file");
    // And one that is no file of the sidecar's does not go on running.
    assert_eq!(formatted(&fx, "a.txt", "text\n"), "text\n");
}

#[test]
fn approve_runs_in_a_linked_checkout() {
    let fx = Fx::new();
    script(&fx, "after-write", CAPITALS);
    for (cwd, why) in [
        ("foo-local", "this is a sidecar"),
        ("home", "neither a sidecar nor a linked checkout"),
    ] {
        let (code, _, err) = fx.run(cwd, &["approve"]);
        assert_eq!(code, Some(2), "{err}");
        assert!(err.contains(why), "{err}");
    }
    fx.manifest(2, "");
    assert_eq!(fx.run("foo", &["approve"]).0, Some(2));
}

#[test]
fn what_was_shown_is_approved_not_what_took_its_place_meanwhile() {
    let fx = Fx::new();
    script(&fx, "after-write", CAPITALS);
    let shown = fx.read(SCRIPT);
    let (child, said) = terminal::start(approve_command(&fx), "");
    terminal::wait_until("no question", || said.so_far().contains("[y/N]"));
    script(&fx, "after-write", "exec /usr/bin/tr a-z z");
    said.type_in("y\n");
    let out = ended(child, Duration::from_secs(20));
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(fx.read(COPY), shown);
    in_checkout(&fx, "doctor").says("unapproved", &["changed since"]);
}

#[test]
fn an_approval_taken_back_meanwhile_does_not_come_back_unasked() {
    let fx = approved(CAPITALS);
    let lock = fs::File::open(fx.at("foo/.git/oss-sidecar/lock")).unwrap();
    lock.lock().unwrap();
    let mut command = approve_command(&fx);
    let child = command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Long enough for it to compare and wait for the lock; if it is not, the
    // copy is gone before it compares, and it has to ask.
    std::thread::sleep(Duration::from_secs(1));
    fs::remove_file(fx.at(COPY)).unwrap();
    lock.unlock().unwrap();
    let out = ended(child, Duration::from_secs(20));
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(!fx.exists(COPY));
}

#[test]
fn a_failure_halfway_tells_what_was_approved() {
    let fx = Fx::new();
    script(&fx, "after-write", CAPITALS);
    script(&fx, "before-stop", "exec scripts/check");
    // Nothing can be renamed over a directory.
    fs::create_dir_all(fx.at("foo/.git/oss-sidecar/hooks/before-stop")).unwrap();
    let ran = approve(&fx, "y\n");
    assert_eq!(ran.code, Some(2), "{ran:?}");
    ran.says("approved", &["after-write"]);
    assert!(ran.err.contains("hooks/before-stop: "), "{ran:?}");
}

#[test]
fn a_link_that_goes_while_the_question_waits_leaves_nothing_approved() {
    let fx = Fx::new();
    script(&fx, "after-write", CAPITALS);
    let (child, said) = terminal::start(approve_command(&fx), "");
    terminal::wait_until("no question", || said.so_far().contains("[y/N]"));
    assert_eq!(fx.unlink("foo", &[]).code, Some(0));
    said.type_in("y\n");
    let out = ended(child, Duration::from_secs(20));
    assert_eq!(out.status.code(), Some(2));
    assert!(said.at_the_end().contains("the link changed meanwhile"));
    assert!(!fx.exists(COPIES));
}

// --- what the approval lasts for ------------------------------------------------

#[test]
fn the_approved_version_runs_until_the_sidecar_has_none() {
    let fx = approved(CAPITALS);
    let doctor = || in_checkout(&fx, "doctor");
    doctor().says("ok", &[&fx.at(SCRIPT), "as approved"]);
    script(&fx, "after-write", "exec /usr/bin/tr a-z z");
    assert_eq!(formatted(&fx, "a.txt", "text\n"), "TEXT\n");
    doctor().says("unapproved", &[&fx.at(SCRIPT), "changed since"]);
    fs::remove_file(fx.at(SCRIPT)).unwrap();
    assert_eq!(formatted(&fx, "a.txt", "text\n"), "text\n");
    doctor().says("note", &[&fx.at(SCRIPT), "removes the copy"]);
    // With nothing to agree to, nothing is asked.
    let ran = in_checkout(&fx, "approve");
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("removed", &[&fx.at(COPY)]);
    assert!(!fx.exists(COPIES));
    script(&fx, "after-write", CAPITALS);
    assert_eq!(formatted(&fx, "a.txt", "text\n"), "text\n");
    doctor().says(
        "unapproved",
        &[&fx.at(SCRIPT), "not approved in this clone"],
    );
}

#[test]
fn an_approval_replaces_both_scripts() {
    let fx = approved(CAPITALS);
    fs::remove_file(fx.at(SCRIPT)).unwrap();
    script(&fx, "before-stop", "exec scripts/check");
    let ran = approve(&fx, "yes\n");
    assert_eq!(ran.states(), ["approved", "removed"]);
    assert_eq!(names(&fx.at(COPIES)), ["before-stop"]);
}

#[test]
fn a_link_to_another_sidecar_takes_the_approval_away() {
    let fx = approved(CAPITALS);
    assert_eq!(fx.link("foo", &[]).code, Some(0));
    assert!(fx.exists(COPY), "a repair keeps it");
    fx.git(&["clone", "-q", "foo-local", "other-local"]);
    put(&fx.at("other-local/.gitignore"), "/.state/\n");
    fs::create_dir_all(fx.at("other-local/.sidecar/hooks")).unwrap();
    fs::copy(
        fx.at(SCRIPT),
        fx.at("other-local/.sidecar/hooks/after-write"),
    )
    .unwrap();
    let ran = fx.link("other-local", &["../foo"]);
    ran.says("removed", &[&fx.at(COPY), "approve again"]);
    assert_eq!(formatted(&fx, "a.txt", "text\n"), "text\n");
}

#[test]
fn unlink_takes_the_approval_away() {
    let fx = approved(CAPITALS);
    let ran = fx.unlink("foo", &["--dry-run"]);
    ran.says("would-remove", &[&fx.at(COPY)]);
    assert!(fx.exists(COPY));
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("removed", &[&fx.at(COPY)]);
    assert!(!fx.exists(COPIES));
}

// --- after-write ----------------------------------------------------------------

#[test]
fn each_agents_written_file_is_formatted_in_its_worktree() {
    let log = "printf '%s\\n' \"$PWD\" \"$1\" \"$OSS_SIDECAR_AGENT\" > \"$HOME/log\"";
    let fx = approved(&format!("{log}\n{CAPITALS}"));
    fs::create_dir(fx.at("foo/sub")).unwrap();
    for agent in ["claude", "codex", "antigravity"] {
        // More than a pipe holds.
        let text = "text\n".repeat(50_000);
        put(&fx.at("foo/sub/a.sh"), &text);
        fx.chmod("foo/sub/a.sh", 0o750);
        after_write(&fx, agent, "foo/sub", &[&fx.at("foo/sub/a.sh")]);
        assert!(fx.read("foo/sub/a.sh") == text.to_uppercase(), "{agent}");
        assert_eq!(mode(&fx.at("foo/sub/a.sh")), 0o750);
        let want = [&fx.at("foo"), &fx.at("foo/sub/a.sh"), agent].map(|line| format!("{line}\n"));
        assert_eq!(fx.read("home/log"), want.concat());
    }
    // Nothing is left of the files for its streams.
    assert_eq!(
        names(&fx.at("foo/.git/oss-sidecar")),
        ["hooks", "lock", "owned.json"]
    );
}

#[test]
fn a_session_can_be_started_without_the_projects_hooks() {
    let fx = approved(CAPITALS);
    put(&fx.at("foo/a.txt"), "text\n");
    let payload = wrote("claude", &fx.at("foo"), &[&fx.at("foo/a.txt")]);
    let with = |switch: &str| {
        let mut command = fx.command("claude", "AfterWrite", &fx.at("foo"));
        command.env("OSS_SIDECAR_PROJECT_HOOKS", switch);
        silent(command, &payload);
        fx.read("foo/a.txt")
    };
    assert_eq!(with("off"), "text\n");
    assert_eq!(with(""), "TEXT\n");
}

#[test]
fn a_manifest_that_needs_a_newer_tool_runs_no_script() {
    let fx = approved(CAPITALS);
    fx.manifest(2, "");
    assert_eq!(formatted(&fx, "a.txt", "text\n"), "text\n");
}

#[test]
fn a_file_goes_by_the_worktree_that_it_is_in() {
    let fx = approved(CAPITALS);
    fx.worktree("wt");
    fx.git(&["init", "-q", "foo/inner"]);
    let files = [
        "wt/a.txt",
        "foo/inner/a.txt",
        "foo-local/a.txt",
        "foo/a.txt",
    ];
    for file in files {
        put(&fx.at(file), "text\n");
    }
    // The session's place is none of theirs; a relative path is from there.
    let paths = files.map(|file| format!("../{file}"));
    let paths = paths.each_ref().map(String::as_str);
    after_write(&fx, "codex", "home", &paths);
    let held = files.map(|file| fx.read(file));
    assert_eq!(held, ["TEXT\n", "text\n", "text\n", "TEXT\n"]);
}

#[test]
fn a_later_file_goes_by_what_is_there_then() {
    // While the first file is formatted, another writer changes the others.
    let body = "case $1 in */a.txt) /bin/mv \"$HOME/link\" \"$PWD/b.txt\";; esac";
    let fx = approved(&format!("{body}\n{CAPITALS}"));
    for file in ["home/other.txt", "foo/a.txt", "foo/b.txt", "foo/c.txt"] {
        put(&fx.at(file), "text\n");
    }
    symlink(fx.at("home/other.txt"), fx.at("home/link")).unwrap();
    after_write(&fx, "codex", "foo", &["a.txt", "b.txt", "c.txt"]);
    assert_eq!(fx.read("home/other.txt"), "text\n");
    let held = ["foo/a.txt", "foo/c.txt"].map(|file| fx.read(file));
    assert_eq!(held, ["TEXT\n", "TEXT\n"]);

    // Or the sidecar drops the script.
    let fx = approved("/bin/rm -f \"$HOME/script\"/after-write\nexec /usr/bin/tr a-z A-Z");
    symlink(fx.at("foo-local/.sidecar/hooks"), fx.at("home/script")).unwrap();
    for file in ["foo/a.txt", "foo/b.txt"] {
        put(&fx.at(file), "text\n");
    }
    after_write(&fx, "codex", "foo", &["a.txt", "b.txt"]);
    let held = ["foo/a.txt", "foo/b.txt"].map(|file| fx.read(file));
    assert_eq!(held, ["TEXT\n", "text\n"]);
}

#[test]
fn the_settings_that_connect_the_agents_are_left_alone() {
    let fx = approved(CAPITALS);
    let files = [".codex/config.toml", ".claude/settings.local.json"];
    let before = files.map(|file| fx.read(&format!("foo/{file}")));
    after_write(&fx, "codex", "foo", &files);
    assert_eq!(files.map(|file| fx.read(&format!("foo/{file}"))), before);
}

#[test]
fn a_script_that_fails_leaves_that_file_alone() {
    let body = format!("case $1 in *bad*) echo half; exit 1;; *empty*) exit 0;; esac\n{CAPITALS}");
    let fx = approved(&body);
    let files = [
        "foo/bad.txt",
        "foo/empty.txt",
        "foo/deleted.txt",
        "foo/good.txt",
    ];
    for file in files {
        put(&fx.at(file), "text\n");
    }
    fs::remove_file(fx.at("foo/deleted.txt")).unwrap();
    symlink("good.txt", fx.at("foo/link.txt")).unwrap();
    let paths = [
        "bad.txt",
        "empty.txt",
        "deleted.txt",
        "link.txt",
        "good.txt",
    ];
    after_write(&fx, "codex", "foo", &paths);
    assert_eq!(fx.read("foo/bad.txt"), "text\n");
    assert_eq!(fx.read("foo/empty.txt"), "text\n");
    assert!(!fx.exists("foo/deleted.txt"));
    assert_eq!(fx.read("foo/good.txt"), "TEXT\n");
    assert!(fs::read_link(fx.at("foo/link.txt")).is_ok());
    assert_eq!(fx.log(), None);
}

#[test]
fn what_is_written_meanwhile_is_kept_and_formatted() {
    // Another writer comes the first time, once the script has its input.
    let meanwhile = "text=$(/bin/cat)\n\
                     [ -e \"$HOME/done\" ] || { : > \"$HOME/done\"; echo newer > \"$1\"; }\n\
                     echo \"$text\" | /usr/bin/tr a-z A-Z";
    let fx = approved(meanwhile);
    assert_eq!(formatted(&fx, "a.txt", "text\n"), "NEWER\n");
}

#[test]
fn a_file_that_is_formatted_already_is_not_written() {
    use std::os::unix::fs::MetadataExt;
    let fx = approved(CAPITALS);
    put(&fx.at("foo/a.txt"), "TEXT\n");
    let inode = || fs::metadata(fx.at("foo/a.txt")).unwrap().ino();
    let before = inode();
    after_write(&fx, "claude", "foo", &[&fx.at("foo/a.txt")]);
    assert_eq!(inode(), before);
}

#[test]
fn a_script_that_cannot_run_is_logged_for_doctor() {
    let fx = approved("echo first >&2\nno-such-formatter");
    assert_eq!(formatted(&fx, "a.txt", "text\n"), "text\n");
    let log = fx.log().unwrap();
    let why = format!(
        "claude AfterWrite: after-write for {}: exited with 127",
        fx.at("foo/a.txt")
    );
    assert!(
        log.contains(&why) && log.contains("no-such-formatter"),
        "{log}"
    );
    assert_eq!(log.lines().count(), 1, "{log}");
    let ran = in_checkout(&fx, "doctor");
    ran.says("logged", &["no-such-formatter"]);

    // Nor does one whose interpreter is not there.
    let fx = Fx::new();
    fs::create_dir_all(fx.at("foo-local/.sidecar/hooks")).unwrap();
    executable(&fx.at(SCRIPT), "#!/no/such/shell\n", 0o755);
    assert_eq!(approve(&fx, "y\n").code, Some(0));
    assert_eq!(formatted(&fx, "a.txt", "text\n"), "text\n");
    let log = fx.log().unwrap();
    assert!(log.contains("could not run"), "{log}");
}

/// The AfterWrite of Claude Code for a file of the checkout, to run in a
/// process group of its own, as the agents do.
fn leading(fx: &Fx) -> (Command, String) {
    put(&fx.at("foo/a.txt"), "text\n");
    let payload = wrote("claude", &fx.at("foo"), &[&fx.at("foo/a.txt")]);
    let mut command = fx.command("claude", "AfterWrite", &fx.at("foo"));
    command.process_group(0);
    (command, payload.to_string())
}

/// A script that starts a process and waits for it, and writes both ids.
const SLOW: &str = "/bin/sleep 30 & echo $! > \"$HOME/below\"; echo $$ > \"$HOME/pid\"; wait";

#[test]
fn a_script_that_takes_too_long_is_stopped_with_what_it_started() {
    let fx = approved(SLOW);
    // As the leader of its group, and as one that an agent starts in its own.
    for leads in [true, false] {
        let (mut command, payload) = leading(&fx);
        if !leads {
            command = fx.command("claude", "AfterWrite", &fx.at("foo"));
        }
        let budget = RESERVE + 1500;
        command.env("OSS_SIDECAR_HOOK_BUDGET_MS", budget.to_string());
        let out = silent(command, &serde_json::from_str(&payload).unwrap());
        assert!(out.took < Duration::from_millis(budget), "{:?}", out.took);
        assert!(gone(written(&fx.at("home/pid"))));
        let below = written(&fx.at("home/below"));
        if leads {
            assert!(gone(below));
        } else {
            // SAFETY: a plain system call on the test's own process.
            unsafe { libc::kill(below, libc::SIGKILL) };
        }
        for file in ["home/pid", "home/below"] {
            fs::remove_file(fx.at(file)).unwrap();
        }
    }
    let log = fx.log().unwrap();
    assert_eq!(log.matches("a.txt: ran out of time").count(), 2, "{log}");
    assert_eq!(fx.read("foo/a.txt"), "text\n");
}

#[test]
fn a_script_that_ignores_sigterm_is_killed_and_what_it_printed_dropped() {
    let fx = approved("trap '' TERM; echo half; echo $$ > \"$HOME/pid\"; exec /bin/sleep 30");
    let (mut command, payload) = leading(&fx);
    let budget = RESERVE + 1500;
    command.env("OSS_SIDECAR_HOOK_BUDGET_MS", budget.to_string());
    let out = silent(command, &serde_json::from_str(&payload).unwrap());
    assert!(out.took < Duration::from_millis(budget), "{:?}", out.took);
    assert!(gone(written(&fx.at("home/pid"))));
    assert_eq!(fx.read("foo/a.txt"), "text\n");
    assert!(fx.log().unwrap().contains("a.txt: ran out of time"));
}

#[test]
fn an_agent_that_kills_the_hook_kills_the_script_too() {
    let fx = approved(SLOW);
    let (mut command, payload) = leading(&fx);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let pids = ["home/pid", "home/below"].map(|file| written(&fx.at(file)));
    // SAFETY: a plain system call on the group of a child not yet reaped.
    assert_eq!(unsafe { libc::killpg(child.id() as i32, libc::SIGKILL) }, 0);
    child.wait().unwrap();
    assert!(pids.into_iter().all(gone));
}

#[test]
fn what_a_script_leaves_running_keeps_nobody_waiting() {
    let fx = approved(&format!(
        "/bin/sleep 20 & echo $! > \"$HOME/below\"\n{CAPITALS}"
    ));
    put(&fx.at("foo/a.txt"), "text\n");
    let out = after_write(&fx, "claude", "foo", &[&fx.at("foo/a.txt")]);
    // SAFETY: a plain system call on the test's own process.
    unsafe { libc::kill(written(&fx.at("home/below")), libc::SIGKILL) };
    assert!(out.took < Duration::from_secs(15), "{:?}", out.took);
    assert_eq!(fx.read("foo/a.txt"), "TEXT\n");
}

#[test]
fn a_failure_in_one_checkout_is_told_and_leaves_the_others() {
    let fx = approved(CAPITALS);
    fx.git(&["clone", "-q", "foo", "bar"]);
    let url = "https://github.com/example/foo.git";
    fx.git(&["-C", "bar", "remote", "set-url", "origin", url]);
    fx.git(&[
        "-C",
        "bar",
        "config",
        "oss-sidecar.store",
        &fx.at("foo-local"),
    ]);
    fs::create_dir_all(fx.at("bar/.git/oss-sidecar/hooks")).unwrap();
    fs::copy(fx.at(COPY), fx.at("bar/.git/oss-sidecar/hooks/after-write")).unwrap();
    let files = ["foo/a.txt", "bar/a.txt", "foo/b.txt"].map(|file| fx.at(file));
    for file in &files {
        put(file, "text\n");
    }
    let paths = files.each_ref().map(String::as_str);
    let payload = wrote("codex", &fx.at("foo"), &paths);
    let fail = "case \"$PWD $*\" in */bar*'worktree list'*) echo boom >&2; exit 128;; esac";
    let out = fx.call_with("codex", "AfterWrite", &payload, fail, "60000");
    assert_eq!(out.code, Some(0));
    assert!(out.notices().contains("the hook failed"), "{out:?}");
    let held = ["foo/a.txt", "bar/a.txt", "foo/b.txt"].map(|file| fx.read(file));
    assert_eq!(held, ["TEXT\n", "text\n", "TEXT\n"]);
    // Whose sidecar it is about was not known yet.
    assert_eq!(fx.log(), None);
}

#[test]
fn a_link_that_does_not_hold_runs_nothing() {
    let fx = approved(CAPITALS);
    put(&fx.at("foo/a.txt"), "text\n");
    let payload = wrote("claude", &fx.at("foo"), &[&fx.at("foo/a.txt")]);
    fx.git(&[
        "-C",
        "foo",
        "remote",
        "set-url",
        "origin",
        "https://github.com/example/bar.git",
    ]);
    let out = run(
        &mut fx.command("claude", "AfterWrite", &fx.at("foo")),
        payload.to_string().as_bytes(),
    );
    assert!(out.notices().contains("does not check out"), "{out:?}");
    assert_eq!(fx.read("foo/a.txt"), "text\n");
}

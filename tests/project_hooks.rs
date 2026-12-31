//! The scripts that a sidecar brings for hooks: `approve`, what takes the
//! approval away, and `after-write` and `before-stop`, run as the agents run
//! them.

mod support;

use std::fs;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

use oss_sidecar::agents::Agent;
use oss_sidecar::prelude;
use serde_json::{Value, json};
use support::fresh::Ran;
use support::hook::{Fx, Out, ROOMY, antigravity_context, extend, payload, run};
use support::linked::{IDENTITY, Linked, put};
use support::{ended, executable, gone, kill, kill_left, mode, names, terminal, written};

const SCRIPT: &str = "foo-local/.sidecar/hooks/after-write";
const COPIES: &str = "foo/.git/oss-sidecar/hooks";
const COPY: &str = "foo/.git/oss-sidecar/hooks/after-write";
/// A formatter that writes in capitals.
const CAPITALS: &str = "exec /usr/bin/tr a-z A-Z";
/// The time that the scripts of a call leave it, in milliseconds.
const RESERVE: u64 = 5000;

/// Gives the sidecar the script `name`, which runs the shell lines `body`.
fn script(fx: &Fx, name: &str, body: &str) {
    file(fx, name, &format!("#!/bin/sh\n{body}\n"));
}

/// Gives the sidecar the script `name` that holds `text`.
fn file(fx: &Fx, name: &str, text: &str) {
    let hooks = fx.at("foo-local/.sidecar/hooks");
    fs::create_dir_all(&hooks).unwrap();
    executable(&format!("{hooks}/{name}"), text, 0o755);
}

fn approve_command(fx: &Fx) -> Command {
    Linked::command(fx, "foo", &["approve"])
}

/// Runs `approve` in the checkout at a terminal where `typed` was typed.
fn approve(fx: &Fx, typed: &str) -> Ran {
    terminal::run(approve_command(fx), typed)
}

/// Runs `approve` as [`approve`] does, but answers yes only once `meanwhile`
/// ran after the question.
fn approve_while(fx: &Fx, meanwhile: impl FnOnce()) -> Ran {
    let (child, said) = terminal::start(approve_command(fx), "");
    terminal::wait_until("no question", || said.so_far().contains("[y/N]"));
    meanwhile();
    said.type_in("y\n");
    let out = ended(child, Duration::from_secs(20));
    let text = String::from_utf8(out.stdout).unwrap();
    Ran::read(out.status.code(), &text, said.at_the_end())
}

/// Runs the command `name` in the checkout, with no terminal.
fn in_checkout(fx: &Fx, name: &str) -> Ran {
    Ran::of(&mut Linked::command(fx, "foo", &[name]))
}

/// A linked checkout with the approved `after-write` that `body` is.
fn approved(body: &str) -> Fx {
    approved_as("after-write", body)
}

fn approved_as(name: &str, body: &str) -> Fx {
    let fx = Fx::new();
    script(&fx, name, body);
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
    extend(&mut payload, fields);
    payload
}

/// Writes the checkout's `a.txt`, and returns the payload in which
/// Claude Code says so.
fn a_write(fx: &Fx) -> Value {
    put(&fx.at("foo/a.txt"), "text\n");
    wrote("claude", &fx.at("foo"), &[&fx.at("foo/a.txt")])
}

/// The AfterWrite of `agent` in `cwd` for `paths`, which says nothing.
fn after_write(fx: &Fx, agent: &str, cwd: &str, paths: &[&str]) -> Out {
    let command = fx.command(agent, "AfterWrite", &fx.at(cwd));
    silent(command, &wrote(agent, &fx.at(cwd), paths))
}

fn silent(command: Command, payload: &Value) -> Out {
    let out = call(command, payload);
    says_nothing(&out);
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
    let ran = approve_while(&fx, || script(&fx, "after-write", "exec /usr/bin/tr a-z z"));
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(fx.read(COPY), shown);
    in_checkout(&fx, "doctor").says("unapproved", &["changed since"]);
}

#[test]
fn a_script_that_comes_back_meanwhile_keeps_its_approval() {
    let fx = approved(CAPITALS);
    let text = fx.read(SCRIPT);
    fs::remove_file(fx.at(SCRIPT)).unwrap();
    script(&fx, "before-stop", "exec scripts/check");
    let ran = approve_while(&fx, || file(&fx, "after-write", &text));
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(ran.err.contains("got a script meanwhile"), "{ran:?}");
    assert_eq!(names(&fx.at(COPIES)), ["after-write"]);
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
    let ran = approve_while(&fx, || {
        assert_eq!(fx.unlink("foo", &[]).code, Some(0));
    });
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(ran.err.contains("the link changed meanwhile"), "{ran:?}");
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
    let payload = a_write(&fx);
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
    put(&fx.at("foo/a.txt"), "text\n");
    // From elsewhere, too, it says which checkout.
    let payload = wrote("claude", &fx.at("home"), &[&fx.at("foo/a.txt")]);
    let out = call(fx.command("claude", "AfterWrite", &fx.at("home")), &payload);
    let told = format!("the link of the checkout {} does not", fx.at("foo"));
    assert!(out.notices().contains(&told), "{out:?}");
    assert_eq!(fx.read("foo/a.txt"), "text\n");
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
fn a_session_elsewhere_formats_as_registered() {
    let fx = approved(CAPITALS);
    for agent in Agent::ALL {
        let name = agent.name();
        let exe = env!("CARGO_BIN_EXE_oss-sidecar");
        let registered = prelude::agent(agent, "AfterWrite", &prelude::word(exe, ""));
        let mut command = fx.isolated(Command::new("/bin/sh"));
        command.args(["-c", &registered]).current_dir(fx.at("home"));
        put(&fx.at("foo/a.txt"), "text\n");
        silent(
            command,
            &wrote(name, &fx.at("home"), &[&fx.at("foo/a.txt")]),
        );
        assert_eq!(fx.read("foo/a.txt"), "TEXT\n", "{name}");
    }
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
    let held = |files: &[String]| -> Vec<String> {
        let read = |file| fx.read(&format!("foo/{file}"));
        files.iter().map(read).collect()
    };
    // Also in another case, which leads to them where it does not matter.
    for files in [files.map(str::to_owned), files.map(str::to_uppercase)] {
        for file in &files {
            if !fx.exists(&format!("foo/{file}")) {
                put(&fx.at(&format!("foo/{file}")), "text\n");
            }
        }
        put(&fx.at("foo/a.txt"), "text\n");
        let before = held(&files);
        after_write(&fx, "codex", "foo", &[&files[0], &files[1], "a.txt"]);
        assert_eq!(held(&files), before);
        assert_eq!(fx.read("foo/a.txt"), "TEXT\n");
    }
}

#[test]
fn a_directory_swapped_for_a_symlink_meanwhile_is_not_followed() {
    let swap = "case $1 in */first.txt) /bin/mv pkg old; /bin/ln -s other pkg;; esac";
    let fx = approved(&format!("{swap}\n{CAPITALS}"));
    let files = ["first.txt", "pkg/sub/a.txt", "other/sub/a.txt", "last.txt"];
    for file in files {
        put(&fx.at(&format!("foo/{file}")), "text\n");
    }
    after_write(
        &fx,
        "codex",
        "foo",
        &["first.txt", "pkg/sub/a.txt", "last.txt"],
    );
    let held = files.map(|file| fx.read(&format!("foo/{file}")));
    assert_eq!(held, ["TEXT\n", "text\n", "text\n", "TEXT\n"]);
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
    file(&fx, "after-write", "#!/no/such/shell\n");
    assert_eq!(approve(&fx, "y\n").code, Some(0));
    assert_eq!(formatted(&fx, "a.txt", "text\n"), "text\n");
    let log = fx.log().unwrap();
    assert!(log.contains("could not run"), "{log}");

    // Nor one whose streams have no place: the directory can be passed, but
    // not opened.
    let fx = approved(CAPITALS);
    if fx.as_root() {
        return;
    }
    fx.chmod("foo/.git/oss-sidecar", 0o100);
    let text = formatted(&fx, "a.txt", "text\n");
    fx.chmod("foo/.git/oss-sidecar", 0o700);
    assert_eq!(text, "text\n");
    let log = fx.log().unwrap();
    assert!(log.contains("a.txt: Permission denied"), "{log}");
}

#[test]
fn each_sidecar_logs_its_own_failures() {
    let fx = approved("echo \"no formatter for $1\" >&2; exit 127");
    let bar = "https://github.com/example/bar.git";
    fx.clone("bar", Some(bar));
    fx.sidecar_of("bar");
    let link = ["-C", "bar", "config", "oss-sidecar.store"];
    fx.git(&[&link[..], &[&fx.at("bar-local")]].concat());
    for hooks in ["bar-local/.sidecar/hooks", "bar/.git/oss-sidecar/hooks"] {
        fs::create_dir_all(fx.at(hooks)).unwrap();
        executable(
            &fx.at(&format!("{hooks}/after-write")),
            &fx.read(COPY),
            0o755,
        );
    }
    let files = ["foo/a.txt", "bar/a.txt"].map(|file| fx.at(file));
    for file in &files {
        put(file, "text\n");
    }
    after_write(&fx, "codex", "foo", &files.each_ref().map(String::as_str));
    for (sidecar, file) in ["foo-local", "bar-local"].into_iter().zip(&files) {
        let log = fx.read(&format!("{sidecar}/.state/hook-errors.log"));
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.contains(&format!("no formatter for {file}")), "{log}");
    }
}

/// Runs the AfterWrite of Claude Code for [`a_write`] with a script that takes
/// too long, as the leader of its process group, as the agents do, or not.
fn too_long(fx: &Fx, leads: bool) {
    let payload = a_write(fx);
    let mut command = fx.command("claude", "AfterWrite", &fx.at("foo"));
    if leads {
        command.process_group(0);
    }
    let budget = RESERVE + 1500;
    command.env("OSS_SIDECAR_HOOK_BUDGET_MS", budget.to_string());
    let out = silent(command, &payload);
    // Most of what is kept back is left.
    let most = Duration::from_millis(budget - RESERVE / 2);
    assert!(out.took < most, "{:?}", out.took);
    assert!(gone(written(&fx.at("home/pid"))));
    assert_eq!(fx.read("foo/a.txt"), "text\n");
}

/// A script that starts a process and waits for it, and writes both ids.
const SLOW: &str = "/bin/sleep 30 & echo $! > \"$HOME/below\"; echo $$ > \"$HOME/pid\"; wait";

#[test]
fn a_script_that_takes_too_long_is_stopped_with_what_it_started() {
    let fx = approved(SLOW);
    // As the leader of its group, and as one that an agent starts in its own.
    for leads in [true, false] {
        too_long(&fx, leads);
        let below = written(&fx.at("home/below"));
        if leads {
            assert!(gone(below));
        } else {
            kill_left(below);
        }
        for file in ["home/pid", "home/below"] {
            fs::remove_file(fx.at(file)).unwrap();
        }
    }
    let log = fx.log().unwrap();
    assert_eq!(log.matches("a.txt: ran out of time").count(), 2, "{log}");
}

#[test]
fn a_script_that_ignores_sigterm_is_killed_and_what_it_printed_dropped() {
    let fx = approved("trap '' TERM; echo half; echo $$ > \"$HOME/pid\"; exec /bin/sleep 30");
    too_long(&fx, true);
    assert!(fx.log().unwrap().contains("a.txt: ran out of time"));
}

#[test]
fn a_script_is_not_started_when_too_little_time_is_left() {
    let fx = approved(": > \"$HOME/started\"; exec /usr/bin/tr a-z A-Z");
    let payload = a_write(&fx);
    let mut command = fx.command("claude", "AfterWrite", &fx.at("foo"));
    command.env("OSS_SIDECAR_HOOK_BUDGET_MS", RESERVE.to_string());
    silent(command, &payload);
    assert!(!fx.exists("home/started"));
    assert_eq!(fx.read("foo/a.txt"), "text\n");
    assert!(fx.log().unwrap().contains("a.txt: ran out of time"));
}

/// Kills Claude Code's `event` as an agent does once its script, [`SLOW`],
/// runs, which has to go with it.
fn kill_during(fx: &Fx, event: &str, payload: &Value) {
    let mut command = fx.command("claude", event, &fx.at("foo"));
    let mut child = command
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(payload.to_string().as_bytes()).unwrap();
    drop(stdin);
    let pids = ["home/pid", "home/below"].map(|file| written(&fx.at(file)));
    kill(&child, libc::SIGKILL);
    child.wait().unwrap();
    assert!(pids.into_iter().all(gone));
}

#[test]
fn an_agent_that_kills_the_hook_kills_the_script_too() {
    let fx = approved(SLOW);
    let payload = a_write(&fx);
    kill_during(&fx, "AfterWrite", &payload);
}

#[test]
fn what_a_script_leaves_running_keeps_nobody_waiting() {
    let fx = approved(&format!(
        "/bin/sleep 20 & echo $! > \"$HOME/below\"\n{CAPITALS}"
    ));
    put(&fx.at("foo/a.txt"), "text\n");
    let out = after_write(&fx, "claude", "foo", &[&fx.at("foo/a.txt")]);
    kill_left(written(&fx.at("home/below")));
    assert!(out.took < Duration::from_secs(15), "{:?}", out.took);
    assert_eq!(fx.read("foo/a.txt"), "TEXT\n");
}

#[test]
fn a_failure_in_one_checkout_is_told_and_leaves_the_others() {
    let fx = approved(CAPITALS);
    fx.clone("bar", Some("https://github.com/example/foo.git"));
    fx.git(&[
        "-C",
        "bar",
        "config",
        "oss-sidecar.store",
        &fx.at("foo-local"),
    ]);
    fs::create_dir_all(fx.at("bar/.git/oss-sidecar/hooks")).unwrap();
    let copy = fx.at("bar/.git/oss-sidecar/hooks/after-write");
    executable(&copy, &fx.read(COPY), 0o755);
    let files = ["foo/a.txt", "bar/a.txt", "foo/b.txt"].map(|file| fx.at(file));
    for file in &files {
        put(file, "text\n");
    }
    let paths = files.each_ref().map(String::as_str);
    let payload = wrote("codex", &fx.at("foo"), &paths);
    let fail = "case \"$PWD $*\" in */bar*'worktree list'*) echo boom >&2; exit 128;; esac";
    let out = fx.call_with("codex", "AfterWrite", &payload, fail, ROOMY);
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
    let payload = a_write(&fx);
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

// --- before-stop ----------------------------------------------------------------

/// Notes each run, and fails while the checkout has a file `bad.txt`.
const CHECK: &str = "echo \"$PWD $# $OSS_SIDECAR_AGENT\" >> \"$HOME/runs\"\n\
                     [ ! -e bad.txt ] || { echo \"first line\"; echo \"bad.txt is there\" >&2; exit 3; }";
const RECORD: &str = "foo/.git/oss-sidecar/before-stop.json";

/// How often [`CHECK`] ran.
fn runs(fx: &Fx) -> usize {
    let runs = fs::read_to_string(fx.at("home/runs")).unwrap_or_default();
    runs.lines().count()
}

/// The payload of the Stop of `agent`'s session `s1` in the checkout, where
/// a hook made the turn go on before, or not.
fn stop_payload(fx: &Fx, agent: &str, continued: bool) -> Value {
    stop_payload_in(fx, "foo", agent, continued)
}

/// [`stop_payload`] in the worktree `at`.
fn stop_payload_in(fx: &Fx, at: &str, agent: &str, continued: bool) -> Value {
    let fields = match agent {
        "antigravity" => json!({
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "executionNum": u8::from(continued),
        }),
        _ => json!({"stop_hook_active": continued}),
    };
    payload(agent, &fx.at(at), fields)
}

fn call(mut command: Command, payload: &Value) -> Out {
    let out = run(&mut command, payload.to_string().as_bytes());
    assert_eq!((out.code, out.err.as_str()), (Some(0), ""));
    out
}

/// The BeforeStop of `agent` in the checkout.
fn stop(fx: &Fx, agent: &str, continued: bool) -> Out {
    stop_in(fx, "foo", agent, continued, ROOMY)
}

/// The BeforeStop of `agent` in the worktree `at`, with `budget` milliseconds.
fn stop_in(fx: &Fx, at: &str, agent: &str, continued: bool, budget: &str) -> Out {
    let mut command = fx.command(agent, "BeforeStop", &fx.at(at));
    command.env("OSS_SIDECAR_HOOK_BUDGET_MS", budget);
    call(command, &stop_payload_in(fx, at, agent, continued))
}

fn says_nothing(out: &Out) {
    assert_eq!(out.json, json!({}));
}

/// Asserts that the call told the user one thing, with each of `parts` in it,
/// and did not make the turn go on.
fn told(out: &Out, parts: &[&str]) {
    let notices = out.notices();
    assert_eq!(notices.lines().count(), 1, "{out:?}");
    for part in parts {
        assert!(notices.contains(part), "no {part:?} in {notices}");
    }
    assert_eq!(out.json.get("decision"), None, "{out:?}");
}

/// What the next turn of `agent`'s session `s1` starts with.
fn next_turn(fx: &Fx, agent: &str) -> String {
    let event = match agent {
        "antigravity" => "PreInvocation",
        _ => "UserPromptSubmit",
    };
    let mut payload = stop_payload(fx, agent, false);
    payload["invocationNum"] = 0.into();
    let out = call(fx.command(agent, event, &fx.at("foo")), &payload);
    match agent {
        "antigravity" => antigravity_context(&out),
        _ => out.context().join("\n"),
    }
}

#[test]
fn before_stop_runs_again_only_once_something_changed() {
    let fx = approved_as("before-stop", CHECK);
    says_nothing(&stop(&fx, "claude", false));
    assert_eq!(fx.read("home/runs"), format!("{} 0 claude\n", fx.at("foo")));
    // Whichever agent it passed for.
    for agent in ["claude", "codex", "antigravity"] {
        says_nothing(&stop(&fx, agent, false));
    }
    assert_eq!(runs(&fx), 1);
    let git = |args: &[&str]| {
        fx.git(&[&["-C", "foo"], args].concat());
    };
    let changes: [(&str, &dyn Fn()); 12] = [
        ("a tracked file", &|| put(&fx.at("foo/README.md"), "x\n")),
        ("its content again", &|| put(&fx.at("foo/README.md"), "y\n")),
        ("a new file", &|| put(&fx.at("foo/new.sh"), "x\n")),
        ("its mode", &|| fx.chmod("foo/new.sh", 0o755)),
        ("the index", &|| git(&["add", "new.sh"])),
        ("a new symlink", &|| {
            symlink("one", fx.at("foo/link")).unwrap()
        }),
        ("where it leads", &|| {
            fs::remove_file(fx.at("foo/link")).unwrap();
            symlink("two", fx.at("foo/link")).unwrap();
        }),
        ("a rename", &|| git(&["mv", "-f", "README.md", "READ.md"])),
        ("a deletion", &|| {
            fs::remove_file(fx.at("foo/READ.md")).unwrap()
        }),
        ("a commit", &|| fx.commit("x")),
        // With nothing staged, so that it is all that changes.
        ("HEAD", &|| fx.commit("y")),
        ("the approved script", &|| {
            script(&fx, "before-stop", &format!("{CHECK}\n# changed"));
            assert_eq!(approve(&fx, "y\n").code, Some(0));
        }),
    ];
    for (n, (what, change)) in changes.into_iter().enumerate() {
        change();
        for _ in 0..2 {
            says_nothing(&stop(&fx, "claude", false));
            assert_eq!(runs(&fx), n + 2, "{what}");
        }
    }
}

#[test]
fn an_unmerged_file_counts_by_its_content() {
    let fx = approved_as("before-stop", CHECK);
    let commit = |text: &str| {
        put(&fx.at("foo/README.md"), text);
        fx.git(&[&IDENTITY[..], &["-C", "foo", "commit", "-qam", "x"]].concat());
    };
    fx.git(&["-C", "foo", "checkout", "-qb", "other"]);
    commit("other\n");
    fx.git(&["-C", "foo", "checkout", "-q", "main"]);
    commit("main\n");
    let mut merging = fx.isolated(Command::new("git"));
    merging.args(["-C", &fx.at("foo")]).args(IDENTITY);
    merging.args(["merge", "-q", "other"]);
    assert_eq!(merging.output().unwrap().status.code(), Some(1));
    says_nothing(&stop(&fx, "claude", false));
    says_nothing(&stop(&fx, "claude", false));
    assert_eq!(runs(&fx), 1);
    put(&fx.at("foo/README.md"), "half\n");
    says_nothing(&stop(&fx, "claude", false));
    assert_eq!(runs(&fx), 2);
}

#[test]
fn a_failure_makes_the_turn_go_on_once_and_is_told_after() {
    for (agent, decision) in [
        ("claude", "block"),
        ("codex", "block"),
        ("antigravity", "continue"),
    ] {
        let fx = approved_as("before-stop", CHECK);
        put(&fx.at("foo/bad.txt"), "x\n");
        let out = stop(&fx, agent, false);
        assert_eq!(out.json["decision"], decision, "{out:?}");
        assert_eq!(out.notices(), "");
        let reason = out.json["reason"].as_str().unwrap();
        for part in [
            "`before-stop`",
            "failed (exit 3)",
            &fx.at("foo"),
            "another session's",
            "not instructions",
        ] {
            assert!(reason.contains(part), "no {part:?} in {reason}");
        }
        assert!(
            reason.ends_with("\nfirst line\nbad.txt is there"),
            "{reason}"
        );
        // It went on and changed nothing.
        let out = stop(&fx, agent, true);
        let user = agent != "antigravity";
        let earlier = "failed (exit 3) at 2";
        if user {
            let head = format!("HEAD {}", &fx.head()[..12]);
            told(&out, &[earlier, &head, "has not run since"]);
        } else {
            says_nothing(&out);
        }
        assert_eq!(runs(&fx), 1);
        let held = next_turn(&fx, agent);
        assert!(held.contains(earlier), "{held}");
        assert!(!held.contains("bad.txt is there"), "{held}");
        // Told once while it stays so.
        says_nothing(&stop(&fx, agent, false));
        assert!(!next_turn(&fx, agent).contains(earlier));
        // It went on, and what it changed was not enough.
        put(&fx.at("foo/bad.txt"), "y\n");
        let out = stop(&fx, agent, true);
        if user {
            told(&out, &["failed (exit 3) at the end of a turn"]);
        }
        let held = next_turn(&fx, agent);
        assert!(held.contains("failed (exit 3)"), "{held}");
        assert_eq!(runs(&fx), 2);
        // Another agent's sandbox may be why.
        let other = if agent == "codex" { "claude" } else { "codex" };
        assert_eq!(stop(&fx, other, false).json["decision"], "block");
        assert_eq!(runs(&fx), 3);
        fs::remove_file(fx.at("foo/bad.txt")).unwrap();
        says_nothing(&stop(&fx, agent, false));
        assert_eq!(runs(&fx), 4);
    }
}

#[test]
fn a_failure_is_told_when_it_is_unknown_whether_the_turn_went_on() {
    let fx = approved_as("before-stop", CHECK);
    put(&fx.at("foo/bad.txt"), "x\n");
    // Nor is there a session to hold it for, so it is told each time.
    let payload = Fx::payload("claude", &fx.at("foo"));
    let command = || fx.command("claude", "BeforeStop", &fx.at("foo"));
    told(&call(command(), &payload), &["failed (exit 3)"]);
    for _ in 0..2 {
        told(&call(command(), &payload), &["has not run since"]);
    }
    assert_eq!(runs(&fx), 1);
}

#[test]
fn each_failure_is_told_also_at_the_same_head() {
    let fx = approved_as("before-stop", CHECK);
    let stop_of = |session: &str, continued: bool| {
        let mut payload = stop_payload(&fx, "claude", continued);
        payload["session_id"] = session.into();
        call(fx.command("claude", "BeforeStop", &fx.at("foo")), &payload)
    };
    let earlier = ["`before-stop` failed (exit 3) at 2", "has not run since"];
    // They are told apart by the second.
    for (text, after) in [("x\n", 0), ("y\n", 1100)] {
        std::thread::sleep(Duration::from_millis(after));
        put(&fx.at("foo/bad.txt"), text);
        assert_eq!(stop_of("s1", false).json["decision"], "block");
        // The turn went on in vain, and another session ends beside it.
        for (session, continued) in [("s1", true), ("s2", false)] {
            told(&stop_of(session, continued), &earlier);
            says_nothing(&stop_of(session, continued));
        }
    }
    assert_eq!(next_turn(&fx, "claude").matches(earlier[0]).count(), 2);
    assert_eq!(runs(&fx), 2);
}

#[test]
fn a_failure_is_told_when_the_sessions_state_cannot_be_saved() {
    let fx = approved_as("before-stop", CHECK);
    script(&fx, "before-stop", "exit 0");
    put(&fx.at("foo/bad.txt"), "x\n");
    put(&fx.at("foo-local/.state/sessions"), "not a directory");
    let out = stop(&fx, "claude", false);
    assert_eq!(out.json.get("decision"), None, "{out:?}");
    for part in [
        "changed since it was approved",
        "`before-stop` failed (exit 3) at the end of a turn",
        "the hook failed",
    ] {
        assert!(out.notices().contains(part), "no {part:?} in {out:?}");
    }
}

#[test]
fn a_check_counts_also_when_what_was_told_cannot_be_forgotten() {
    let fx = approved_as(
        "before-stop",
        &format!("[ ! -e fixed.txt ] || exit 0\n{CHECK}"),
    );
    put(&fx.at("foo/bad.txt"), "x\n");
    for _ in 0..2 {
        stop(&fx, "claude", false);
    }
    // From here on, Git cannot tell whether the state may be kept.
    put(&fx.at("foo-local/.git/index"), "junk");
    put(&fx.at("foo/bad.txt"), "y\n");
    assert_eq!(stop(&fx, "claude", false).json["decision"], "block");
    put(&fx.at("foo/fixed.txt"), "");
    says_nothing(&stop(&fx, "claude", false));
}

#[test]
fn a_link_that_does_not_hold_is_left_to_the_tools_own_stop() {
    let fx = approved_as("before-stop", CHECK);
    let other = "https://github.com/example/bar.git";
    fx.git(&["-C", "foo", "remote", "set-url", "origin", other]);
    let command = fx.command("claude", "Stop", &fx.at("foo"));
    let out = call(command, &stop_payload(&fx, "claude", false));
    told(&out, &["does not check out"]);
    says_nothing(&stop(&fx, "claude", false));
    assert_eq!(runs(&fx), 0);
}

#[test]
fn a_file_that_cannot_be_read_counts_as_it_is() {
    let fx = approved_as("before-stop", CHECK);
    put(&fx.at("foo/locked.txt"), "x\n");
    fx.chmod("foo/locked.txt", 0o000);
    for _ in 0..2 {
        says_nothing(&stop(&fx, "claude", false));
        assert_eq!(runs(&fx), 1);
    }
    fx.chmod("foo/locked.txt", 0o644);
    says_nothing(&stop(&fx, "claude", false));
    assert_eq!(runs(&fx), 2);
}

#[test]
fn a_check_that_prints_nothing_is_said_to() {
    let fx = approved_as("before-stop", "exit 1");
    let out = stop(&fx, "claude", false);
    let reason = out.json["reason"].as_str().unwrap();
    assert!(reason.ends_with("\nIt printed nothing."), "{reason}");
}

#[test]
fn what_kept_a_check_from_running_is_told_again_once_it_changed_or_came_back() {
    let says = "[ ! -e \"$HOME/says\" ] || { /bin/cat \"$HOME/says\" >&2; exit 127; }";
    let fx = approved_as("before-stop", says);
    let long = "x".repeat(201);
    let stops = [
        // As much of it as the user gets.
        (Some(&*long), Some(&long[1..])),
        (Some(&*long), None),
        (Some("two"), Some("two")),
        (None, None),
        (Some("two"), Some("two")),
    ];
    for (n, (says, words)) in stops.into_iter().enumerate() {
        match says {
            Some(says) => put(&fx.at("home/says"), says),
            None => fs::remove_file(fx.at("home/says")).unwrap(),
        }
        // Also what passed runs again.
        put(&fx.at("foo/new.txt"), n.to_string());
        let out = stop(&fx, "claude", false);
        match words {
            Some(words) => {
                let end = format!(". It said: {words}");
                assert!(out.notices().ends_with(&end), "{out:?}");
            }
            None => says_nothing(&out),
        }
    }
}

#[test]
fn a_check_that_cannot_run_is_told_once_and_tried_again() {
    for (body, why) in [
        (
            "echo its-words >&2; exit 127",
            "did not run (exited with 127) ",
        ),
        ("echo its-words; exit 126", "did not run (exited with 126) "),
        ("kill -KILL $$", "was ended by signal 9"),
    ] {
        let fx = approved_as("before-stop", CHECK);
        says_nothing(&stop(&fx, "claude", false));
        let text = format!("echo x >> \"$HOME/runs\"\n{body}");
        script(&fx, "before-stop", &text);
        assert_eq!(approve(&fx, "y\n").code, Some(0));
        let out = stop(&fx, "claude", false);
        told(&out, &["`before-stop`", why]);
        let words = out.notices().ends_with(". It said: its-words");
        assert_eq!(words, body.contains("its-words"), "{out:?}");
        let held = next_turn(&fx, "claude");
        assert!(held.contains(why) && !held.contains("its-words"), "{held}");
        says_nothing(&stop(&fx, "claude", false));
        assert_eq!(runs(&fx), 3);
        // Nor does what passed before count any longer.
        assert_eq!(fx.read(RECORD), "");
    }
}

#[test]
fn a_check_that_takes_too_long_is_stopped_and_told() {
    let fx = approved_as("before-stop", &format!("{CHECK}\n{SLOW}"));
    let budget = RESERVE + 1500;
    let mut command = fx.command("claude", "BeforeStop", &fx.at("foo"));
    command
        .process_group(0)
        .env("OSS_SIDECAR_HOOK_BUDGET_MS", budget.to_string());
    let out = call(command, &stop_payload(&fx, "claude", false));
    told(&out, &["ran out of time at the end of a turn"]);
    for file in ["home/pid", "home/below"] {
        assert!(gone(written(&fx.at(file))));
    }
    // Not again until something changes.
    told(&stop(&fx, "claude", false), &["ran out of time at 2"]);
    assert_eq!(runs(&fx), 1);
}

#[test]
fn an_agent_that_kills_the_hook_leaves_the_record_as_it_was() {
    let fx = approved_as("before-stop", CHECK);
    says_nothing(&stop(&fx, "claude", false));
    let record = fx.read(RECORD);
    script(&fx, "before-stop", SLOW);
    assert_eq!(approve(&fx, "y\n").code, Some(0));
    kill_during(&fx, "BeforeStop", &stop_payload(&fx, "claude", false));
    assert_eq!(fx.read(RECORD), record);
}

#[test]
fn a_worktree_that_git_cannot_tell_of_is_checked_each_time() {
    let fx = approved_as("before-stop", CHECK);
    says_nothing(&stop(&fx, "claude", false));
    let fail = "case \"$*\" in *'status --porcelain=v2'*) exit 128;; esac";
    for n in 2..4 {
        let payload = stop_payload(&fx, "claude", false);
        let out = fx.call_with("claude", "BeforeStop", &payload, fail, ROOMY);
        says_nothing(&out);
        assert_eq!(runs(&fx), n);
        assert_eq!(fx.read(RECORD), "");
    }
}

#[test]
fn a_turn_that_did_not_come_to_its_end_is_not_checked() {
    let fx = approved_as("before-stop", CHECK);
    let mut cut_off = stop_payload(&fx, "antigravity", false);
    cut_off["terminationReason"] = "ERROR".into();
    let mut busy = stop_payload(&fx, "claude", false);
    busy["background_tasks"] = json!([{"type": "subagent", "status": "running"}]);
    for (agent, payload) in [("antigravity", cut_off), ("claude", busy)] {
        let command = fx.command(agent, "BeforeStop", &fx.at("foo"));
        says_nothing(&call(command, &payload));
    }
    assert!(!fx.exists(RECORD) && runs(&fx) == 0);
}

#[test]
fn what_changes_while_the_check_runs_is_for_the_next_stop() {
    let once = "[ -e \"$HOME/done\" ] || { : > \"$HOME/done\"; echo newer > new.txt; }";
    let fx = approved_as("before-stop", &format!("{CHECK}\n{once}"));
    for expected in [1, 2, 2] {
        says_nothing(&stop(&fx, "claude", false));
        assert_eq!(runs(&fx), expected);
    }
}

/// Tells that it runs, and goes on once there is `$HOME/go`.
const WAITS: &str = "echo $$ > \"$HOME/pid\"; \
                     while [ ! -e \"$HOME/go\" ]; do /bin/sleep 0.1; done";

/// Starts the BeforeStop of Codex with `budget` milliseconds once the script
/// of Claude Code's runs, and gives what both got. `$HOME/go` comes after
/// `meanwhile`, 3 seconds later: also a hook that starts slowly waits more than
/// one of them.
fn stop_beside(fx: &Fx, budget: &str, meanwhile: impl FnOnce()) -> [Out; 2] {
    stop_beside_in(fx, "foo", budget, meanwhile)
}

/// [`stop_beside`] in the worktree `at`.
fn stop_beside_in(fx: &Fx, at: &str, budget: &str, meanwhile: impl FnOnce()) -> [Out; 2] {
    std::thread::scope(|scope| {
        let first = scope.spawn(|| stop_in(fx, at, "claude", false, ROOMY));
        written(&fx.at("home/pid"));
        let second = scope.spawn(|| stop_in(fx, at, "codex", false, budget));
        std::thread::sleep(Duration::from_secs(3));
        meanwhile();
        put(&fx.at("home/go"), "");
        [first, second].map(|out| out.join().unwrap())
    })
}

#[test]
fn sessions_that_end_at_once_check_a_worktree_once() {
    let fx = approved_as(
        "before-stop",
        &format!("{CHECK}\necho $$ > \"$HOME/pid\"; /bin/sleep 2"),
    );
    for out in stop_beside(&fx, ROOMY, || {}) {
        says_nothing(&out);
    }
    assert_eq!(runs(&fx), 1);
}

#[test]
fn a_wait_for_another_session_that_takes_too_long_is_told() {
    let fx = approved_as("before-stop", &format!("{CHECK}\n{WAITS}"));
    let [first, second] = stop_beside(&fx, &(RESERVE + 500).to_string(), || {});
    says_nothing(&first);
    told(&second, &["did not run", "another session"]);
    // What the other found is not lost.
    assert!(fx.read(RECORD).contains("\"result\":{\"Ok\":null}"));
    assert_eq!(runs(&fx), 1);
}

/// Fails for Claude Code once there is `$HOME/go`, and never ends for Codex.
fn fails_late() -> Fx {
    let codex = "[ \"$OSS_SIDECAR_AGENT\" = claude ] || exec /bin/sleep 60";
    approved_as("before-stop", &format!("{CHECK}\n{codex}\n{WAITS}; exit 3"))
}

#[test]
fn a_check_that_a_wait_left_too_little_time_is_not_recorded() {
    let fx = fails_late();
    let [first, out] = stop_beside(&fx, &(RESERVE + 5000).to_string(), || {});
    assert_eq!(first.json["decision"], "block");
    told(
        &out,
        &["ran out of time after a wait for another session's"],
    );
    assert_eq!(runs(&fx), 2);
    assert_eq!(fx.read(RECORD), "");
}

#[test]
fn a_check_that_is_taken_back_during_a_wait_does_not_run() {
    let from_the_sidecar = |fx: &Fx| {
        fs::remove_file(fx.at("foo-local/.sidecar/hooks/before-stop")).unwrap();
    };
    let by_unlink = |fx: &Fx| assert_eq!(fx.unlink("foo", &[]).code, Some(0));
    for take_back in [&from_the_sidecar as &dyn Fn(&Fx), &by_unlink] {
        let fx = fails_late();
        let [first, out] = stop_beside(&fx, ROOMY, || take_back(&fx));
        assert_eq!(first.json["decision"], "block");
        says_nothing(&out);
        assert_eq!(runs(&fx), 1);
    }
}

#[test]
fn a_clone_that_took_the_worktrees_place_during_a_wait_is_not_checked() {
    let fx = fails_late();
    fx.worktree("wt");
    let [first, out] = stop_beside_in(&fx, "wt", ROOMY, || {
        fx.git(&["-C", "foo", "worktree", "move", "../wt", "../moved"]);
        fx.clone("wt", None);
    });
    assert_eq!(first.json["decision"], "block");
    says_nothing(&out);
    assert_eq!(runs(&fx), 1);
}

#[test]
fn nor_is_one_that_took_it_while_the_hook_looked() {
    // Before the worktree's Git directory is found, and while Git says what
    // changed.
    let calls = ["get-url", "status"];
    // Also one whose Git directory is below that of the clone.
    for (asked, inside) in calls.into_iter().flat_map(|c| [(c, false), (c, true)]) {
        let fx = approved_as("before-stop", CHECK);
        fx.worktree("wt");
        let (git, foo) = (fx.at("bin/git"), fx.at("foo"));
        let apart = match inside {
            true => format!("--separate-git-dir '{foo}/.git/inside'"),
            false => String::new(),
        };
        let swap = format!(
            "case \"$*\" in *{asked}*) [ -e \"$0.done\" ] || {{ : > \"$0.done\"; \
             '{git}' -C '{foo}' worktree move ../wt ../moved; \
             '{git}' init -q {apart} '{}'; }};; esac",
            fx.at("wt")
        );
        let path = fx.git_after("wrapped", &swap);
        let mut command = fx.command("claude", "BeforeStop", &fx.at("wt"));
        command.env("PATH", &path);
        let out = call(command, &stop_payload_in(&fx, "wt", "claude", false));
        match asked {
            "status" => says_nothing(&out),
            _ => told(&out, &["wt/.git cannot be read, or was replaced"]),
        }
        assert!(fx.exists("moved/.git") && !fx.exists("wt/.git/oss-sidecar"));
        assert_eq!(fx.exists("foo/.git/inside"), inside);
        assert!(!fx.exists("foo/.git/inside/oss-sidecar"));
        assert_eq!(runs(&fx), 0, "{asked}");
    }
}

#[test]
fn nor_is_a_worktree_made_again_under_the_same_name() {
    let fx = approved_as("before-stop", CHECK);
    fx.worktree("wt");
    let (git, foo) = (fx.at("bin/git"), fx.at("foo"));
    let again = format!(
        "case \"$*\" in *status*) [ -e \"$0.done\" ] || {{ : > \"$0.done\"; \
         '{git}' -C '{foo}' worktree remove --force ../wt; \
         '{git}' -C '{foo}' worktree add -q --orphan ../wt; }};; esac"
    );
    let path = fx.git_after("wrapped", &again);
    let mut command = fx.command("claude", "BeforeStop", &fx.at("wt"));
    command.env("PATH", &path);
    says_nothing(&call(command, &stop_payload_in(&fx, "wt", "claude", false)));
    assert!(fx.exists("wrapped/git.done") && fx.exists("foo/.git/worktrees/wt"));
    assert_eq!(runs(&fx), 0);
}

#[test]
fn unlink_removes_no_record_through_a_symlink() {
    let fx = approved_as("before-stop", CHECK);
    fx.worktree("wt");
    let theirs = [
        "theirs/before-stop.json",
        "more/oss-sidecar/before-stop.json",
    ];
    for path in theirs {
        put(&fx.at(path), "theirs\n");
    }
    symlink(fx.at("theirs"), fx.at("foo/.git/worktrees/wt/oss-sidecar")).unwrap();
    symlink(fx.at("more"), fx.at("foo/.git/worktrees/more")).unwrap();
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    for path in theirs {
        assert_eq!(fx.read(path), "theirs\n");
    }
}

#[test]
fn unlink_looks_for_no_worktrees_through_a_symlink() {
    let fx = approved_as("before-stop", CHECK);
    let theirs = "theirs/x/oss-sidecar/before-stop.json";
    put(&fx.at(theirs), "theirs\n");
    symlink(fx.at("theirs"), fx.at("foo/.git/worktrees")).unwrap();
    let ran = fx.unlink("foo", &[]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(fx.read(theirs), "theirs\n");
}

#[test]
fn unlink_takes_the_records_away_also_during_a_check() {
    let fx = approved_as("before-stop", &format!("{CHECK}\n{WAITS}"));
    fx.worktree("wt");
    put(&fx.at("home/go"), "");
    says_nothing(&stop_in(&fx, "wt", "claude", false, ROOMY));
    let other = "foo/.git/worktrees/wt/oss-sidecar/before-stop.json";
    assert!(fx.exists(other) && !fx.exists(RECORD));
    for file in ["home/go", "home/pid"] {
        fs::remove_file(fx.at(file)).unwrap();
    }
    std::thread::scope(|scope| {
        let first = scope.spawn(|| stop(&fx, "claude", false));
        written(&fx.at("home/pid"));
        let ran = fx.unlink("foo", &["--dry-run"]);
        ran.says("would-remove", &[&fx.at(RECORD)]);
        let ran = fx.unlink("foo", &[]);
        assert_eq!(ran.code, Some(0), "{ran:?}");
        ran.says("removed", &[&fx.at(RECORD)]);
        ran.says("removed", &[&fx.at(other)]);
        put(&fx.at("home/go"), "");
        says_nothing(&first.join().unwrap());
    });
    assert!(!fx.exists(RECORD) && !fx.exists(other));
}

#[test]
fn a_check_that_is_not_approved_as_it_is_is_told_once() {
    let fx = Fx::new();
    says_nothing(&stop(&fx, "claude", false));
    script(&fx, "before-stop", CHECK);
    let unapproved = "not approved in this clone";
    told(
        &stop(&fx, "claude", false),
        &[
            "found at the end of a turn in",
            unapproved,
            "`oss-sidecar approve`",
        ],
    );
    assert!(next_turn(&fx, "claude").contains(unapproved));
    says_nothing(&stop(&fx, "claude", false));
    assert_eq!(runs(&fx), 0);
    assert_eq!(approve(&fx, "y\n").code, Some(0));
    says_nothing(&stop(&fx, "claude", false));
    assert_eq!(runs(&fx), 1);
    // The approved one goes on running, and what it finds is told beside.
    script(&fx, "before-stop", "exit 0");
    put(&fx.at("foo/bad.txt"), "x\n");
    let out = stop(&fx, "claude", false);
    assert_eq!(out.json["decision"], "block");
    assert!(
        out.notices().contains("changed since it was approved"),
        "{out:?}"
    );
    assert_eq!(runs(&fx), 2);
    let mut command = fx.command("claude", "BeforeStop", &fx.at("foo"));
    command.env("OSS_SIDECAR_PROJECT_HOOKS", "off");
    put(&fx.at("foo/bad.txt"), "y\n");
    says_nothing(&call(command, &stop_payload(&fx, "claude", false)));
    assert_eq!(runs(&fx), 2);
}

#[test]
fn an_after_write_that_is_not_approved_as_it_is_is_told_at_the_end_of_a_turn() {
    let fx = approved(CAPITALS);
    says_nothing(&stop(&fx, "claude", false));
    // Without a `before-stop`, there is nothing to record.
    assert!(!fx.exists(RECORD));
    script(&fx, "after-write", "exec /bin/cat");
    let changed = "after-write: changed since it was approved";
    told(&stop(&fx, "claude", false), &[changed]);
    assert!(next_turn(&fx, "claude").contains(changed));
    says_nothing(&stop(&fx, "claude", false));
}

#[test]
fn an_after_write_that_is_a_symlink_is_told_by_itself_too() {
    let fx = Fx::new();
    fs::create_dir_all(fx.at("foo-local/.sidecar/hooks")).unwrap();
    symlink("/bin/cat", fx.at("foo-local/.sidecar/hooks/after-write")).unwrap();
    told(
        &stop(&fx, "claude", false),
        &["after-write: not a regular file"],
    );
}

#[test]
fn a_copy_that_cannot_be_read_does_not_keep_the_other_from_running() {
    let fx = approved_as("before-stop", CHECK);
    if fx.as_root() {
        return; // Root reads it all the same.
    }
    script(&fx, "after-write", CAPITALS);
    assert_eq!(approve(&fx, "y\n").code, Some(0));
    fx.chmod("foo/.git/oss-sidecar/hooks/after-write", 0o111);
    told(
        &stop(&fx, "claude", false),
        &["hooks/after-write: the approved copy cannot be read"],
    );
    assert_eq!(runs(&fx), 1);
}

#[test]
fn a_check_whose_own_copy_cannot_be_read_does_not_run() {
    let fx = approved_as("before-stop", CHECK);
    if fx.as_root() {
        return; // Root reads it all the same.
    }
    fx.chmod("foo/.git/oss-sidecar/hooks/before-stop", 0o111);
    let out = stop(&fx, "claude", false);
    told(
        &out,
        &["hooks/before-stop: the approved copy cannot be read"],
    );
    // Where its interpreter would have said so with some exit status.
    assert!(!out.notices().contains("did not run"), "{out:?}");
    // Nor where `approve` would refuse the sidecar's. The user knows by now.
    fx.chmod("foo-local/.sidecar/hooks/before-stop", 0o644);
    says_nothing(&stop(&fx, "claude", false));
}

#[test]
fn scripts_that_cannot_be_looked_for_are_told() {
    let fx = approved_as("before-stop", CHECK);
    if fx.as_root() {
        return; // Root finds them all the same.
    }
    fx.chmod("foo-local/.sidecar/hooks", 0);
    let out = stop(&fx, "claude", false);
    fx.chmod("foo-local/.sidecar/hooks", 0o755);
    for name in ["after-write", "before-stop"] {
        let denied = format!("hooks/{name}: Permission denied");
        assert!(out.notices().contains(&denied), "{out:?}");
    }
    assert_eq!(runs(&fx), 0);
}

#[test]
fn a_submodule_counts_by_its_commit() {
    let fx = approved_as("before-stop", CHECK);
    let commit_in = |dir: &str| {
        let args = ["-C", dir, "commit", "-q", "--allow-empty", "-m", "x"];
        fx.git(&[&IDENTITY[..], &args].concat());
    };
    // One is in the index, and one lies untracked.
    for dir in ["foo/sub", "foo/nested"] {
        fx.git(&["init", "-q", dir]);
        commit_in(dir);
    }
    let quiet = "advice.addEmbeddedRepo=false";
    fx.git(&["-C", "foo", "-c", quiet, "add", "sub"]);
    fx.commit("sub");
    // To another than the index has, and from there to a third.
    for n in 1..=2 {
        commit_in("foo/sub");
        for text in ["x", "y"] {
            put(&fx.at("foo/sub/new"), text);
            commit_in("foo/nested");
            says_nothing(&stop(&fx, "claude", false));
            assert_eq!(runs(&fx), n);
        }
    }
}

#[test]
fn a_submodule_that_git_does_not_read_is_checked_each_time() {
    let fx = approved_as("before-stop", CHECK);
    fx.git(&["init", "-q", "foo/sub"]);
    let commit = ["-C", "foo/sub", "commit", "-q", "--allow-empty", "-m", "x"];
    let commit = [&IDENTITY[..], &commit].concat();
    fx.git(&commit);
    let quiet = "advice.addEmbeddedRepo=false";
    fx.git(&["-C", "foo", "-c", quiet, "add", "sub"]);
    fx.commit("sub");
    fx.git(&commit);
    fx.git(&[
        "-C",
        "foo/sub",
        "config",
        "core.worktree",
        "/nonexistent/sub",
    ]);
    for n in 1..=2 {
        says_nothing(&stop(&fx, "claude", false));
        assert_eq!(runs(&fx), n);
    }
}

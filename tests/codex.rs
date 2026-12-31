//! `codex` with a script in place of Codex that prints its arguments: what
//! it starts, and what it refuses to start.

mod support;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::os::unix::process::ExitStatusExt;

use support::executable;
use support::fresh::Fresh;
use support::linked::{Linked, put, told};

const OWN: &str = "foo/.codex/config.toml";
const MARKERS: &str = "project_root_markers = []\n";

/// A linked checkout, with a `codex` that prints its arguments, one a line.
fn ready() -> Fresh {
    let fx = Fresh::linked();
    codex(&fx, "printf '%s\\n' \"$@\"");
    fx
}

fn codex(fx: &Fresh, body: &str) {
    executable(&fx.at("bin/codex"), &format!("#!/bin/sh\n{body}\n"), 0o755);
}

/// The arguments Codex gets from `codex` with `args` in `cwd`, which says
/// nothing itself.
#[track_caller]
fn starts(fx: &Fresh, cwd: &str, args: &[&str]) -> Vec<String> {
    let (code, out, err) = fx.run(cwd, &[&["codex"], args].concat());
    assert_eq!((code, err.as_str()), (Some(0), ""), "{args:?}");
    out.lines().map(str::to_owned).collect()
}

/// What `codex` with `args` in `cwd` says when it does not start Codex.
#[track_caller]
fn refused(fx: &Fresh, cwd: &str, args: &[&str]) -> String {
    let (code, out, err) = fx.run(cwd, &[&["codex"], args].concat());
    assert_eq!((code, out.as_str()), (Some(2), ""), "{args:?}: {err}");
    assert!(err.starts_with("oss-sidecar codex: "), "{err}");
    err
}

/// Asserts that the one thing in the way in `cwd` is `path`, for this
/// reason, and returns all that `codex` says.
#[track_caller]
fn foreign(fx: &Fresh, cwd: &str, path: &str, why: &str) -> String {
    let err = refused(fx, cwd, &[]);
    let lines: Vec<&str> = err.lines().filter(|line| line.starts_with("  ")).collect();
    let [line] = lines[..] else {
        panic!("{err}");
    };
    let path = format!("  {}: ", fx.at(path));
    assert!(line.starts_with(&path) && line.contains(why), "{err}");
    err
}

/// The path of the user's Codex file `name`, with `text`.
fn user_file(fx: &Linked, name: &str, text: &str) -> String {
    let path = fx.at(&format!("home/.codex/{name}"));
    put(&path, text);
    path
}

#[test]
fn a_new_session_gets_the_sidecar_and_a_continued_one_does_not() {
    let fx = ready();
    let store = fx.at("foo-local");
    let grant = ["--add-dir", &store];
    for args in [
        &[][..],
        &["exec", "--json", "go"],
        &["exec", "--help"],
        &["exec", "--effort", "high", "go"],
        &["--", "-C"],
        &["--add-dir", "/a", "-p", "nosuch"],
    ] {
        assert_eq!(starts(&fx, "foo", args), [&grant, args].concat());
    }
    for args in [
        &["resume", "--last"][..],
        &["exec", "fix it", "fork", "id"],
        &["-m", "fork", "--", "x"],
    ] {
        let (code, out, err) = fx.run("foo", &[&["codex"], args].concat());
        assert_eq!(code, Some(0), "{args:?}: {err}");
        assert_eq!(out.lines().collect::<Vec<_>>(), args);
        let why = "oss-sidecar codex: a session that is resumed or forked keeps its own";
        assert!(err.starts_with(why) && err.lines().count() == 1, "{err}");
    }
    assert!(refused(&fx, "foo", &["-C", "/tmp"]).contains("--cd"));
}

#[test]
fn help_alone_tells_what_the_command_does() {
    // Also where it would start nothing.
    let fx = ready();
    for (cwd, arg) in [("foo", "--help"), (".", "-h")] {
        let (code, out, err) = fx.run(cwd, &["codex", arg]);
        assert_eq!((code, err.as_str()), (Some(0), ""));
        for part in ["--add-dir", "--worktree", "run: command codex --help"] {
            assert!(out.contains(part), "{out}");
        }
    }
}

#[test]
fn codex_is_started_once_in_place_of_the_command() {
    let fx = Fresh::linked();
    // It gets the environment as it was, and dies of a SIGPIPE.
    let log = fx.at("log");
    let body = format!("echo \"$$ $GIT_DIR ${{GIT_NO_LAZY_FETCH-unset}}\" >> '{log}'\nexit 7");
    codex(&fx, &body);
    for lazy in ["unset", "0"] {
        let mut command = fx.command("foo", &["codex"]);
        command.env("GIT_DIR", "/elsewhere");
        if lazy != "unset" {
            command.env("GIT_NO_LAZY_FETCH", lazy);
        }
        let mut child = command.spawn().unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(7));
        let calls = fx.read("log");
        assert_eq!(calls, format!("{} /elsewhere {lazy}\n", child.id()));
        fs::remove_file(&log).unwrap();
    }

    codex(&fx, "kill -PIPE $$\nexit 0");
    let status = fx.command("foo", &["codex"]).status().unwrap();
    assert_eq!(status.signal(), Some(libc::SIGPIPE));
}

#[test]
fn an_argument_that_is_not_utf8_reaches_codex() {
    let fx = ready();
    let prompt = OsStr::from_bytes(b"caf\xe9");
    let out = fx.command("foo", &["codex", "exec"]).arg(prompt).output();
    let out = out.unwrap();
    assert!(out.stdout.ends_with(b"\nexec\ncaf\xe9\n"), "{out:?}");
}

#[test]
fn what_cannot_be_started_exits_2() {
    let fx = Fresh::linked();
    executable(&fx.at("bin/codex"), "#!/nonexistent/sh\n", 0o755);
    assert!(refused(&fx, "foo", &[]).contains(&fx.at("bin/codex")));
    fs::remove_file(fx.at("bin/codex")).unwrap();
    assert!(refused(&fx, "foo", &[]).contains("codex is not on PATH"));
}

#[test]
fn it_runs_only_in_a_checkout_whose_link_was_verified() {
    let fx = ready();
    assert!(refused(&fx, "foo-local", &[]).contains("this is the sidecar"));
    assert!(refused(&fx, ".", &[]).contains("neither a sidecar nor a linked"));
    fx.manifest(99, "");
    assert!(refused(&fx, "foo", &[]).contains("upgrade oss-sidecar"));
    // A broken table of another module is not in the way.
    fx.manifest(1, "[handoff]\nheadings = 1\n");
    starts(&fx, "foo", &[]);
    let mut record = fx.record();
    record["store"] = "/elsewhere".into();
    fx.set_record(&record);
    let err = refused(&fx, "foo", &[]);
    assert!(err.contains("has not verified"), "{err}");
}

#[test]
fn what_the_tool_did_not_write_is_refused() {
    let fx = ready();
    let own = fs::read(fx.at(OWN)).unwrap();
    put(&fx.at("foo/.codex/rules/a.rules"), "");
    foreign(&fx, "foo", "foo/.codex/rules/a.rules", "not written by");
    fs::remove_file(fx.at("foo/.codex/rules/a.rules")).unwrap();
    foreign(&fx, "foo", "foo/.codex/rules/", "an empty directory");
    fs::remove_dir(fx.at("foo/.codex/rules")).unwrap();

    // Another sidecar's, one that is a directory, and none.
    put(&fx.at(OWN), fx.codex("/elsewhere"));
    foreign(&fx, "foo", OWN, "not written by");
    fs::remove_file(fx.at(OWN)).unwrap();
    foreign(&fx, "foo", "foo/.codex/", "an empty directory");
    fs::create_dir(fx.at(OWN)).unwrap();
    foreign(&fx, "foo", &format!("{OWN}/"), "an empty directory");
    fs::remove_dir(fx.at(OWN)).unwrap();

    // The same content where the tool does not write it.
    put(&fx.at(OWN), &own);
    put(&fx.at("foo/.codex/sub/config.toml"), &own);
    let err = foreign(&fx, "foo", "foo/.codex/sub/config.toml", "not written by");
    let run = "run with the same arguments: command codex";
    let directly = format!("{run} --add-dir {}\n", fx.at("foo-local"));
    for way in ["oss-sidecar link", &directly] {
        assert!(err.contains(way), "{err}");
    }
    // One that goes on gets no sidecar here either.
    let err = refused(&fx, "foo", &["resume", "--last"]);
    assert!(err.ends_with(&format!("{run}\n")), "{err}");
}

#[test]
fn a_symlink_is_refused_tracked_or_not() {
    let fx = ready();
    symlink("/etc", fx.at("foo/.codex/rules")).unwrap();
    foreign(&fx, "foo", "foo/.codex/rules", "a symlink");
    fx.git(&["-C", "foo", "add", "-f", ".codex/rules"]);
    foreign(&fx, "foo", "foo/.codex/rules", "a symlink");
    fs::remove_file(fx.at("foo/.codex/rules")).unwrap();

    fs::rename(fx.at(OWN), fx.at("own.toml")).unwrap();
    symlink(fx.at("own.toml"), fx.at(OWN)).unwrap();
    foreign(&fx, "foo", OWN, "a symlink");
    fs::remove_dir_all(fx.at("foo/.codex")).unwrap();
    fs::create_dir(fx.at("other")).unwrap();
    symlink(fx.at("other"), fx.at("foo/.codex")).unwrap();
    foreign(&fx, "foo", "foo/.codex", "a symlink");
}

#[test]
fn a_codex_that_is_a_file_or_missing_loads_nothing() {
    let fx = ready();
    fs::remove_dir_all(fx.at("foo/.codex")).unwrap();
    starts(&fx, "foo", &[]);
    fs::write(fx.at("foo/.codex"), "").unwrap();
    starts(&fx, "foo", &[]);
}

#[test]
fn each_layer_down_to_the_working_directory_is_checked() {
    let fx = ready();
    for path in ["foo/a/.codex/x", "foo/..pkg/.codex/x", "foo/[id]/.codex/x"] {
        put(&fx.at(path), "");
    }
    fs::create_dir(fx.at("foo/a/b")).unwrap();
    foreign(&fx, "foo/a/b", "foo/a/.codex/x", "not written by");
    foreign(&fx, "foo/..pkg", "foo/..pkg/.codex/x", "not written by");
    // Not on the way.
    starts(&fx, "foo", &[]);
    fx.git(&["-C", "foo", "add", "-f", "[id]/.codex/x"]);
    let (code, _, err) = fx.run("foo/[id]", &["codex"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(err.contains(&fx.at("foo/[id]/.codex/x")), "{err}");
}

#[test]
fn what_the_branch_tracks_is_told_and_starts() {
    let fx = ready();
    // What the tool would write is nothing to tell of.
    fx.git(&["-C", "foo", "add", "-f", ".codex/config.toml"]);
    starts(&fx, "foo", &[]);
    put(&fx.at("foo/.codex/rules/a.rules"), "");
    fx.git(&["-C", "foo", "add", "-f", ".codex/rules/a.rules"]);
    let (code, out, err) = fx.run("foo", &["codex", "exec", "go"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.ends_with("\nexec\ngo\n"), "{out}");
    let path = fx.at("foo/.codex/rules/a.rules");
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(err.contains(&format!("tracks {path};")), "{err}");

    // Of the directory that is left nothing is tracked.
    fs::remove_file(path).unwrap();
    foreign(&fx, "foo", "foo/.codex/rules/", "an empty directory");
}

#[test]
fn what_only_the_main_checkouts_branch_tracks_is_not_the_worktrees() {
    let fx = ready();
    fx.worktree("wt");
    assert_eq!(fx.link("wt", &[]).code, Some(0));
    put(&fx.at("foo/.codex/hooks.json"), "{}");
    fx.git(&["-C", "foo", "add", "-f", ".codex/hooks.json"]);
    let (code, _, err) = fx.run("wt", &["codex"]);
    assert_eq!(code, Some(0), "{err}");
    let want = format!("codex: Git tracks {};", fx.at("foo/.codex/hooks.json"));
    assert!(err.contains(&want), "{err}");
}

#[test]
fn a_file_is_not_tracked_for_what_was_below_its_name() {
    let fx = ready();
    fs::remove_file(fx.at(OWN)).unwrap();
    put(&fx.at(&format!("{OWN}/README.md")), "");
    fx.git(&["-C", "foo", "add", "-f", ".codex/config.toml/README.md"]);
    fs::remove_dir_all(fx.at(OWN)).unwrap();
    put(&fx.at(OWN), "model = 'x'\n");
    foreign(&fx, "foo", OWN, "not written by");
}

#[test]
fn a_linked_worktree_takes_in_the_main_checkouts_hooks() {
    let fx = ready();
    fx.worktree("wt");
    assert_eq!(fx.link("wt", &[]).code, Some(0));
    starts(&fx, "wt", &[]);
    put(&fx.at("foo/sub/.codex/hooks.json"), "{}");
    starts(&fx, "wt", &[]);
    fs::create_dir(fx.at("wt/sub")).unwrap();
    let why = "Codex takes this worktree's hooks from it";
    foreign(&fx, "wt/sub", "foo/sub/.codex/hooks.json", why);
    // Not a directory in the main checkout.
    fs::remove_dir_all(fx.at("foo/sub")).unwrap();
    fs::write(fx.at("foo/sub"), "").unwrap();
    starts(&fx, "wt/sub", &[]);
}

#[test]
fn variables_of_git_do_not_redirect_the_check() {
    let fx = ready();
    fx.git(&["init", "-q", "other"]);
    put(&fx.at("foo/.codex/extra"), "");
    let mut command = fx.command("foo", &["codex"]);
    command
        .env("GIT_DIR", fx.at("other/.git"))
        .env("GIT_WORK_TREE", fx.at("other"));
    let (code, _, err) = told(&mut command);
    assert_eq!(code, Some(2));
    assert!(err.contains(&fx.at("foo/.codex/extra")), "{err}");
}

#[test]
fn project_root_markers_are_refused_wherever_they_are_set() {
    let fx = ready();
    let config = user_file(&fx, "config.toml", MARKERS);
    let err = refused(&fx, "foo", &[]);
    assert!(err.contains(&format!("{config} sets project_root_markers")));
    fs::remove_file(config).unwrap();
    let err = refused(&fx, "foo", &["-c", "project_root_markers=[]"]);
    assert!(err.contains("-c option"), "{err}");

    let work = user_file(&fx, "work.config.toml", MARKERS);
    user_file(&fx, "plain.config.toml", "model = \"o3\"\n");
    put(&fx.at("home/x.config.toml"), MARKERS);
    for args in [
        &["-p", "work"][..],
        &["exec", "-pwork", "go"],
        &["-p", "plain", "exec", "-p", "work", "go"],
        &["resume", "--profile=work", "--last"],
    ] {
        assert!(refused(&fx, "foo", args).contains(&work), "{args:?}");
    }
    // Codex passes over a missing file, and refuses the other name itself.
    for name in ["plain", "nosuch", "../x"] {
        starts(&fx, "foo", &["-p", name]);
    }
}

#[test]
fn a_config_that_does_not_read_is_refused() {
    let fx = ready();
    let bad = user_file(&fx, "bad.config.toml", "model = [\n");
    let err = refused(&fx, "foo", &["-p", "bad"]);
    assert!(err.contains(&bad) && err.contains("cannot tell whether it sets project_root_markers"));
    let config = user_file(&fx, "config.toml", "model = [\n");
    assert!(refused(&fx, "foo", &[]).contains(&config));
}

#[test]
fn a_config_in_the_newer_toml_that_codex_reads_is_read() {
    let fx = ready();
    codex(&fx, "");
    let inline = "[mcp_servers.x]\nenv = {\n  A = \"1\",\n  B = \"2\",\n}\n";
    user_file(&fx, "config.toml", inline);
    starts(&fx, "foo", &[]);
}

#[test]
fn profiles_are_read_from_the_home_codex_takes() {
    let fx = ready();
    put(&fx.at("codex-home/work.config.toml"), MARKERS);
    starts(&fx, "foo", &["-p", "work"]);
    let with = |home: &str| {
        let mut command = fx.command("foo", &["codex", "-p", "work"]);
        told(command.env("CODEX_HOME", home))
    };
    for (home, why) in [
        (fx.at("codex-home").as_str(), "work.config.toml sets"),
        // From where Codex starts, which is here.
        ("../codex-home", "work.config.toml sets"),
        ("../missing", "is not a directory; Codex refuses to start"),
    ] {
        let (code, _, err) = with(home);
        assert_eq!(code, Some(2), "{home}");
        assert!(err.contains(why), "{err}");
    }
}

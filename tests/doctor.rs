//! `doctor` in a sidecar, a linked checkout and elsewhere, and with
//! `--global`, the registration that `setup` prints and a script in place
//! of Codex.

mod support;

use std::fs;
use std::os::unix::fs::symlink;
use std::process::Command;

use oss_sidecar::codex::args::version as known;
use serde_json::{Value, json};
use support::executable;
use support::linked::{Linked, put, told};
use support::translated::TRANSLATIONS;

const EVENTS: [&str; 4] = ["SessionStart", "UserPromptSubmit", "PostToolUse", "Stop"];
const CODEX: &str = "home/.codex/hooks.json";
/// The hooks of the guard.
const GIT: [&str; 4] = ["pre-commit", "pre-merge-commit", "commit-msg", "pre-push"];

/// A home directory with the tool in `~/.local/bin`, the guard registered
/// in Git, and no agent yet.
fn home() -> Linked {
    let fx = Linked::checkout();
    fx.configure(&fx.guard_config());
    fs::create_dir_all(fx.at("home/.local/bin")).unwrap();
    executable(&tool(&fx), "#!/bin/sh\n", 0o755);
    fx
}

fn tool(fx: &Linked) -> String {
    fx.at("home/.local/bin/oss-sidecar")
}

/// What `setup` prints for `agent`.
fn snippet(fx: &Linked, agent: &str) -> Value {
    let (code, out, err) = fx.run(".", &["setup", agent, "--exe", &tool(fx)]);
    assert_eq!(code, Some(0), "{err}");
    serde_json::from_str(&out).unwrap()
}

/// Registers what `setup` prints for `agent` in `file`, changed by `edit`.
fn register(fx: &Linked, agent: &str, file: &str, edit: impl FnOnce(&mut Value)) {
    let mut snippet = snippet(fx, agent);
    edit(&mut snippet);
    put(&fx.at(file), snippet.to_string());
}

fn same(_: &mut Value) {}

/// The exit status of `command`, a `doctor`, and its findings as
/// `state: message`.
fn findings(command: &mut Command) -> (i32, Vec<String>) {
    let (code, out, err) = told(command);
    assert_eq!(err, "");
    let finding = |line: &str| {
        let (state, message) = line.split_once(' ').unwrap();
        format!("{state}: {}", message.trim_start())
    };
    (code.unwrap(), out.lines().map(finding).collect())
}

/// What `doctor --global`, run outside a repository with `env` besides,
/// finds of the agents, before which it finds Git's hooks in order.
fn doctor(fx: &Linked, env: &[(&str, &str)]) -> (i32, Vec<String>) {
    let mut command = fx.command(".", &["doctor", "--global"]);
    command.env("SHELL", "/bin/sh");
    command.envs(env.iter().copied());
    let (code, mut found) = findings(&mut command);
    let agents = found.split_off(GIT.len());
    assert_eq!(found, guarded());
    (code, agents)
}

/// The findings of a guard that Git runs.
fn guarded() -> [String; 4] {
    GIT.map(|event| format!("ok: git {event}"))
}

/// The findings of `doctor` in `state`.
fn found(fx: &Linked, state: &str) -> Vec<String> {
    let start = format!("{state}: ");
    let findings = doctor(fx, &[]).1.into_iter();
    findings
        .filter_map(|line| line.strip_prefix(&start).map(str::to_owned))
        .collect()
}

/// What came of asking Codex, where it is the only agent: the findings after
/// Claude Code's and those of Codex's events, before the shell's and
/// Antigravity's.
fn asked(findings: &[String]) -> &[String] {
    &findings[1 + EVENTS.len()..findings.len() - 2]
}

/// A hook of Codex's list at `place`, as `stop:0:0`, in `file`.
fn row(file: &str, place: &str, enabled: Value, trust: &str) -> Value {
    json!({
        "key": format!("{file}:{place}"), "sourcePath": file,
        "enabled": enabled, "trustStatus": trust,
    })
}

/// The registration in `file` as a Codex lists it that runs every hook.
fn running(file: &str) -> Vec<Value> {
    let places = [
        "session_start",
        "user_prompt_submit",
        "post_tool_use",
        "stop",
    ];
    places
        .map(|place| row(file, &format!("{place}:0:0"), true.into(), "trusted"))
        .to_vec()
}

/// A Codex of the version known, with hooks on, that lists `hooks` and gives
/// `warnings`.
fn codex(fx: &Linked, hooks: Vec<Value>, warnings: &[&str]) {
    let list = json!({"hooks": hooks, "warnings": warnings, "errors": []});
    codex_of(fx, &known(), true, list);
}

fn codex_of(fx: &Linked, version: &str, feature: bool, list: Value) {
    let user_agent = format!("oss-sidecar/{version} (test)");
    let feature = json!({"name": "hooks", "enabled": feature});
    let [first, features, hooks] = [
        json!({"id": 1, "result": {"userAgent": user_agent}}),
        json!({"id": 2, "result": {"data": [feature]}}),
        json!({"id": 3, "result": {"data": [list]}}),
    ]
    .map(|reply| reply.to_string());
    let body = format!(
        "while read -r line; do\n\
         case $line in\n\
         *'\"initialize\"'*) printf '%s\\n' '{first}' ;;\n\
         *experimentalFeature/list*) printf '%s\\n' '{features}' ;;\n\
         *hooks/list*) printf '%s\\n' '{hooks}' ;;\n\
         esac\n\
         done"
    );
    script(fx, &body);
}

fn script(fx: &Linked, body: &str) {
    executable(&fx.at("bin/codex"), &format!("#!/bin/sh\n{body}\n"), 0o755);
}

#[test]
fn what_setup_prints_is_ok_for_every_agent() {
    let fx = home();
    register(&fx, "claude", "home/.claude/settings.json", same);
    register(&fx, "codex", CODEX, same);
    register(&fx, "antigravity", "home/.gemini/config/hooks.json", same);
    // Another tool's hook of that place, listed first.
    let hooks = [running("/elsewhere/hooks.json"), running(&fx.at(CODEX))];
    codex(&fx, hooks.concat(), &["about another file"]);
    let (code, findings) = doctor(&fx, &[]);
    let mut want =
        vec!["note: claude: Project instructions is claude-md-or-agents-md (the default)".into()];
    want.extend(EVENTS.map(|event| format!("ok: claude {event}")));
    want.extend(EVENTS.map(|event| format!("ok: codex {event}")));
    want.extend(EVENTS.map(|event| format!("ok: codex {event}: enabled and trusted in Codex")));
    want.push("ok: /bin/sh -c true prints nothing".into());
    want.extend(
        ["SessionStart", "PreInvocation", "PostToolUse", "Stop"]
            .map(|event| format!("ok: antigravity {event}")),
    );
    assert_eq!((code, findings), (0, want));
}

#[test]
fn an_agent_that_is_not_there_is_skipped() {
    let fx = home();
    let (code, findings) = doctor(&fx, &[]);
    let skipped = [".claude", ".codex", ".gemini/config"];
    for (finding, directory) in findings.iter().zip(skipped) {
        let directory = fx.at(&format!("home/{directory}"));
        let want = format!("{directory} does not exist; skipped");
        assert!(
            finding.starts_with("note: ") && finding.ends_with(&want),
            "{finding}"
        );
    }
    // Nor is the shell of Codex's hooks checked.
    assert_eq!((code, findings.len()), (0, 3));

    // One that is, but without the hooks, is not. Codex is not asked then.
    fs::create_dir(fx.at("home/.codex")).unwrap();
    let place = fx.at(CODEX);
    let want =
        format!("codex: no oss-sidecar hook in {place}; oss-sidecar setup codex prints them");
    assert_eq!(found(&fx, "unregistered"), [want]);
    assert_eq!(doctor(&fx, &[]).0, 1);
}

#[test]
fn a_registration_that_differs_is_told() {
    let fx = home();
    let file = "home/.claude/settings.json";
    register(&fx, "claude", file, |snippet| {
        let hooks = &mut snippet["hooks"];
        hooks.as_object_mut().unwrap().remove("Stop");
        hooks["SessionStart"][0]["hooks"][0]["timeout"] = 99.into();
        hooks["PostToolUse"][0]["matcher"] = "Write".into();
        let twice = hooks["UserPromptSubmit"][0].clone();
        hooks["UserPromptSubmit"]
            .as_array_mut()
            .unwrap()
            .push(twice);
    });
    let place = fx.at(file);
    assert_eq!(
        found(&fx, "unregistered"),
        [format!(
            "claude Stop: no oss-sidecar hook in {place}; oss-sidecar setup claude prints it"
        )]
    );
    let differs = |event| {
        format!("claude {event}: differs from what oss-sidecar setup claude prints now; replace it")
    };
    let want = ["SessionStart", "PostToolUse"].map(differs);
    assert_eq!(found(&fx, "outdated"), want);
    let twice = format!("claude UserPromptSubmit: registered 2 times in {place}");
    assert_eq!(found(&fx, "duplicate"), [twice]);

    register(&fx, "claude", file, |snippet| {
        let hooks = &mut snippet["hooks"];
        hooks["SessionStart"][0]["hooks"][0]["if"] = "Bash(git *)".into();
        // Beside another's, and with a matcher that is none, it is the same.
        let other = json!({"type": "command", "command": "other"});
        let stop = hooks["Stop"][0]["hooks"].as_array_mut().unwrap();
        stop.insert(0, other);
        hooks["Stop"][0]["matcher"] = "".into();
        // No matcher group.
        hooks["UserPromptSubmit"] = hooks["UserPromptSubmit"][0]["hooks"].take();
    });
    let want = ["SessionStart", "UserPromptSubmit"].map(differs);
    assert_eq!(found(&fx, "outdated"), want);

    // A path that leads there only from some directories.
    let settings = fs::read_to_string(&place).unwrap();
    let relative = settings.replace(r#"\"$HOME\"/.local"#, "home/.local");
    assert_ne!(relative, settings);
    put(&place, relative);
    assert_eq!(found(&fx, "outdated"), EVENTS.map(differs));

    put(&place, settings);
    fs::remove_file(tool(&fx)).unwrap();
    assert_eq!(found(&fx, "missing").len(), EVENTS.len());
}

#[test]
fn hooks_that_a_setting_turns_off_are_told() {
    let fx = home();
    let hooks = "home/.gemini/config/hooks.json";
    register(&fx, "antigravity", hooks, |snippet| {
        snippet["oss-sidecar"]["enabled"] = false.into();
    });
    register(&fx, "claude", "home/.claude/settings.json", |settings| {
        settings["disableAllHooks"] = true.into();
        settings["pluginConfigs"] = json!({
            "agents-md@builtin": {"options": {"instructionFiles": "claude-md-and-agents-md"}}
        });
    });
    let settings = fx.at("home/.claude/settings.json");
    let want = [
        format!("claude: disableAllHooks is set in {settings}, so no hook runs"),
        format!(
            "antigravity: the entry oss-sidecar in {} is disabled",
            fx.at(hooks)
        ),
    ];
    assert_eq!(found(&fx, "disabled"), want);
    assert_eq!(found(&fx, "unregistered"), [""; 0]);
    let want = "claude: Project instructions is claude-md-and-agents-md \
                (pluginConfigs.agents-md@builtin)";
    assert!(found(&fx, "note").contains(&want.to_owned()));

    // Also when no hook is registered.
    register(&fx, "claude", "home/.claude/settings.json", |settings| {
        settings["hooks"].take();
        settings["pluginConfigs"] = json!({
            "agents-md@builtin": {"options": {"instructionFiles": "claude-md-and-agents-md"}}
        });
    });
    assert_eq!(found(&fx, "unregistered").len(), 1);
    assert!(found(&fx, "note").contains(&want.to_owned()));
}

#[test]
fn a_configuration_that_does_not_read_is_unchecked() {
    let fx = home();
    put(&fx.at("home/.claude/settings.json"), "[]");
    register(&fx, "codex", CODEX, same);
    put(&fx.at("home/.codex/config.toml"), "[features\n");
    let hooks = fx.at("home/.gemini/config/hooks.json");
    put(&hooks, "");
    fs::remove_file(&hooks).unwrap();
    symlink("missing", &hooks).unwrap();
    let (code, findings) = doctor(&fx, &[]);
    let of = |file: &str| format!("invalid: {}: ", fx.at(file));
    assert!(findings[0].starts_with(&of("home/.claude/settings.json")));
    assert!(findings[1].starts_with(&of("home/.codex/config.toml")));
    assert!(findings[2].starts_with(&of("home/.gemini/config/hooks.json")));
    assert_eq!((code, findings.len()), (2, 3), "{findings:?}");

    let looped = fx.at("loop");
    symlink("loop", &looped).unwrap();
    let (code, findings) = doctor(&fx, &[("CLAUDE_CONFIG_DIR", &looped)]);
    let why = format!("invalid: claude: {looped}: ");
    assert!(findings[0].starts_with(&why), "{findings:?}");
    assert_eq!(code, 2);
}

#[test]
fn what_the_shell_prints_is_told() {
    let fx = home();
    register(&fx, "codex", CODEX, same);
    codex(&fx, running(&fx.at(CODEX)), &[]);
    let shell = fx.at("sh");
    let with = |shell: &str| {
        let (code, mut findings) = doctor(&fx, &[("SHELL", shell)]);
        // Before Antigravity's.
        (code, findings.remove(findings.len() - 2))
    };
    let says = |body: &str| {
        executable(&shell, &format!("#!/bin/sh\n{body}\n"), 0o755);
        with(&shell)
    };
    let of = |rest: &str| format!("shell: {} -c true {rest}", fx.at("sh"));
    let (code, loud) = says("echo hello");
    assert!(loud.starts_with(&of("printed 'hello\\n'; Codex")), "{loud}");
    assert_eq!(code, 1);
    let (code, failing) = says("echo why >&2; exit 3");
    assert_eq!(
        failing,
        of("exited 3: why; Codex runs hooks this way if it uses this shell")
    );
    assert_eq!(code, 1);
    let (code, missing) = with("/nonexistent/sh");
    assert!(missing.starts_with("shell: /nonexistent/sh -c true: could not start"));
    assert_eq!(code, 2);
    let (code, unset) = with("");
    assert!(unset.starts_with("note: SHELL is not set"));
    assert_eq!(code, 0);
}

#[test]
fn codex_says_which_hooks_it_runs() {
    let fx = home();
    register(&fx, "codex", CODEX, |snippet| {
        // The last hook is second in its group, and in the second group.
        let other = json!({"type": "command", "command": "other"});
        let stop = snippet["hooks"]["Stop"].as_array_mut().unwrap();
        stop[0]["hooks"]
            .as_array_mut()
            .unwrap()
            .insert(0, other.clone());
        stop.insert(0, json!({"hooks": [other]}));
    });
    let file = fx.at(CODEX);
    let of = |place: &str, enabled: Value, trust: &str| row(&file, place, enabled, trust);
    let mut hooks = vec![
        of("session_start:0:0", true.into(), "modified"),
        of("user_prompt_submit:0:0", true.into(), "untrusted"),
        of("post_tool_use:0:0", false.into(), "trusted"),
        of("stop:1:1", true.into(), "managed"),
    ];
    codex(&fx, hooks.clone(), &["not about a hook that is missing"]);
    let (code, findings) = doctor(&fx, &[]);
    let want = [
        "modified: codex SessionStart: Codex holds a trust record for another definition, \
         so it does not run it; restart Codex and trust the hooks in /hooks",
        "untrusted: codex UserPromptSubmit: not trusted, so Codex does not run it; \
         restart Codex and trust the hooks in /hooks",
        "disabled: codex PostToolUse: turned off in /hooks",
        "ok: codex Stop: enabled and trusted in Codex",
    ];
    assert_eq!((code, asked(&findings)), (1, &want.map(str::to_owned)[..]));

    // What it does not list, with its warnings, and what is not known.
    hooks.remove(0);
    hooks[0]["trustStatus"] = "new".into();
    hooks[1]["enabled"] = "false".into();
    codex(&fx, hooks, &["invalid matcher", "another"]);
    let (code, findings) = doctor(&fx, &[]);
    let odd = |event: &str, enabled: &str, trust: &str| {
        format!(
            "unchecked: codex {event}: Codex lists it with enabled {enabled} and \
             trustStatus {trust}, which oss-sidecar does not know"
        )
    };
    let want = [
        "undiscovered: codex SessionStart: Codex does not load this hook, so it does not run"
            .to_owned(),
        odd("UserPromptSubmit", "true", "\"new\""),
        odd("PostToolUse", "\"false\"", "\"trusted\""),
        "ok: codex Stop: enabled and trusted in Codex".to_owned(),
        "note: codex: Codex warns: invalid matcher".to_owned(),
        "note: codex: Codex warns: another".to_owned(),
    ];
    assert_eq!((code, asked(&findings)), (2, &want[..]));
}

#[test]
fn hooks_in_codexs_config_toml_count() {
    let fx = home();
    let mut config = String::new();
    for (event, entries) in snippet(&fx, "codex")["hooks"].as_object().unwrap() {
        config += &format!("[[hooks.{event}]]\n[[hooks.{event}.hooks]]\n");
        for (key, value) in entries[0]["hooks"][0].as_object().unwrap() {
            config += &format!("{key} = {value}\n");
        }
    }
    let file = fx.at("home/.codex/config.toml");
    config += &format!("[hooks.state.\"{file}:stop:0:0\"]\ntrusted_hash = \"sha256:x\"\n");
    put(&file, config);
    codex(&fx, running(&file), &[]);
    let (code, findings) = doctor(&fx, &[]);
    assert_eq!(code, 0, "{findings:?}");
    assert!(findings.contains(&"ok: codex Stop: enabled and trusted in Codex".to_owned()));
}

#[test]
fn a_codex_hook_outside_a_matcher_group_is_told() {
    let fx = home();
    register(&fx, "codex", CODEX, |snippet| {
        snippet["hooks"]["Stop"] = snippet["hooks"]["Stop"][0]["hooks"].take();
    });
    // Codex drops it without a warning.
    let mut hooks = running(&fx.at(CODEX));
    hooks.pop();
    codex(&fx, hooks, &[]);
    let want = "codex Stop: not inside a matcher group, so Codex does not load it; \
                replace it with what oss-sidecar setup codex prints";
    assert_eq!(found(&fx, "outdated"), [want]);
    assert_eq!(found(&fx, "undiscovered"), [""; 0]);
}

#[test]
fn with_the_feature_off_codex_runs_none() {
    let fx = home();
    register(&fx, "codex", CODEX, same);
    codex_of(&fx, &known(), false, json!({"hooks": []}));
    let (code, findings) = doctor(&fx, &[]);
    let off = "disabled: codex: features.hooks is off, so no hook runs".to_owned();
    assert_eq!((code, asked(&findings)), (1, &[off][..]));
}

#[test]
fn another_version_of_codex_is_a_note() {
    let fx = home();
    register(&fx, "codex", CODEX, same);
    let list = json!({"hooks": running(&fx.at(CODEX))});
    codex_of(&fx, "9.9.9", true, list);
    let (code, findings) = doctor(&fx, &[]);
    let want = format!(
        "note: codex: {} is codex-cli 9.9.9, and oss-sidecar codex knows the options of {}",
        fx.at("bin/codex"),
        known()
    );
    assert!(findings.contains(&want), "{findings:?}");
    assert_eq!(code, 0);
}

#[test]
fn a_codex_that_cannot_be_asked_is_unchecked() {
    let fx = home();
    register(&fx, "codex", CODEX, same);
    let none = "codex: no codex on PATH to ask whether it runs the hooks";
    assert_eq!(found(&fx, "unchecked"), [none]);
    script(&fx, "echo 'Error: read-only home' >&2; exit 1");
    let want = format!(
        "codex: could not ask {} whether it runs the hooks: \
         it exited 1 without an answer: Error: read-only home",
        fx.at("bin/codex")
    );
    assert_eq!(found(&fx, "unchecked"), [want]);
    assert_eq!(doctor(&fx, &[]).0, 2);

    let missing = fx.at("missing");
    let (code, findings) = doctor(&fx, &[("CODEX_HOME", &missing)]);
    let want = format!(
        "invalid: codex: CODEX_HOME={missing} is not a directory; Codex refuses to start with it"
    );
    assert_eq!((code, &findings[1]), (1, &want));
}

#[test]
fn codexs_spelling_of_the_file_need_not_be_the_users() {
    let fx = home();
    // Codex resolves the symlinks of its home, but not the file's own.
    register(&fx, "codex", "dotfiles/hooks.json", same);
    fs::create_dir(fx.at("CodexHome")).unwrap();
    symlink(fx.at("dotfiles/hooks.json"), fx.at("CodexHome/hooks.json")).unwrap();
    symlink("CodexHome", fx.at("link")).unwrap();
    codex(&fx, running(&fx.at("CodexHome/hooks.json")), &[]);
    let mut homes = vec![fx.at("link"), "CodexHome".to_owned()];
    if fs::exists(fx.at("codexhome")).unwrap() {
        homes.push(fx.at("codexhome"));
    }
    // Codex is found only from the working directory, but Git from `/` too.
    let path = format!("{}:bin", fx.git_after("git", ":"));
    for home in homes {
        let (code, findings) = doctor(&fx, &[("CODEX_HOME", &home), ("PATH", &path)]);
        assert_eq!(code, 0, "{home}: {findings:?}");
        assert!(findings.contains(&"ok: codex Stop: enabled and trusted in Codex".to_owned()));
    }
}

// --- a sidecar and its checkout ----------------------------------------------

/// A linked checkout and its sidecar, of which there is nothing to tell.
fn linked() -> Linked {
    let fx = Linked::new();
    put(&fx.at("foo-local/config.md"), "rules\n");
    put(&fx.at("foo-local/.gitignore"), "/.state/\n/translations/\n");
    fx.commit_sidecar("a");
    fx.configure(&fx.guard_config());
    fx
}

/// What `doctor`, run in `cwd`, finds that is not ok, with its exit status.
fn wrong(fx: &Linked, cwd: &str) -> (i32, Vec<String>) {
    let (code, mut found) = findings(&mut fx.command(cwd, &["doctor"]));
    found.retain(|line| !line.starts_with("ok: "));
    (code, found)
}

/// Checks that `doctor` in the checkout finds only `want`, each the start of
/// a finding, and exits with `status`.
fn finds(fx: &Linked, status: i32, want: &[&str]) {
    let (code, found) = wrong(fx, "foo");
    let same = found.len() == want.len()
        && found
            .iter()
            .zip(want)
            .all(|(line, want)| line.starts_with(want));
    assert!(same, "{found:#?} is not {want:#?}");
    assert_eq!(code, status);
}

/// Checks that `doctor` in the checkout finds `first`, the start of a
/// finding, and then only the guard that Git runs.
fn finds_guarded(fx: &Linked, status: i32, first: &str) {
    let (code, found) = findings(&mut fx.command("foo", &["doctor"]));
    assert!(found[0].starts_with(first), "{found:?}");
    assert_eq!((code, &found[1..]), (status, &guarded()[..]));
}

#[test]
fn a_linked_checkout_in_order_is_ok() {
    let fx = linked();
    // Another repository, which the environment names.
    fx.clone("other", Some("https://gitlab.example/a/b"));
    let disabled = ["hook.oss-sidecar-pre-commit.enabled", "false"];
    fx.git(&[&["-C", "other", "config"], &disabled[..]].concat());
    let store = fx.at("foo-local");
    let mut want = vec![format!("ok: the link to {store}")];
    want.push(format!("ok: {store}/.sidecar/manifest.toml"));
    want.push(format!("ok: {store}/config.md"));
    want.extend(guarded());
    let doctor = |args: &[&str]| {
        let mut command = fx.command("foo", args);
        command
            .env("GIT_DIR", fx.at("other/.git"))
            .env("GIT_WORK_TREE", fx.at("other"));
        command
    };
    assert_eq!(findings(&mut doctor(&["doctor"])), (0, want.clone()));

    // The guard's hooks are checked once, and nothing is fetched.
    let (code, found) = findings(&mut doctor(&["doctor", "--global"]));
    assert_eq!((code, &found[..want.len()]), (0, &want[..]));
    let skipped = |line: &String| line.ends_with(" does not exist; skipped");
    assert!(found[want.len()..].iter().all(skipped), "{found:?}");
    let calls = fx.git_calls(&mut doctor(&["doctor"]), "$GIT_NO_LAZY_FETCH$GIT_DIR");
    assert!(calls.lines().all(|call| call == "1"), "{calls}");

    // Outside a repository, too, only the user's own configuration counts.
    let mut global = doctor(&["doctor", "--global"]);
    let (code, found) = findings(global.current_dir(fx.at("home")));
    assert_eq!((code, &found[..GIT.len()]), (0, &guarded()[..]));
}

#[test]
fn from_the_sidecar_only_the_sidecar_is_checked() {
    let fx = linked();
    fx.publish();
    let store = fx.at("foo-local");
    let pushes = format!("{store}: remote origin pushes to https://github.com/me/foo-local:");
    let note = "note: this is the sidecar; run oss-sidecar doctor in a linked checkout to check \
                its link";
    let doctor = || {
        let mut command = fx.command("foo-local/.sidecar", &["doctor"]);
        findings(command.env("GIT_DIR", fx.at("foo/.git")))
    };
    fx.visibility("private");
    let want = [
        format!("ok: {store}/.sidecar/manifest.toml"),
        format!("ok: {store}/config.md"),
        format!("ok: {pushes} github.com/me/foo-local is private"),
        note.to_owned(),
    ];
    assert_eq!(doctor(), (0, want.to_vec()));

    fx.visibility("public");
    let open = format!("not-private: {pushes} github.com/me/foo-local is public, not private");
    assert_eq!(
        wrong(&fx, "foo-local"),
        (1, vec![open.clone(), note.into()])
    );
    // What could not be checked counts for more.
    let remote = |args: &[&str]| fx.git(&[&["-C", "foo-local", "remote"], args].concat());
    remote(&["add", "lab", "https://gitlab.example/me/foo"]);
    let (code, found) = wrong(&fx, "foo-local");
    assert!(found.contains(&open), "{found:?}");
    assert_eq!((code, found.len()), (2, 3), "{found:?}");
    remote(&["remove", "lab"]);

    // From the checkout, too.
    finds(&fx, 1, &[&open]);
}

#[test]
fn elsewhere_only_the_hooks_are_checked() {
    let fx = home();
    let (code, out, err) = fx.run("foo", &["doctor"]);
    let top = fx.at("foo");
    let why = format!(
        "oss-sidecar doctor: {top} is neither a sidecar nor a linked checkout; \
         --global checks only the hooks\n"
    );
    assert_eq!((code, out, err), (Some(2), String::new(), why));
    let (code, found) = findings(&mut fx.command("foo", &["doctor", "--global"]));
    assert_eq!((code, &found[..GIT.len()]), (0, &guarded()[..]));
}

#[test]
fn a_link_that_does_not_hold_leaves_the_guard_checked() {
    let fx = linked();
    let url = "https://github.com/example/other.git";
    fx.git(&["-C", "foo", "remote", "set-url", "origin", url]);
    let why = format!(
        "failed: the link does not check out: {}: no remote matches github.com/example/foo; \
         hooks inject nothing",
        fx.at("foo")
    );
    finds_guarded(&fx, 2, &why);

    // An unlink that did not finish.
    fx.git(&["-C", "foo", "config", "--unset", "oss-sidecar.store"]);
    put(&fx.at("foo/.git/oss-sidecar/owned.json"), "{");
    let why = format!(
        "unfinished: {}: not linked, but ownership records",
        fx.at("foo")
    );
    finds_guarded(&fx, 1, &why);
}

#[test]
fn a_name_that_the_guard_lets_pass_is_noted() {
    let fx = linked();
    let allow = |name| fx.git(&["-C", "foo", "config", "oss-sidecar.allowName", name]);
    allow("foo-local");
    let note = "note: the guard does not look for the sidecar's directory name foo-local in \
                this clone (oss-sidecar.allowName), but still for its path and for the words in \
                [guard] forbid";
    finds(&fx, 0, &[note]);
    // One that it does not.
    allow("bar-local");
    finds(&fx, 0, &[]);
}

#[test]
fn what_the_manifest_holds_is_told() {
    let fx = linked();
    let path = fx.at("foo-local/.sidecar/manifest.toml");
    let changed = format!(
        "uncommitted: {}: uncommitted changes to .sidecar/manifest.toml; they",
        fx.at("foo-local")
    );
    fx.manifest(
        1,
        "colour = \"red\"\n[translations]\nlang = \"?\"\nsuffix = \"-ja\"\n[guard]\nforbid = 1\n",
    );
    finds(
        &fx,
        1,
        &[
            &format!("unknown: {path}: unknown key colour; hooks ignore it"),
            &format!("invalid: {path}: [guard] forbid must be a list"),
            &format!("invalid: {path}: [translations] lang must be a BCP 47 language tag; hooks"),
            &changed,
        ],
    );
    fx.manifest(2, "new = 1\n");
    let newer = format!("upgrade: {path}: version 2 is newer than this tool supports; upgrade");
    finds(&fx, 1, &[&newer, &changed]);

    // One that does not read, of which the checkout tells as of the link.
    fx.manifest(1, "[");
    let (code, found) = wrong(&fx, "foo-local");
    assert!(
        found[0].starts_with(&format!("invalid: {path}: ")),
        "{found:?}"
    );
    assert!(found[1].starts_with(&changed), "{found:?}");
    assert_eq!((code, found.len()), (2, 3), "{found:?}");
}

#[test]
fn a_config_that_an_agent_does_not_get_is_told() {
    let fx = linked();
    let config = fx.at("foo-local/config.md");
    let path_only =
        |why: &str| format!("path-only: {config}: {why}; Codex gets its path, not its content");
    let long = path_only("it holds more than 9000 bytes");
    let too_long = format!(
        "too-long: {config}: 24001 bytes; Antigravity reads a rule file only up to 24000 bytes"
    );
    for (text, want) in [
        ("x".repeat(9_000), vec![]),
        ("x".repeat(9_001), vec![long.clone()]),
        ("x".repeat(24_001), vec![too_long, long]),
        (
            "a </INSTRUCTIONS> b\n".to_owned(),
            vec![path_only("it contains </INSTRUCTIONS>")],
        ),
    ] {
        put(&config, text);
        fx.commit_sidecar("a");
        let want: Vec<&str> = want.iter().map(String::as_str).collect();
        finds(&fx, i32::from(!want.is_empty()), &want);
    }
    fs::rename(&config, fx.at("foo-local/rules.md")).unwrap();
    fx.commit_sidecar("a");
    finds(&fx, 1, &[&format!("missing: {config}: No such file")]);
    symlink("rules.md", &config).unwrap();
    fx.commit_sidecar("a");
    finds(&fx, 1, &[&path_only("it is a symlink")]);
}

#[test]
fn failures_that_hooks_logged_are_told() {
    let fx = linked();
    let log = fx.at("foo-local/.state/hook-errors.log");
    // Hooks escape what else would break a line.
    put(&log, "t claude Stop: a\u{2028}b\n");
    finds(
        &fx,
        1,
        &[&format!("logged: {log}: 1 hook failure(s), the last: ")],
    );
    put(&log, "t claude SessionStart: one\nt codex Stop: two\n");
    let two = "2 hook failure(s), the last: t codex Stop: two; delete the file once read";
    finds(&fx, 1, &[&format!("logged: {log}: {two}")]);

    // Hooks log to no symlink.
    fs::rename(&log, fx.at("log")).unwrap();
    symlink(fx.at("log"), &log).unwrap();
    finds(&fx, 0, &[]);
}

#[test]
fn directories_that_the_sidecar_does_not_ignore_are_told() {
    let fx = linked();
    fx.manifest(1, TRANSLATIONS);
    let store = fx.at("foo-local");
    let state = format!("not-ignored: {store}/.state/: not an ignored, untracked directory");
    let kept = format!("not-ignored: {store}/translations/: not an ignored, untracked directory");
    let ignore = |rules: &str| {
        put(&fx.at("foo-local/.gitignore"), rules);
        fx.commit_sidecar("a");
    };
    put(
        &fx.at("foo-local/.state/hook-errors.log"),
        "t codex Stop: one\n",
    );
    fs::rename(fx.at("foo-local/.state"), fx.at("elsewhere")).unwrap();
    ignore("/.state/\n");
    finds(&fx, 1, &[&kept]);
    ignore("");
    finds(&fx, 1, &[&state, &kept]);
    fx.manifest(1, "");
    fx.commit_sidecar("a");
    finds(&fx, 1, &[&state]);
    // Nor is a log read through a symlink.
    ignore("/.state\n");
    symlink(fx.at("elsewhere"), fx.at("foo-local/.state")).unwrap();
    finds(&fx, 1, &[&state]);
}

#[test]
fn what_git_cannot_tell_of_the_sidecar_is_unchecked() {
    let fx = linked();
    let store = fx.at("foo-local");
    let mut command = fx.command("foo", &["doctor"]);
    fx.break_git(&mut command, " status ");
    let (code, mut found) = findings(&mut command);
    found.retain(|line| !line.starts_with("ok: "));
    let want = format!(
        "unchecked: {store}: whether config.md or the manifest has changes is unknown; git status "
    );
    assert!(
        found[0].starts_with(&want) && found[0].ends_with(": no"),
        "{found:?}"
    );
    assert_eq!((code, found.len()), (2, 1), "{found:?}");

    // One that is no repository still has a link that holds. Git may then
    // answer for one that holds it.
    let unknown = format!("unchecked: {store}: nothing that takes Git is checked; ");
    let no_root = format!("{unknown}it is not the root of a Git working tree");
    fs::rename(fx.at("foo-local/.git"), fx.at("gone")).unwrap();
    finds(&fx, 2, &[&no_root]);
    fx.git(&["init", "-q", "."]);
    // Which Git finds only without the ceiling of the other tests.
    let mut git = fx.isolated(Command::new("git"));
    git.args(["-C", "foo-local", "rev-parse", "--show-prefix"]);
    let (_, prefix, _) = told(git.env_remove("GIT_CEILING_DIRECTORIES"));
    assert_eq!(prefix, "foo-local/\n");
    let mut command = fx.command("foo", &["doctor"]);
    let (code, found) = findings(command.env_remove("GIT_CEILING_DIRECTORIES"));
    assert_eq!((code, found.contains(&no_root)), (2, true), "{found:?}");
    fs::remove_dir_all(fx.at(".git")).unwrap();
    fs::rename(fx.at("gone"), fx.at("foo-local/.git")).unwrap();
    put(&fx.at("foo-local/.git/config"), "[broken");
    finds(&fx, 2, &[&format!("{unknown}git var ")]);
}

#[test]
fn a_repository_that_does_not_read_leaves_the_rest_checked() {
    let fx = home();
    let start = format!(
        "unchecked: {}: whether it is linked is unknown; ",
        fx.at("foo")
    );
    let config = fs::read_to_string(fx.at("foo/.git/config")).unwrap();
    let broken = || {
        let (code, found) = findings(&mut fx.command("foo", &["doctor", "--global"]));
        assert!(found[0].starts_with(&start), "{found:?}");
        let (guard, agents) = found[1..].split_at(GIT.len());
        assert_eq!((code, guard), (2, &guarded()[..]));
        assert_eq!(agents.len(), 3, "{agents:?}");
        finds(&fx, 2, &[&start]);
    };
    for wrong in ["[broken", "[core]\n\tfilemode = typo\n"] {
        put(&fx.at("foo/.git/config"), config.clone() + wrong);
        broken();
    }
    // Where records may be.
    put(&fx.at("foo/.git/config"), config);
    put(&fx.at("foo/.git/worktrees"), "");
    broken();
}

// --- the guard's hooks --------------------------------------------------------

#[test]
fn a_guard_that_git_does_not_run_as_registered_is_told() {
    let fx = linked();
    let set = |args: &[&str]| fx.git(&[&["config", "--global"], args].concat());
    let (key, other) = ("hook.oss-sidecar-pre-commit", "hook.other");
    let (command, enabled) = (format!("{key}.command"), format!("{key}.enabled"));
    let registered = set(&["--get", &command]);
    let differs = format!(
        "outdated: git pre-commit: {key} differs from what oss-sidecar setup git prints now"
    );
    let unregistered = "unregistered: git pre-commit: no hook in the config runs the guard; \
                        oss-sidecar setup git prints it";
    let exe = env!("CARGO_BIN_EXE_oss-sidecar");
    for (text, want) in [
        (
            registered.replace("exit 0; }", "exit 0;  }"),
            differs.as_str(),
        ),
        // Git runs the first line, too.
        (format!("true\n{registered}"), &differs),
        // By hand, or found from some directories or some PATHs only.
        (format!("{exe} guard pre-commit \"$@\" || exit 1"), &differs),
        ("oss-sidecar guard pre-commit".to_owned(), &differs),
        ("true".to_owned(), unregistered),
        (
            registered.replace(exe, "/nonexistent/x"),
            "missing: git pre-commit: /nonexistent/x, which hook.oss-sidecar-pre-commit runs, \
             is not an executable file",
        ),
    ] {
        set(&[&command, &text]);
        finds(&fx, 1, &[want]);
    }

    set(&[&command, &registered]);
    set(&[&enabled, "false"]);
    let disabled = format!("disabled: git pre-commit: disabled, so the guard does not run: {key}");
    finds(&fx, 1, &[&disabled]);
    // Another that runs it is enough, and one more is too many.
    set(&[&format!("{other}.event"), "pre-commit"]);
    set(&[&format!("{other}.command"), &registered]);
    finds(&fx, 0, &[]);
    set(&["--unset", &enabled]);
    let twice =
        format!("duplicate: git pre-commit: the guard is registered 2 times: {key}, {other}");
    finds(&fx, 1, &[&twice]);

    // The guard of another hook.
    let of_another = set(&["--get", "hook.oss-sidecar-commit-msg.command"]);
    set(&[&format!("{other}.command"), &of_another]);
    finds(
        &fx,
        1,
        &[
            &twice,
            &format!("outdated: git pre-commit: {other} differs"),
        ],
    );

    // Git then runs no hook at all, and says so for each.
    set(&["--unset", &format!("{other}.command")]);
    finds(
        &fx,
        2,
        &["unchecked: git: whether it runs the guard is unknown; git hook list"],
    );
}

#[test]
fn a_guard_that_is_not_registered_is_told_once() {
    let fx = linked();
    fs::write(fx.at("home/.gitconfig"), "").unwrap();
    // A script in the hook directory does not count.
    fx.hook("pre-commit", "exec oss-sidecar guard pre-commit \"$@\"");
    let want = "unregistered: git: no hook in the config runs the guard; \
                oss-sidecar setup git prints them";
    finds(&fx, 1, &[want]);
}

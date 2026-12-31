//! `doctor` in a sidecar, a linked checkout and elsewhere, and with
//! `--global`, the registration that `setup` prints and a script in place
//! of Codex.

mod support;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Command;

use serde_json::{Value, json};
use support::executable;
use support::linked::{IDENTITY, Linked, project, put, told};
use support::translated::{TRANSLATIONS, Translated, entry};

const EVENTS: [&str; 6] = [
    "SessionStart",
    "UserPromptSubmit",
    "PostToolUse",
    "AfterWrite",
    "Stop",
    "BeforeStop",
];
const CODEX: &str = "home/.codex/hooks.json";
/// The user's own configuration of Codex.
const CONFIG: &str = "home/.codex/config.toml";
const SETTINGS: &str = "foo/.claude/settings.local.json";
const EXCLUDE: &str = "foo/.git/info/exclude";
const HANDOFF: &str = "[handoff]\nsections = [\"Next\", \"Rejected\", \"Done\"]\n";
const RECORD: &str = "foo/.git/oss-sidecar/owned.json";
/// The hooks of the guard.
const GIT: [&str; 4] = ["pre-commit", "pre-merge-commit", "commit-msg", "pre-push"];

/// A home directory with the tool in `~/.local/bin`, the guard registered
/// in Git, and no agent yet.
fn home() -> Linked {
    let fx = Linked::checkout();
    fx.configure(&fx.guard_config());
    fs::create_dir_all(fx.at("home/.local/bin")).unwrap();
    symlink(env!("CARGO_BIN_EXE_oss-sidecar"), tool(&fx)).unwrap();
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
        "session_start:0:0",
        "user_prompt_submit:0:0",
        "post_tool_use:0:0",
        "post_tool_use:1:0",
        "stop:0:0",
        "stop:1:0",
    ];
    places
        .map(|place| row(file, place, true.into(), "trusted"))
        .to_vec()
}

/// A Codex with hooks on, that lists `hooks` and gives
/// `warnings`.
fn codex(fx: &Linked, hooks: Vec<Value>, warnings: &[&str]) {
    let list = json!({"hooks": hooks, "warnings": warnings, "errors": []});
    codex_of(fx, true, list);
}

fn codex_of(fx: &Linked, feature: bool, list: Value) {
    let feature = json!({"name": "hooks", "enabled": feature});
    codex_with(fx, json!({"id": 2, "result": {"data": [feature]}}), list);
}

/// A Codex that answers with `features` when asked for its features.
fn codex_with(fx: &Linked, features: Value, list: Value) {
    let [first, features, hooks] = [
        json!({"id": 1, "result": {}}),
        features,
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
        EVENTS
            .map(|event| event.replace("UserPromptSubmit", "PreInvocation"))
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
        // Of two hooks at one event, each is told by itself.
        hooks["Stop"].as_array_mut().unwrap().remove(0);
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
        let check = hooks["Stop"][1].clone();
        hooks["PostToolUse"].as_array_mut().unwrap().push(check);
    });
    assert_eq!(
        found(&fx, "misplaced"),
        [
            "claude BeforeStop: registered for PostToolUse instead of Stop; oss-sidecar setup claude \
          prints it"
        ]
    );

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
fn another_executable_than_this_one_is_noted_once() {
    let fx = home();
    fs::remove_file(tool(&fx)).unwrap();
    executable(&tool(&fx), "#!/bin/sh\n", 0o755);
    register(&fx, "claude", "home/.claude/settings.json", same);
    let (code, findings) = doctor(&fx, &[]);
    let start = format!(
        "note: claude: its hooks run {}, which is not this oss-sidecar",
        tool(&fx)
    );
    let this = env!("CARGO_BIN_EXE_oss-sidecar");
    let noted = findings.iter().filter(|line| line.starts_with(&start));
    let noted: Vec<_> = noted.collect();
    assert_eq!((code, noted.len()), (0, 1), "{findings:?}");
    assert!(
        noted[0].ends_with(&format!("setup claude --exe {this}")),
        "{noted:?}"
    );

    // The guard's, also without --global.
    let fx = linked();
    let old = fx.at("old/oss-sidecar");
    fs::create_dir(fx.at("old")).unwrap();
    executable(&old, "#!/bin/sh\n", 0o755);
    let config = fx.guard_config();
    fx.configure(&config.replace(env!("CARGO_BIN_EXE_oss-sidecar"), &old));
    let note = format!("note: git: its hooks run {old}, which is not this oss-sidecar");
    finds(&fx, 0, &[&note]);
}

#[test]
fn what_setup_prints_without_a_home_is_ok_too() {
    let fx = home();
    let print = |target: &str| {
        let mut setup = fx.command(".", &["setup", target, "--exe", &tool(&fx)]);
        let (code, out, err) = told(setup.env("HOME", ""));
        assert_eq!(code, Some(0), "{err}");
        assert!(out.contains(&format!("exec {} ", tool(&fx))), "{out}");
        out
    };
    fx.configure(&print("git"));
    put(&fx.at("home/.claude/settings.json"), print("claude"));
    let events = EVENTS.map(|event| format!("claude {event}"));
    assert_eq!(found(&fx, "ok")[..EVENTS.len()], events);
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
    put(&fx.at(CONFIG), "[features\n");
    let hooks = fx.at("home/.gemini/config/hooks.json");
    put(&hooks, "");
    fs::remove_file(&hooks).unwrap();
    symlink("missing", &hooks).unwrap();
    let (code, findings) = doctor(&fx, &[]);
    let of = |file: &str| format!("invalid: {}: ", fx.at(file));
    assert!(findings[0].starts_with(&of("home/.claude/settings.json")));
    assert!(findings[1].starts_with(&of(CONFIG)));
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
        of("post_tool_use:1:0", true.into(), "trusted"),
        of("stop:1:1", true.into(), "managed"),
        of("stop:2:0", true.into(), "untrusted"),
    ];
    codex(&fx, hooks.clone(), &["not about a hook that is missing"]);
    let (code, findings) = doctor(&fx, &[]);
    let want = [
        "modified: codex SessionStart: Codex holds a trust record for another definition, \
         so it does not run it; restart Codex and trust the hooks in /hooks",
        "untrusted: codex UserPromptSubmit: not trusted, so Codex does not run it; \
         restart Codex and trust the hooks in /hooks",
        "disabled: codex PostToolUse: turned off in /hooks",
        "ok: codex AfterWrite: enabled and trusted in Codex",
        "ok: codex Stop: enabled and trusted in Codex",
        "untrusted: codex BeforeStop: not trusted, so Codex does not run it; \
         restart Codex and trust the hooks in /hooks",
    ];
    assert_eq!((code, asked(&findings)), (1, &want.map(str::to_owned)[..]));

    // What it does not list, with its warnings, and what is not known.
    hooks.remove(0);
    hooks[0]["trustStatus"] = "new".into();
    hooks[1]["enabled"] = "false".into();
    hooks[4]["trustStatus"] = "trusted".into();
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
        "ok: codex AfterWrite: enabled and trusted in Codex".to_owned(),
        "ok: codex Stop: enabled and trusted in Codex".to_owned(),
        "ok: codex BeforeStop: enabled and trusted in Codex".to_owned(),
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
        for entry in entries.as_array().unwrap() {
            config += &format!("[[hooks.{event}]]\n");
            if let Some(matcher) = entry.get("matcher") {
                config += &format!("matcher = {matcher}\n");
            }
            config += &format!("[[hooks.{event}.hooks]]\n");
            for (key, value) in entry["hooks"][0].as_object().unwrap() {
                config += &format!("{key} = {value}\n");
            }
        }
    }
    let file = fx.at(CONFIG);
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
        let stop = &mut snippet["hooks"]["Stop"];
        stop[0] = stop[0]["hooks"][0].take();
    });
    // Codex drops it without a warning.
    let mut hooks = running(&fx.at(CODEX));
    hooks.retain(|hook| !hook["key"].as_str().unwrap().ends_with(":stop:0:0"));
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
    codex_of(&fx, false, json!({"hooks": []}));
    let (code, findings) = doctor(&fx, &[]);
    let off = "disabled: codex: features.hooks is off, so no hook runs".to_owned();
    assert_eq!((code, asked(&findings)), (1, &[off][..]));

    // Nor is it known to be on when Codex does not tell.
    let list = json!({"hooks": running(&fx.at(CODEX)), "warnings": [], "errors": []});
    let error = json!({"id": 2, "error": {"code": -32601, "message": "unknown method"}});
    codex_with(&fx, error.clone(), list);
    let (code, findings) = doctor(&fx, &[]);
    let why = format!(
        "unchecked: codex: could not ask {} whether features.hooks is on: \
         experimentalFeature/list: unknown method",
        fx.at("bin/codex")
    );
    assert_eq!((code, &asked(&findings)[0]), (2, &why));
    // What it says of each hook is told all the same.
    let mut hooks = running(&fx.at(CODEX));
    hooks[0]["trustStatus"] = "untrusted".into();
    codex_with(&fx, error, json!({"hooks": hooks}));
    let (code, findings) = doctor(&fx, &[]);
    assert_eq!((code, &asked(&findings)[0]), (2, &why));
    let untrusted = "untrusted: codex SessionStart: not trusted";
    assert!(asked(&findings)[1].starts_with(untrusted), "{findings:?}");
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
    let fx = unlinked();
    link(&fx, "foo-local");
    fx
}

/// A checkout and its sidecar in order, with the guard but no link yet.
fn unlinked() -> Linked {
    let fx = Linked::unlinked();
    put(&fx.at("foo-local/config.md"), "rules\n");
    put(&fx.at("foo-local/.gitignore"), "/.state/\n/translations/\n");
    fx.commit_sidecar("a");
    fx.configure(&fx.guard_config());
    fx
}

/// Links the checkout to the sidecar `store`.
fn link(fx: &Linked, store: &str) {
    let (code, out, err) = fx.run(store, &["link", "../foo"]);
    assert_eq!(code, Some(0), "{out}{err}");
}

/// Edits the ownership record of the checkout.
fn edit_record(fx: &Linked, edit: impl FnOnce(&mut Value)) {
    let mut record = fx.record();
    edit(&mut record);
    fx.set_record(&record);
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
    want.push(format!("ok: {}: GEMINI.md and .codex/", fx.at("foo")));
    want.push(format!("ok: {}", fx.at(SETTINGS)));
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
    let note = format!(
        "note: {top}: not linked, so there is no link to check; to link it, run oss-sidecar link \
         with its path in its sidecar"
    );
    assert_eq!((code, &found[0]), (0, &note));
    assert_eq!(found[1..=GIT.len()], guarded());
}

#[test]
fn a_link_that_does_not_hold_leaves_the_guard_checked() {
    let fx = linked();
    let url = "https://github.com/example/other.git";
    fx.git(&["-C", "foo", "remote", "set-url", "origin", url]);
    let why = format!(
        "failed: the link does not check out: {}: no remote matches github.com/example/foo; \
         hooks inject nothing and repair nothing until it does, and the guard stops every commit, \
         and every push that does more than delete. To mend it, if the public repository has another name now, correct public in",
        fx.at("foo")
    );
    finds_guarded(&fx, 2, &why);

    // The sidecar moved.
    let git = |args: &[&str]| fx.git(&[&["-C", "foo"], args].concat());
    git(&[
        "remote",
        "set-url",
        "origin",
        "https://github.com/example/foo.git",
    ]);
    fs::rename(fx.at("foo-local"), fx.at("moved")).unwrap();
    let why = format!(
        "failed: the link does not check out: {}/.sidecar/manifest.toml: no manifest; hooks \
         inject nothing and repair nothing until it does. To mend it, if it moved, run \
         oss-sidecar link {} where it is now; if it is gone for good",
        fx.at("foo-local"),
        fx.at("foo")
    );
    finds_guarded(&fx, 2, &why);
    link(&fx, "moved");
    finds(&fx, 0, &[]);

    // A name chosen before there is a remote, and changed.
    git(&["remote", "remove", "origin"]);
    git(&["config", "oss-sidecar.public", "github.com/example/old"]);
    let why = format!(
        "failed: the link does not check out: {}: the provisional binding github.com/example/old \
         does not match github.com/example/foo; hooks inject nothing and repair nothing until it \
         does, and the guard stops every commit, and every push that does more than delete. To mend \
         it, once public in the \
         sidecar's .sidecar/manifest.toml is right, run oss-sidecar link here",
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
fn what_the_manifest_holds_is_told() {
    let fx = linked();
    let path = fx.at("foo-local/.sidecar/manifest.toml");
    let changed = format!(
        "uncommitted: {}: uncommitted changes to .sidecar/manifest.toml; they",
        fx.at("foo-local")
    );
    fx.manifest(
        1,
        "colour = \"red\"\n[translations]\nlang = \"\"\nsuffix = \"-ja\"\n[guard]\nforbid = 1\n",
    );
    finds(
        &fx,
        1,
        &[
            &format!("unknown: {path}: unknown key colour; hooks ignore it"),
            &format!("invalid: {path}: [guard] forbid must be a list"),
            &format!(
                "invalid: {path}: [translations] lang must be a non-empty, one-line string; hooks"
            ),
            &changed,
        ],
    );

    // One that does not read, of which the checkout tells as of the link.
    for (version, rest, why) in [(1, "[", ""), (2, "", "version 2 is newer than this tool")] {
        fx.manifest(version, rest);
        let (code, found) = wrong(&fx, "foo-local");
        assert!(
            found[0].starts_with(&format!("invalid: {path}: {why}")),
            "{found:?}"
        );
        assert!(found[1].starts_with(&changed), "{found:?}");
        assert_eq!((code, found.len()), (2, 3), "{found:?}");
    }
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

// --- the connection -----------------------------------------------------------

#[test]
fn the_items_of_every_worktree_are_checked() {
    let fx = linked();
    fx.worktree("wt");
    let wt = fx.at("wt");
    let missing = |item| format!("missing: {wt}/{item}: not there; oss-sidecar link makes it");
    finds(&fx, 1, &[&missing("GEMINI.md"), &missing(".codex/")]);
    link(&fx, "foo-local");
    assert_eq!(wrong(&fx, "wt"), (0, vec![]));

    // What Git cannot tell of one leaves the sidecar and the guard checked.
    let index = fx.at("foo/.git/worktrees/wt/index");
    let held = fs::read(&index).unwrap();
    put(&index, "broken");
    let why = format!(
        "unchecked: {}: the rest of the connection is not checked; git ",
        fx.at("foo")
    );
    finds(&fx, 2, &[&why]);
    put(&index, held);

    fs::remove_dir_all(&wt).unwrap();
    let gone = format!("skipped: {wt}: its directory is missing; if it moved, run git worktree");
    finds(&fx, 0, &[&gone]);
    // Its record, which `unlink` tells of, is not read.
    put(&fx.at("foo/.git/worktrees/wt/oss-sidecar/owned.json"), "{");
    finds(&fx, 0, &[&gone]);
}

#[test]
fn what_link_makes_again_is_told() {
    let fx = linked();
    let foo = fx.at("foo");
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    let (_, found) = findings(&mut fx.command("foo", &["doctor"]));
    assert!(found.contains(&format!("ok: {foo}: .codex/")), "{found:?}");
    put(&fx.at("foo/.codex/config.toml"), "# edited\n");
    put(&fx.at("foo/.codex/rules.toml"), "");
    put(
        &fx.at(SETTINGS),
        r#"{"permissions": {"allow": ["Bash(ls)"]}}"#,
    );
    symlink(fx.at("home"), fx.at("foo/AGENTS.override.md")).unwrap();
    symlink(fx.at("foo-local/config.md"), fx.at("foo/CLAUDE.local.md")).unwrap();
    let store = fx.at("foo-local");
    let pointer = format!("legacy: {foo}/CLAUDE.local.md: points into the sidecar");
    let (settings, link_) = (fx.at(SETTINGS), "not there; oss-sidecar link adds it");
    let codex = format!("{foo}/.codex");
    finds(
        &fx,
        1,
        &[
            &format!("missing: {foo}/GEMINI.md: not there; oss-sidecar link makes it"),
            &format!("foreign: {codex}/rules.toml: not written by the tool; oss-sidecar link"),
            &format!("changed: {codex}/config.toml: not what the tool wrote; oss-sidecar link"),
            &pointer,
            &format!("missing: additionalDirectories {store} in {settings}: {link_}"),
            &format!("missing: deny Edit(/.codex/**) in {settings}: {link_}"),
        ],
    );

    // Also the rule that the `.codex/` it makes will need.
    fs::remove_file(fx.at("foo/CLAUDE.local.md")).unwrap();
    link(&fx, "foo-local");
    fs::rename(fx.at("foo/.codex"), fx.at("codex")).unwrap();
    let mut held = fx.settings();
    held["permissions"]["deny"] = json!([]);
    put(&fx.at(SETTINGS), held.to_string());
    let moved = format!("note: {store}/.state/");
    finds(
        &fx,
        1,
        &[
            &format!("missing: {codex}/: not there; oss-sidecar link makes it"),
            &format!("missing: deny Edit(/.codex/**) in {settings}: {link_}"),
            &moved,
            &moved,
        ],
    );

    // What it moved is noted for as long as it is there.
    link(&fx, "foo-local");
    finds(&fx, 0, &[&moved, &moved]);
    fs::remove_dir_all(fx.at("foo-local/.state")).unwrap();
    finds(&fx, 0, &[]);
}

#[test]
fn what_others_made_is_left() {
    let fx = linked();
    let foo = fx.at("foo");
    edit_record(&fx, |record| {
        let record = record.as_object_mut().unwrap();
        record.retain(|key, _| !["gemini", "codex"].contains(&key.as_str()));
    });
    // The rule against editing a `.codex/` goes with the tool's.
    let deny = "stale: deny Edit(/.codex/**) in";
    let (_, found) = wrong(&fx, "foo");
    assert!(
        found[2].starts_with(deny) && found[2].contains("none any more"),
        "{found:?}"
    );
    link(&fx, "foo-local");
    let used = |item| format!("used: {foo}/{item}: as the tool would make it, but made by some");
    finds(&fx, 0, &[&used("GEMINI.md"), &used(".codex/")]);

    // Also one that leads to config.md in another way.
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    symlink("../foo-local/config.md", fx.at("foo/GEMINI.md")).unwrap();
    put(&fx.at("foo/.codex/config.toml"), "model = \"x\"\n");
    let gemini = format!(
        "foreign: {foo}/GEMINI.md: not the tool's; left alone; it leads to the sidecar, so do not \
         add it to Git. Once it is gone, link makes its own"
    );
    let codex = format!(
        "foreign: {foo}/.codex/: not the tool's; left alone, and oss-sidecar codex refuses to \
         start"
    );
    finds(&fx, 1, &[&gemini, &codex]);
    fs::rename(fx.at("foo/.codex"), fx.at("elsewhere")).unwrap();
    symlink("../elsewhere", fx.at("foo/.codex")).unwrap();
    finds(&fx, 1, &[&gemini, &codex]);

    // Claude Code's settings that the tool does not go through.
    let through = |what: &str| {
        let (code, found) = wrong(&fx, "foo");
        assert_eq!(code, 1);
        assert!(found[2].starts_with(what), "{found:?}");
    };
    fs::remove_file(fx.at(SETTINGS)).unwrap();
    symlink(fx.at("home"), fx.at(SETTINGS)).unwrap();
    through(&format!("skipped: {}: not a regular file", fx.at(SETTINGS)));
    fs::rename(fx.at("foo/.claude"), fx.at("claude")).unwrap();
    symlink("../claude", fx.at("foo/.claude")).unwrap();
    through(&format!("skipped: {foo}/.claude: a symlink; Claude Code"));
}

#[test]
fn a_sidecars_path_that_git_holds_is_told() {
    let fx = linked();
    let items = [
        "GEMINI.md",
        ".codex/config.toml",
        ".claude/settings.local.json",
    ];
    let git = |args: &[&str]| fx.git(&[&["-C", "foo"], args].concat());
    let [gemini, codex, settings] = items.map(|item| held(&fx, &format!("foo/{item}")));
    let all = [gemini.as_str(), &codex, &settings];
    git(&[&["add", "-f"], &items[..]].concat());
    finds(&fx, 1, &all);
    // Whatever is in the worktree by then.
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    finds(&fx, 1, &all);
    fx.commit("a");
    git(&[&["rm", "-q", "--cached"], &items[..]].concat());
    finds(&fx, 1, &all);
    fx.commit("a");
    link(&fx, "foo-local");
    finds(&fx, 0, &[]);

    // Also settings that the tool does not go through by then.
    git(&["add", "-f", items[2]]);
    fs::rename(fx.at(SETTINGS), fx.at("settings")).unwrap();
    symlink("../../settings", fx.at(SETTINGS)).unwrap();
    finds(&fx, 1, &[&settings]);
}

/// What is told of the file at `path`, which gives the sidecar away.
fn held(fx: &Linked, path: &str) -> String {
    let path = fx.at(path);
    format!(
        "tracked: {path}: the index or HEAD holds the sidecar's path or a copy of its config.md; \
         if only the index does"
    )
}

#[test]
fn a_sidecars_path_is_found_wherever_an_item_is() {
    let fx = linked();
    fx.worktree("wt");
    link(&fx, "foo-local");
    // Settings where Claude Code does not read them, and what someone made
    // in place of `.codex/`.
    let settings = "wt/.claude/settings.local.json";
    put(&fx.at(settings), fs::read(fx.at(SETTINGS)).unwrap());
    fs::rename(fx.at("wt/.codex"), fx.at("codex")).unwrap();
    symlink(fx.at("foo-local"), fx.at("wt/.codex")).unwrap();
    fx.git(&["-C", "wt", "add", "-f", ".claude", ".codex"]);
    finds(&fx, 1, &[&held(&fx, "wt/.codex"), &held(&fx, settings)]);
}

#[test]
fn a_tracked_item_that_git_cannot_read_leaves_the_rest_checked() {
    let fx = linked();
    fx.git(&["-C", "foo", "add", "-f", "GEMINI.md"]);
    let blob = fx.git(&["-C", "foo", "rev-parse", ":GEMINI.md"]);
    let (dir, rest) = blob.split_at(2);
    fs::remove_file(fx.at(&format!("foo/.git/objects/{dir}/{rest}"))).unwrap();
    let foo = fx.at("foo");
    let unread = format!(
        "unchecked: {foo}/GEMINI.md: whether it gives the sidecar away is unknown; Git cannot read"
    );
    finds(&fx, 2, &[&unread]);
    let (_, found) = findings(&mut fx.command("foo", &["doctor"]));
    for ok in [
        format!("ok: {foo}: .codex/"),
        format!("ok: {}", fx.at(SETTINGS)),
    ] {
        assert!(found.contains(&ok), "{found:?}");
    }
}

#[test]
fn a_copy_of_the_config_in_the_projects_file_is_told() {
    let fx = unlinked();
    let gemini = fx.at("foo/GEMINI.md");
    fx.stage("GEMINI.md", "theirs\n");
    fx.commit("a");
    link(&fx, "foo-local");
    let theirs = format!("note: {gemini}: the project tracks it, so link writes nothing");
    finds(&fx, 0, &[&theirs]);

    // In the worktree alone, and then in Git, too.
    put(&gemini, "rules\n");
    let leads = format!(
        "tracked: {gemini}: Git tracks it, and it holds the sidecar's path or a copy of its \
         config.md, so take that out"
    );
    finds(&fx, 1, &[&leads]);
    fx.stage("GEMINI.md", "rules\n");
    finds(&fx, 1, &[&held(&fx, "foo/GEMINI.md")]);
    put(&gemini, "theirs\n");
    finds(&fx, 1, &[&held(&fx, "foo/GEMINI.md")]);

    // All of it, not a part.
    fx.stage("GEMINI.md", "rules\nof theirs\n");
    finds(&fx, 0, &[&theirs]);
}

#[test]
fn a_copy_of_what_the_project_says_itself_is_none_of_the_sidecars() {
    let fx = unlinked();
    fx.stage("GEMINI.md", "theirs\n");
    fx.stage("AGENTS.md", "theirs\n");
    let config = fx.at("foo-local/config.md");
    fs::remove_file(&config).unwrap();
    symlink("../foo/AGENTS.md", &config).unwrap();
    fx.commit_sidecar("theirs");
    link(&fx, "foo-local");
    let gemini = fx.at("foo/GEMINI.md");
    let theirs = format!("note: {gemini}: the project tracks it, so link writes nothing");
    let path_only = format!("path-only: {config}: it is a symlink");
    finds(&fx, 1, &[&theirs, &path_only]);

    // From another worktree, too.
    fx.commit("a");
    fx.git(&["-C", "foo", "worktree", "add", "-q", "../wt"]);
    link(&fx, "foo-local");
    let wt = fx.at("wt/GEMINI.md");
    let theirs_in_wt = format!("note: {wt}: the project tracks it, so link writes nothing");
    finds(&fx, 1, &[&theirs, &theirs_in_wt, &path_only]);

    // Whatever line ends the worktree has.
    fx.stage(".gitattributes", "*.md text eol=crlf\n");
    fx.commit("b");
    for name in ["foo/AGENTS.md", "foo/GEMINI.md"] {
        put(&fx.at(name), "theirs\r\n");
    }
    finds(&fx, 1, &[&theirs, &theirs_in_wt, &path_only]);
}

#[test]
fn a_copy_of_a_private_file_that_config_md_leads_to_is_told() {
    let fx = unlinked();
    fx.stage("AGENTS.md", "theirs\n");
    fx.stage("GEMINI.md", "theirs\n");
    fx.commit("a");
    link(&fx, "foo-local");
    let config = fx.at("foo-local/config.md");
    let gemini = fx.at("foo/GEMINI.md");
    let leads = format!("tracked: {gemini}: Git tracks it, and it holds");
    fx.clone("dotfiles", None);
    // Even once Git holds the copy, at the same path or not.
    for name in ["AGENTS.md", "GEMINI.md"] {
        let private = fx.at(&format!("dotfiles/{name}"));
        put(&private, "private\n");
        fx.git(&["-C", "dotfiles", "add", name]);
        fs::remove_file(&config).unwrap();
        symlink(&private, &config).unwrap();
        fx.stage("GEMINI.md", "private\n");
        for ours in ["theirs\n", "private\n"] {
            fx.stage("AGENTS.md", ours);
            let (_, found) = wrong(&fx, "foo");
            let told = found.iter().any(|line| line.starts_with(&leads));
            assert!(told, "{name} {ours}: {found:?}");
        }
    }
}

#[test]
fn a_copy_of_an_untracked_file_in_another_worktree_is_told() {
    let fx = unlinked();
    fx.commit("a");
    let config = fx.at("foo-local/config.md");
    put(&fx.at("foo/GEMINI.md"), "private\n");
    fs::remove_file(&config).unwrap();
    symlink("../foo/GEMINI.md", &config).unwrap();
    fx.git(&["-C", "foo", "worktree", "add", "-q", "../wt"]);
    fx.run("foo-local", &["link", "../foo"]);
    let gemini = fx.at("wt/GEMINI.md");
    fs::remove_file(&gemini).ok();
    put(&gemini, "private\n");
    fx.git(&["-C", "wt", "add", "-f", "GEMINI.md"]);
    let (_, found) = wrong(&fx, "wt");
    let leads = format!("tracked: {gemini}: Git tracks it, and it holds");
    let told = found.iter().any(|line| line.starts_with(&leads));
    assert!(told, "{found:?}");
}

#[test]
fn a_copy_with_other_line_ends_is_told() {
    let fx = unlinked();
    fx.stage("GEMINI.md", "theirs\n");
    fx.commit("a");
    put(&fx.at("foo-local/config.md"), "one\r\ntwo\r\n");
    fx.commit_sidecar("b");
    link(&fx, "foo-local");
    let gemini = fx.at("foo/GEMINI.md");
    put(&gemini, "one\ntwo\n");
    let leads = format!("tracked: {gemini}: Git tracks it, and it holds");
    finds(&fx, 1, &[&leads]);
}

#[test]
fn what_leads_to_the_sidecar_in_the_projects_settings_is_told() {
    let fx = unlinked();
    fx.stage(".claude/settings.local.json", "{}\n");
    fx.commit("a");
    let (code, out, err) = fx.run("foo-local", &["link", "../foo"]);
    assert_eq!(code, Some(1), "{out}{err}");
    let settings = fx.at(SETTINGS);
    let theirs = format!("tracked: {settings}: the project tracks it, so link does not add");
    finds(&fx, 1, &[&theirs]);
    let store = fx.at("foo-local");
    let leak = format!("{{\"additionalDirectories\": [\"{store}\"]}}\n");
    put(&settings, &leak);
    let holds = "the project tracks it, and it holds the sidecar's path in the worktree";
    finds(&fx, 1, &[&format!("tracked: {settings}: {holds}")]);
    put(&settings, "{}\n");

    // Also where Claude Code does not read them.
    fx.git(&["-C", "foo", "worktree", "add", "-q", "../wt"]);
    fx.run("foo-local", &["link", "../foo"]);
    let other = fx.at("wt/.claude/settings.local.json");
    put(&other, &leak);
    finds(&fx, 1, &[&format!("tracked: {other}: {holds}"), &theirs]);
}

#[test]
fn a_file_of_the_projects_own_gives_nothing_away() {
    let fx = linked();
    let foo = fx.at("foo");
    // The tool's config.toml stays beside it until link, as after a switch of
    // branches.
    put(&fx.at("foo/.codex/rules.md"), "theirs\n");
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    put(&fx.at("foo/GEMINI.md"), "theirs\n");
    fx.git(&["-C", "foo", "add", "-f", "GEMINI.md", ".codex/rules.md"]);
    fx.commit("a");
    let theirs = |item| format!("note: {foo}/{item}: the project tracks it, so link writes nothi");
    let (gemini, codex) = (theirs("GEMINI.md"), theirs(".codex/"));
    let stale = |item| format!("stale: {foo}/{item}: the record lists it as the tool's still");
    let (no_gemini, no_codex) = (stale("GEMINI.md"), stale(".codex/"));
    let deny = "stale: deny Edit(/.codex/**) in";
    finds(&fx, 1, &[&gemini, &no_gemini, &codex, &no_codex, deny]);
    link(&fx, "foo-local");
    finds(&fx, 0, &[&gemini, &codex]);

    // Nothing else gives Claude Code the sidecar.
    put(&fx.at(SETTINGS), "{}\n");
    fx.git(&["-C", "foo", "add", "-f", ".claude"]);
    let settings = format!(
        "tracked: {}: the project tracks it, so link",
        fx.at(SETTINGS)
    );
    finds(&fx, 1, &[&gemini, &codex, &settings]);
}

#[test]
fn an_item_that_git_shows_is_told_with_what_link_can_do() {
    let fx = linked();
    let shown = |item: &str, why: &str| {
        let path = fx.at("foo");
        format!("not-ignored: {path}/{item}: Git does not ignore it, so git add takes it; {why}")
    };
    let adds = |item| shown(item, "oss-sidecar link adds it to info/exclude");
    let outranked = |item, rule: &str| {
        let why = "outranks the one that link adds, so link writes nothing there";
        shown(item, &format!("{rule} {why}"))
    };
    let taken = |item, rule: &str| {
        let takes = "oss-sidecar link takes it away unless someone changed it, since";
        outranked(item, &format!("{takes} {rule}"))
    };
    let settings = ".claude/settings.local.json";
    let config = ".codex/config.toml";
    let excluded = fx.read(EXCLUDE);

    let ignore = "!/GEMINI.md\n!/.codex/config.toml\n!settings.local.json\n";
    put(&fx.at("foo/.gitignore"), ignore);
    let want = [
        taken("GEMINI.md", "!/GEMINI.md in .gitignore"),
        taken(config, "!/.codex/config.toml in .gitignore"),
        outranked(settings, "!settings.local.json in .gitignore"),
    ];
    let want: Vec<&str> = want.iter().map(String::as_str).collect();
    finds(&fx, 1, &want);
    // Also before link has added its own.
    put(&fx.at(EXCLUDE), "");
    finds(&fx, 1, &want);
    // Without the item, there is none to take away.
    put(&fx.at(EXCLUDE), &excluded);
    fs::rename(fx.at("foo/.codex"), fx.at("codex")).unwrap();
    let absent = outranked(config, "!/.codex/config.toml in .gitignore");
    finds(&fx, 1, &[want[0], &absent, want[2]]);
    fs::rename(fx.at("codex"), fx.at("foo/.codex")).unwrap();

    // A rule after the tool's in the same file.
    fs::remove_file(fx.at("foo/.gitignore")).unwrap();
    put(&fx.at(EXCLUDE), format!("{excluded}!/GEMINI.md\n"));
    let later = taken("GEMINI.md", "!/GEMINI.md in .git/info/exclude");
    finds(&fx, 1, &[&later]);

    // The user's own file counts for less, and so does a rule for the
    // directory of the file that the tool's rule is for.
    put(&fx.at(EXCLUDE), "");
    put(&fx.at("ignore"), "!GEMINI.md\n");
    fx.git(&["config", "--global", "core.excludesFile", &fx.at("ignore")]);
    put(&fx.at("foo/.gitignore"), "!/.codex/\n");
    let want = [adds("GEMINI.md"), adds(config), adds(settings)];
    finds(&fx, 1, &want.each_ref().map(String::as_str));
    link(&fx, "foo-local");
    finds(&fx, 0, &[]);
}

#[test]
fn a_codex_of_the_users_is_told_also_where_a_rule_shows_a_config_there() {
    let fx = linked();
    // Not removed, since one made again may get the same inode.
    fs::rename(fx.at("foo/.codex"), fx.at("codex")).unwrap();
    put(&fx.at("foo/.codex/skills/a"), "draft\n");
    put(&fx.at("foo/.gitignore"), "!/.codex/config.toml\n");
    fx.run("foo", &["link"]);
    let codex = fx.at("foo/.codex/");
    finds(&fx, 1, &[&format!("foreign: {codex}: not the tool's")]);
}

#[test]
fn a_sidecar_that_link_has_not_verified_is_told() {
    let fx = linked();
    let foo = fx.at("foo");
    let (old, new) = (fx.at("foo-local"), fx.at("bar-local"));
    fx.git(&["clone", "-q", "foo-local", "bar-local"]);
    fx.git(&["-C", "bar-local", "remote", "remove", "origin"]);
    fx.link(&new);
    let other = "made for another sidecar; oss-sidecar link replaces it";
    let settings = fx.at(SETTINGS);
    let want = [
        format!(
            "unverified: oss-sidecar link has not verified {new}, but {old}; until it does, the \
             guard stops every commit, and every push that does more than delete, and hooks repair \
             nothing"
        ),
        format!("stale: {foo}/GEMINI.md: {other}"),
        format!("stale: {foo}/.codex/config.toml: {other}"),
        format!("missing: additionalDirectories {new} in {settings}: not there"),
        format!("stale: additionalDirectories {old} in {settings}: for another sidecar"),
    ];
    let want = want.each_ref().map(String::as_str);
    finds(&fx, 1, &want);
    let args = ["commit", "--allow-empty", "-m", "a"];
    let mut git = fx.isolated(Command::new("git"));
    let (code, _, err) = told(git.args(IDENTITY).args(["-C", "foo"]).args(args));
    assert_eq!(code, Some(1), "{err}");
    // An entry that the user took out is not missed.
    put(&settings, "{}");
    finds(
        &fx,
        1,
        &[
            want[0],
            want[1],
            want[2],
            want[3],
            &format!("missing: deny Edit(/.codex/**) in {settings}"),
        ],
    );
    link(&fx, "bar-local");
    finds(&fx, 0, &[]);
}

#[test]
fn a_record_that_does_not_read_leaves_the_rest_checked() {
    let fx = linked();
    fx.publish();
    put(&fx.at(RECORD), "{");
    let start = format!(
        "unchecked: {}: the rest of the connection is not checked; {}: ",
        fx.at("foo"),
        fx.at(RECORD)
    );
    let pushes = format!("unchecked: {}: remote origin pushes to", fx.at("foo-local"));
    finds(&fx, 2, &[&start, &pushes]);
}

#[test]
fn a_link_without_a_remote_is_noted() {
    let fx = unlinked();
    fx.git(&["-C", "foo", "remote", "remove", "origin"]);
    link(&fx, "foo-local");
    let foo = fx.at("foo");
    let held = "no remote yet, so the link holds by oss-sidecar.public; once there is one";
    finds(&fx, 0, &[&format!("provisional: {foo}: {held}")]);
    let url = "https://github.com/example/foo";
    fx.git(&["-C", "foo", "remote", "add", "origin", url]);
    finds(&fx, 0, &[]);
}

#[test]
fn a_main_worktree_that_is_not_known_from_here_is_unchecked() {
    let fx = unlinked();
    fs::remove_dir_all(fx.at("foo")).unwrap();
    fx.git(&["init", "-q", "--separate-git-dir", "foo.git", "foo"]);
    let url = "https://github.com/example/foo";
    fx.git(&["-C", "foo", "remote", "add", "origin", url]);
    fx.worktree("wt");
    link(&fx, "foo-local");
    finds(&fx, 0, &[]);
    let (code, found) = wrong(&fx, "wt");
    let why = "skipped: the main worktree, with the settings of Claude Code: a separate Git ";
    assert!(found[0].starts_with(why), "{found:?}");
    assert_eq!((code, found.len()), (2, 1), "{found:?}");
}

#[test]
fn nothing_is_written() {
    let fx = linked();
    fs::remove_file(fx.at("foo/GEMINI.md")).unwrap();
    put(&fx.at(SETTINGS), "{}");
    put(&fx.at("foo-local/config.md"), "changed\n");
    put(&fx.at(CONFIG), project(&fx.at("foo"), "trusted"));
    put(&fx.at("foo/pkg/.codex/config.toml"), "");
    fn all(directory: &str, found: &mut Vec<String>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            let path = path.to_str().unwrap();
            let changed = meta.modified().unwrap();
            found.push(format!("{path} {:?} {changed:?}", meta.permissions()));
            if meta.is_dir() {
                all(path, found);
            }
        }
    }
    let state = || {
        let mut found = Vec::new();
        for root in ["foo", "foo-local", "home"] {
            all(&fx.at(root), &mut found);
        }
        found.sort();
        found
    };
    let before = state();
    assert_eq!(wrong(&fx, "foo").0, 1);
    assert_eq!(wrong(&fx, "foo-local").0, 1);
    assert_eq!(state(), before);
}

// --- what Codex loads ----------------------------------------------------------

/// The user's own writable roots, as a `config.toml` lists them.
const ROOTS: &str = "[sandbox_workspace_write]\nwritable_roots = [\"/cache\"]\n";

/// The start of the finding that Codex trusts `foo`, and so what is in it.
fn trusted(fx: &Linked) -> String {
    let top = fx.at("foo");
    format!("note: codex: {top}: trusted ({top}), so on every branch Codex loads")
}

#[test]
fn whether_codex_trusts_the_worktrees_is_told() {
    let fx = unlinked();
    fx.worktree("wt");
    link(&fx, "foo-local");
    let (foo, wt) = (fx.at("foo"), fx.at("wt"));
    finds(&fx, 0, &[]);
    put(&fx.at(CONFIG), "");
    let undecided = format!("note: codex: {foo}, {wt}: not trusted, so Codex does not load");
    finds(&fx, 0, &[&undecided]);
    let (trust, distrust) = (project(&foo, "trusted"), project(&wt, "untrusted"));
    put(&fx.at(CONFIG), trust + &distrust);
    let untrusted = format!("note: codex: {wt}: marked untrusted ({wt}), so Codex does not");
    finds(&fx, 0, &[&trusted(&fx), &untrusted]);
}

#[test]
fn where_codex_loads_the_tools_file_the_users_roots_are_noted() {
    let fx = linked();
    let trust = project(&fx.at("foo"), "trusted");
    let config = fx.at(CONFIG);
    put(&config, format!("{ROOTS}{trust}"));
    let replaced = format!(
        "note: codex: where it is trusted, .codex/config.toml takes the place of the \
         writable_roots in {config}; "
    );
    finds(&fx, 0, &[&trusted(&fx), &replaced]);
    // Only where the file is there.
    let own = fx.read("foo/.codex/config.toml");
    put(&fx.at("foo/.codex/config.toml"), "");
    let changed = format!("changed: {}/.codex/config.toml: ", fx.at("foo"));
    finds(&fx, 1, &[&changed, &trusted(&fx)]);
    put(&fx.at("foo/.codex/config.toml"), own);
    // With these, Codex looks at no such roots, the user's own included.
    let permissions = "default_permissions = \":workspace\"\n";
    put(&config, format!("{permissions}{ROOTS}{trust}"));
    let passed = format!(
        "note: codex: {config} sets default_permissions, with which the writable_roots in \
         .codex/config.toml do not count; "
    );
    finds(&fx, 0, &[&trusted(&fx), &passed]);
    // Elsewhere, neither says anything of the sidecar.
    put(&config, format!("{permissions}{ROOTS}"));
    let untrusted = format!("note: codex: {}: not trusted", fx.at("foo"));
    finds(&fx, 0, &[&untrusted]);
}

#[test]
fn a_codex_directory_below_the_root_is_told() {
    let fx = linked();
    let foo = fx.at("foo");
    for dir in ["node_modules/x", "pkg"] {
        put(&fx.at(&format!("foo/{dir}/.codex/config.toml")), "");
    }
    // Codex has never run.
    finds(&fx, 0, &[]);
    let nested = |state: &str, dir: &str| {
        format!(
            "{state}: {foo}/{dir}/.codex/config.toml: not tracked, so oss-sidecar codex refuses \
             to start in {foo}/{dir} or below, and Codex without it loads what is there"
        )
    };
    let [x, pkg] = ["node_modules/x", "pkg"].map(|dir| nested("note", dir));
    put(&fx.at(CONFIG), project(&fx.at("foo"), "trusted"));
    let [x_loaded, pkg_loaded] = ["node_modules/x", "pkg"].map(|dir| nested("nested", dir));
    finds(&fx, 1, &[&trusted(&fx), &x_loaded, &pkg_loaded]);
    let (distrust, trust) = (
        project(&foo, "untrusted"),
        project(&format!("{foo}/pkg"), "trusted"),
    );
    put(&fx.at(CONFIG), distrust + &trust);
    let untrusted = format!("note: codex: {foo}: marked untrusted");
    finds(&fx, 1, &[&untrusted, &x, &pkg_loaded]);

    // What it trusts is not known, but what there is, is.
    let trust = project(&fx.at("foo"), "trusted");
    for config in [
        "projects = [\n".to_owned(),
        format!("project_root_markers = [\".hg\"]\n{trust}"),
    ] {
        put(&fx.at(CONFIG), config);
        let unknown = format!("unchecked: codex: {}", fx.at(CONFIG));
        finds(&fx, 2, &[&unknown, &x, &pkg]);
    }
    let mut command = fx.command("foo", &["doctor"]);
    let (code, found) = findings(command.env("CODEX_HOME", fx.at("nowhere")));
    let unknown = format!(
        "unchecked: codex: CODEX_HOME={} is not a directory, so what it trusts is not known, and \
         oss-sidecar codex does not work",
        fx.at("nowhere")
    );
    assert!(found.contains(&unknown), "{found:?}");
    assert!(found.iter().any(|line| line.starts_with(&pkg)), "{found:?}");
    assert_eq!(code, 2);
}

#[test]
fn a_codex_directory_of_the_branch_is_told_where_it_is_trusted() {
    let fx = linked();
    let foo = fx.at("foo");
    for path in [".codex/rules/a.rules", "pkg/.codex/config.toml"] {
        put(&fx.at(&format!("foo/{path}")), "");
        fx.git(&["-C", "foo", "add", "-f", path]);
    }
    let kept = format!("note: {foo}/.codex/: the project tracks it");
    // Until link, which takes the tool's file from beside those.
    let stale = format!("stale: {foo}/.codex/: the record lists it");
    let deny = "stale: deny Edit(/.codex/**) in".to_owned();
    put(&fx.at(CONFIG), "");
    let untrusted = format!("note: codex: {foo}: not trusted");
    finds(&fx, 1, &[&kept, &stale, &deny, &untrusted]);
    let config = format!("{ROOTS}{}", project(&fx.at("foo"), "trusted"));
    put(&fx.at(CONFIG), config);
    let loaded = |dir: &str| {
        format!(
            "loaded: {dir}/.codex/: the current branch tracks it, and Codex trusts it, so \
             sessions started in {dir} or below load it"
        )
    };
    let [root, pkg] = [foo.clone(), format!("{foo}/pkg")].map(|dir| loaded(&dir));
    // The tool's file is still there, and so takes the place of the roots.
    let replaced = "note: codex: where it is trusted, .codex/config.toml takes the place of";
    let trust = trusted(&fx);
    let want = [&kept, &stale, &deny, &trust, &root, &pkg, replaced];
    finds(&fx, 1, &want);
    let starts = |found: &[String]| {
        let loaded = found.iter().filter(|line| line.starts_with("loaded: "));
        loaded
            .filter(|line| line.contains("start Codex with oss-sidecar codex"))
            .count()
    };
    assert_eq!(starts(&wrong(&fx, "foo").1), 2);
    // Files that are not the branch's, beside those that are.
    for file in ["rules/b.rules", "rules/c.rules"] {
        put(&fx.at(&format!("foo/.codex/{file}")), "");
    }
    put(&fx.at("foo/pkg/.codex/hooks.json"), "{}");
    let foreign = format!(
        "foreign: {foo}/.codex/rules/b.rules and 1 more there: not tracked, so oss-sidecar codex \
         refuses to start in {foo} or below"
    );
    let nested = format!("nested: {foo}/pkg/.codex/hooks.json: not tracked");
    let want = [
        &kept, &stale, &deny, &trust, &root, &foreign, &pkg, &nested, replaced,
    ];
    finds(&fx, 1, &want);
    // With which oss-sidecar codex does not start there.
    assert_eq!(starts(&wrong(&fx, "foo").1), 0);
    // A config.toml of someone else's is told of, too, and not taken for one
    // that grants.
    put(&fx.at("foo/.codex/config.toml"), "");
    let foreign = format!("foreign: {foo}/.codex/config.toml and 2 more there: not tracked");
    let want = [&kept, &stale, &deny, &trust, &root, &foreign, &pkg, &nested];
    finds(&fx, 1, &want.map(String::as_str));
    // Neither is one that does not read, which hides nothing else.
    let own = fx.at("foo/.codex/config.toml");
    fs::set_permissions(&own, fs::Permissions::from_mode(0o000)).unwrap();
    let want = [&kept, &trust, &root, &foreign, &pkg, &nested];
    finds(&fx, 1, &want.map(String::as_str));
    put(&fx.at(CONFIG), "");
    let note = |file: &str| {
        format!("note: {foo}/{file}: not tracked, so oss-sidecar codex refuses to start in {foo}")
    };
    let [root, pkg] = [
        ".codex/config.toml and 2 more there",
        "pkg/.codex/hooks.json",
    ]
    .map(note);
    finds(&fx, 0, &[&kept, &untrusted, &root, &pkg]);
}

#[test]
fn a_worktree_that_git_does_not_list_leaves_the_others_checked() {
    let fx = unlinked();
    fx.worktree("wt");
    link(&fx, "foo-local");
    put(&fx.at("wt/pkg/.codex/config.toml"), "");
    put(&fx.at(CONFIG), project(&fx.at("foo"), "trusted"));
    let failing = "case \"$(pwd) $*\" in *'/foo '*' ls-files -z -t '*) exit 128;; esac";
    let mut command = fx.command("foo", &["doctor"]);
    let path = format!("{}:{}", fx.git_after("broken", failing), fx.at("bin"));
    let (code, found) = findings(command.env("PATH", path));
    let unknown = format!(
        "unchecked: {}: what Codex loads there is not known; git ",
        fx.at("foo")
    );
    let nested = format!("nested: {}/pkg/.codex/config.toml: ", fx.at("wt"));
    for want in [unknown, nested] {
        let told = found.iter().any(|line| line.starts_with(&want));
        assert!(told, "{want}: {found:?}");
    }
    assert_eq!(code, 2);
}

// --- what the sidecar keeps for each branch -------------------------------------

#[test]
fn notes_that_no_branch_has_are_told() {
    let fx = linked();
    fx.commit("a");
    fx.manifest(1, HANDOFF);
    let note = |name: &str, text: &str| {
        let path = fx.at(&format!("foo-local/handoff/{name}.md"));
        put(&path, text);
        path
    };
    for name in ["main", "there"] {
        note(name, &format!("branch: refs/heads/{name}\nhead: x\n"));
    }
    fx.git(&[
        "-C",
        "foo",
        "update-ref",
        "refs/remotes/origin/there",
        "HEAD",
    ]);
    // Of a branch that is there, though misnamed: `handoff lint` says so.
    note("Main 2", "branch: refs/heads/main\nhead: x\n");
    fx.commit_sidecar("a");
    finds(&fx, 0, &[]);

    let bare = note("bare", "no header\n");
    let gone = note("gone", "branch: refs/heads/gone\nhead: x\n");
    let short = note("old", "branch: main\nhead: x\n");
    let told = |path: &str, header: &str| {
        format!("unmatched: {path}: no branch of this clone has this note, and {header}; it may")
    };
    finds(
        &fx,
        1,
        &[
            &told(&bare, "it names no branch"),
            &told(&gone, "its header names refs/heads/gone"),
            &told(&short, "its header names main"),
        ],
    );
    // A directory that does not read, and one that the manifest leaves out.
    fs::remove_dir_all(fx.at("foo-local/handoff")).unwrap();
    symlink("handoff", fx.at("foo-local/handoff")).unwrap();
    let unread = format!("unreadable: {}/: ", fx.at("foo-local/handoff"));
    finds(&fx, 2, &[&unread]);
    fx.manifest(1, "");
    fx.commit_sidecar("a");
    finds(&fx, 0, &[]);
}

#[test]
fn translations_to_make_and_sets_that_no_branch_has_are_told() {
    let tx = Translated(linked());
    let fx = &tx.0;
    tx.manifest(TRANSLATIONS);
    fx.commit_sidecar("a");
    let foo = fx.at("foo");
    let set = |name: &str, entries: &str| tx.write_record(name, entries);
    tx.write("a.md", "a\n");
    tx.write("b.md", "b\n");
    let needed =
        |counts| format!("translations: {foo}: {counts}; oss-sidecar tr status lists them");
    finds(fx, 1, &[&needed("2 missing")]);
    let kept = fx.at("foo-local/translations");
    put(&tx.set("main", "a-ja.md"), "A\n");
    put(&tx.set("main", "b-ja.md"), "B\n");
    let a = entry("a.md", "a\n", "A\n");
    set("main", &format!("{a},{}", entry("b.md", "b\n", "B\n")));
    let (code, found) = findings(&mut fx.command("foo", &["doctor"]));
    let all = format!("ok: {foo}: every public document has a matching translation or is excluded");
    assert_eq!((code, found.contains(&all)), (0, true), "{found:?}");
    put(&tx.set("main", "a-ja.md"), "changed\n");
    tx.write("b.md", "changed\n");
    finds(fx, 1, &[&needed("1 modified, 1 stale")]);

    // One document, of which the translations in two sets changed.
    tx.write("b.md", "b\n");
    tx.write("a.md", "new\n");
    put(&tx.set("old", "a-ja.md"), "changed\n");
    set("old", &entry("a.md", "new\n", "A\n"));
    let old = "no branch of this clone has this set, which may be another clone's, or left after refs/heads/old was renamed";
    let old = format!("unmatched: {kept}/old/: {old}");
    finds(fx, 1, &[&needed("1 modified"), &old]);
    tx.write("a.md", "a\n");
    tx.write("b.md", "changed\n");

    set("old", "");
    finds(fx, 1, &[&needed("1 modified, 1 stale"), &old]);
    // Of a set that does not read, nothing is known.
    put(&tx.set("main", ".record.json"), "{");
    let unread = format!("unreadable: {kept}/main/.record.json: ");
    finds(fx, 2, &[&unread, &needed("2 missing"), &old]);
}

#[test]
fn branches_that_git_does_not_list_leave_the_translations_counted() {
    let fx = linked();
    fx.manifest(1, &format!("{HANDOFF}{TRANSLATIONS}"));
    fx.commit_sidecar("a");
    put(&fx.at("foo/a.md"), "a\n");
    let mut command = fx.command("foo", &["doctor"]);
    fx.break_git(&mut command, " for-each-ref ");
    let (code, mut found) = findings(&mut command);
    found.retain(|line| !line.starts_with("ok: "));
    let unknown = format!(
        "unchecked: {}: whether each note and set has a branch is unknown; git ",
        fx.at("foo-local")
    );
    assert!(found[0].starts_with(&unknown), "{found:?}");
    assert!(found[1].contains(": 1 missing; "), "{found:?}");
    assert_eq!((code, found.len()), (2, 2), "{found:?}");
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
    // As Git 2.55 and later list the hooks of an event that is turned off.
    set(&["--unset", &enabled]);
    let listed = "case \"$*\" in *'hook list -z pre-commit') \
                  printf 'event-disabled\\toss-sidecar-pre-commit\\0'; exit;; esac";
    let mut command = fx.command("foo", &["doctor"]);
    command.env(
        "PATH",
        format!("{}:{}", fx.git_after("newer", listed), fx.at("bin")),
    );
    let (code, found) = findings(&mut command);
    let off = "disabled: git pre-commit: hook.pre-commit.enabled is false, so Git runs no hook \
               there, and the guard neither";
    assert!(
        code == 1 && found.iter().any(|line| line == off),
        "{found:?}"
    );
    set(&[&enabled, "false"]);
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

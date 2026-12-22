//! `doctor --global`, with the registration `setup` prints and a script in
//! place of Codex.

mod support;

use std::fs;
use std::os::unix::fs::symlink;

use oss_sidecar::codex::args::version as known;
use serde_json::{Value, json};
use support::executable;
use support::linked::{Linked, put, told};

const EVENTS: [&str; 4] = ["SessionStart", "UserPromptSubmit", "PostToolUse", "Stop"];
const CODEX: &str = "home/.codex/hooks.json";

/// A home directory with the tool in `~/.local/bin`, and no agent yet.
fn home() -> Linked {
    let fx = Linked::checkout();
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

/// The exit status of `doctor --global`, run outside a repository with `env`
/// besides, and its findings as `state: message`.
fn doctor(fx: &Linked, env: &[(&str, &str)]) -> (i32, Vec<String>) {
    let mut command = fx.command(".", &["doctor", "--global"]);
    command
        .env("SHELL", "/bin/sh")
        .env_remove("CLAUDE_CONFIG_DIR");
    command.envs(env.iter().copied());
    let (code, out, err) = told(&mut command);
    assert_eq!(err, "");
    let finding = |line: &str| {
        let (state, message) = line.split_once(' ').unwrap();
        format!("{state}: {}", message.trim_start())
    };
    (code.unwrap(), out.lines().map(finding).collect())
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
        of("exited 3: why; Codex runs hooks this way where that is your login shell")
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
    for home in homes {
        let (code, findings) = doctor(&fx, &[("CODEX_HOME", &home), ("PATH", "bin")]);
        assert_eq!(code, 0, "{home}: {findings:?}");
        assert!(findings.contains(&"ok: codex Stop: enabled and trusted in Codex".to_owned()));
    }
}

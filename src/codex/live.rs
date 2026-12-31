//! What Codex itself says of the user's hooks, asked through the JSON-RPC of
//! `codex app-server`. See "Weak points" in docs/design.md.
//!
//! Codex reads the requests in the order they come, so all of them go at
//! once, and the answer to the last is the one to wait for. It answers
//! nothing more once its stdin ends, and may then take long to exit, so it
//! is stopped when it has answered (source, codex-cli 0.179.0).

use std::ffi::OsString;
use std::time::Duration;

use serde_json::{Value, json};

use crate::fsx::same_path;
use crate::rt::Deadline;
use crate::rt::proc::{self, Options};

const TIMEOUT: Duration = Duration::from_secs(10);

/// The ids of the requests, in the order they go.
const INITIALIZE: u8 = 1;
const FEATURES: u8 = 2;
const HOOKS: u8 = 3;

/// Whether Codex runs a hook it loaded.
#[derive(Debug, PartialEq)]
pub enum Status {
    Trusted,
    /// Turned off by the user.
    Off,
    /// Trusted, but for another definition.
    Modified,
    Untrusted,
    /// What no version known says.
    Unknown {
        enabled: Value,
        trust: Value,
    },
}

/// A hook as Codex lists it.
#[derive(Debug, PartialEq)]
struct Hook {
    /// The path of its file, its event and its indexes there.
    key: String,
    path: String,
    status: Status,
}

#[derive(Debug, PartialEq)]
pub struct Answer {
    /// Whether it says that `features.hooks` is off, or the error it gave
    /// instead.
    pub off: Result<bool, String>,
    /// The hooks it loaded, whether it runs them or not.
    hooks: Vec<Hook>,
    pub warnings: Vec<String>,
}

impl Answer {
    /// What Codex says of the hook at `index` in the matcher group `group`
    /// of `event` in `file`, or None when it did not load it. Codex may spell
    /// the file's path in another way.
    pub fn status(&self, file: &str, event: &str, group: usize, index: usize) -> Option<&Status> {
        let place = format!("{}:{group}:{index}", snake(event));
        let hook = self.hooks.iter().find(|hook| {
            hook.key == format!("{}:{place}", hook.path)
                && same_path(&hook.path, file).unwrap_or(false)
        });
        hook.map(|hook| &hook.status)
    }
}

/// Asks the Codex at `exe`, started with `env`, for the hooks of a session
/// outside any project; or says why it did not tell.
pub fn ask(exe: &str, env: &[(OsString, OsString)]) -> Result<Answer, String> {
    let client = json!({"name": crate::NAME, "version": crate::VERSION});
    let input: String = [
        json!({"id": INITIALIZE, "method": "initialize", "params": {"clientInfo": client}}),
        json!({"method": "initialized"}),
        json!({"id": FEATURES, "method": "experimentalFeature/list", "params": {}}),
        // No project's configuration counts at the root.
        json!({"id": HOOKS, "method": "hooks/list", "params": {"cwds": ["/"]}}),
    ]
    .iter()
    .map(|message| format!("{message}\n"))
    .collect();
    let options = Options {
        env: Some(env),
        timeout: Some(TIMEOUT),
        input: Some(input.as_bytes()),
        until: Some(|stdout| reply(stdout, HOOKS).is_some()),
        ..Options::default()
    };
    // Without plugins, it syncs none over the network.
    let argv = [exe, "app-server", "--disable", "plugins"];
    let output = proc::run(&Deadline::unarmed(), &argv, options).map_err(|e| match e {
        proc::Error::Timeout => format!("no answer within {} seconds", TIMEOUT.as_secs()),
        e => e.to_string(),
    })?;
    let features = result(&output.stdout, FEATURES, "experimentalFeature/list");
    let off = features.unwrap_or(Ok(Value::Null)).map(|features| {
        let mut features = features["data"].as_array().into_iter().flatten();
        features.any(|feature| feature["name"] == "hooks" && feature["enabled"] == false)
    });
    let Some(listed) = result(&output.stdout, HOOKS, "hooks/list") else {
        let refused = off.map_or_else(|why| why + "; ", |_| String::new());
        let stderr = String::from_utf8_lossy(&output.stderr);
        let why = format!(
            "{refused}it exited {} without an answer: {stderr}",
            output.code
        );
        return Err(why.trim_end_matches([':', ' ', '\n']).to_owned());
    };
    let entry = &listed?["data"][0];
    let texts = |key: &str| entry[key].as_array().into_iter().flatten().map(message);
    let errors: Vec<String> = texts("errors").collect();
    if !errors.is_empty() {
        return Err(errors.join("; "));
    }
    let Some(hooks) = entry["hooks"].as_array() else {
        return Err("hooks/list gave a reply of an unknown shape".to_owned());
    };
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let hooks = hooks.iter().map(|hook| Hook {
        key: text(&hook["key"]),
        path: text(&hook["sourcePath"]),
        status: status(&hook["enabled"], &hook["trustStatus"]),
    });
    Ok(Answer {
        off,
        hooks: hooks.collect(),
        warnings: texts("warnings").collect(),
    })
}

fn status(enabled: &Value, trust: &Value) -> Status {
    match (enabled.as_bool(), trust.as_str()) {
        (Some(false), _) => Status::Off,
        (Some(true), Some("trusted" | "managed")) => Status::Trusted,
        (Some(true), Some("modified")) => Status::Modified,
        (Some(true), Some("untrusted")) => Status::Untrusted,
        _ => Status::Unknown {
            enabled: enabled.clone(),
            trust: trust.clone(),
        },
    }
}

/// `SessionStart` as `session_start`, as Codex writes an event in a key.
fn snake(event: &str) -> String {
    let mut out = String::new();
    for c in event.chars() {
        if c.is_ascii_uppercase() && !out.is_empty() {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// The response to the request `id` among the lines of `stdout`. A request
/// of Codex's own may have the same id.
fn reply(stdout: &[u8], id: u8) -> Option<Value> {
    let lines = stdout.split(|&byte| byte == b'\n');
    lines
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find(|message| message["id"] == id && message.get("method").is_none())
}

/// The result of the request `id` for `method`, or the error that Codex gave
/// instead; None without a response.
fn result(stdout: &[u8], id: u8, method: &str) -> Option<Result<Value, String>> {
    let mut reply = reply(stdout, id)?;
    Some(match reply.get("error") {
        Some(error) => Err(format!("{method}: {}", message(error))),
        None => Ok(reply["result"].take()),
    })
}

/// What an error or a warning says: its `message`, or the text it is.
fn message(value: &Value) -> String {
    let text = value.get("message").unwrap_or(value);
    text.as_str()
        .map_or_else(|| text.to_string(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::testdir::{TestDir, executable};

    /// What `ask` makes of a Codex that is the shell script `body`.
    fn asked(dir: &TestDir, body: &str) -> Result<Answer, String> {
        let exe = dir.at("codex");
        executable(&exe, &format!("#!/bin/sh\n{body}\n"), 0o755);
        let env: Vec<_> = std::env::vars_os().collect();
        ask(&exe, &env)
    }

    #[test]
    fn it_sends_every_request_and_reads_the_answers() {
        let dir = TestDir::new();
        let log = dir.at("log");
        let body = format!(
            r#"echo "$*" > '{log}'
while read -r line; do
    printf '%s\n' "$line" >> '{log}'
    case $line in
    *'"initialize"'*) echo '{{"id":1,"result":{{}}}}' ;;
    *experimentalFeature/list*)
        echo '{{"id":2,"result":{{"data":[{{"name":"a"}},{{"name":"hooks","enabled":true}}]}}}}' ;;
    *hooks/list*)
        echo '{{"id":3,"method":"a/request","params":{{}}}}'
        echo '{{"method":"a/notice"}}'
        echo '{{"id":3,"result":{{"data":[{{"warnings":["w"],"errors":[],"hooks":[{{"key":"/h:stop:0:0","sourcePath":"/h","enabled":true,"trustStatus":"trusted"}}]}}]}}}}' ;;
    esac
done"#
        );
        let hook = Hook {
            key: "/h:stop:0:0".into(),
            path: "/h".into(),
            status: Status::Trusted,
        };
        let want = Answer {
            off: Ok(false),
            hooks: vec![hook],
            warnings: vec!["w".into()],
        };
        assert_eq!(asked(&dir, &body), Ok(want));
        let log = std::fs::read_to_string(&log).unwrap();
        let (args, sent) = log.split_once('\n').unwrap();
        assert_eq!(args, "app-server --disable plugins");
        let sent: Vec<Value> = sent
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let methods: Vec<_> = sent.iter().map(|message| &message["method"]).collect();
        let want = [
            "initialize",
            "initialized",
            "experimentalFeature/list",
            "hooks/list",
        ];
        assert_eq!(methods, want);
        assert_eq!(sent[0]["params"]["clientInfo"]["name"], "oss-sidecar");
        assert_eq!(sent[3]["params"], json!({"cwds": ["/"]}));
    }

    #[test]
    fn what_codex_leaves_out_is_not_told() {
        let dir = TestDir::new();
        let bare = r#"echo '{"id":3,"result":{"data":[{"hooks":[]}]}}'"#;
        let want = Answer {
            off: Ok(false),
            hooks: Vec::new(),
            warnings: Vec::new(),
        };
        assert_eq!(asked(&dir, bare), Ok(want));
    }

    #[test]
    fn without_a_list_it_says_why() {
        let dir = TestDir::new();
        for (body, why) in [
            (
                "echo 'error: unexpected argument' >&2; echo tip >&2; exit 2",
                "it exited 2 without an answer: error: unexpected argument\ntip",
            ),
            ("echo garbage", "it exited 0 without an answer"),
            (
                r#"echo '{"id":3,"error":{"code":-1,"message":"no such method"}}'"#,
                "hooks/list: no such method",
            ),
            (
                r#"echo '{"id":2,"error":{"code":-1,"message":"no such method"}}'; echo tip >&2"#,
                "experimentalFeature/list: no such method; it exited 0 without an answer: tip",
            ),
            (
                r#"echo '{"id":3,"result":{"data":[{"hooks":[],"errors":[{"path":"p","message":"bad"}]}]}}'"#,
                "bad",
            ),
            (
                r#"echo '{"id":3,"result":{}}'"#,
                "hooks/list gave a reply of an unknown shape",
            ),
        ] {
            assert_eq!(asked(&dir, body), Err(why.to_owned()), "{body}");
        }
    }
}

//! `oss-sidecar hook <agent> <event>`: the entry of the global agent hooks,
//! Python's `hook`.
//!
//! The call always exits 0 and writes stdout once, with one JSON object. On
//! an error or at the deadline it writes `{}`, or what the call prepared
//! so far, and, where a link exists, one notice for the user that names
//! `oss-sidecar doctor`, after that of a failed check for which the turn would
//! have gone on. Nothing about a failure reaches the model. The watchdog of
//! [`Watch`] ends the call at its deadline. See "Hooks: one global dispatcher"
//! and "Injected context" in docs/design.md.

mod before_stop;
mod events;
mod project;
pub mod repair;
pub mod session;
pub(crate) mod session_start;
mod translations;
mod workspace;

use std::any::Any;
use std::error::Error;
use std::ffi::OsString;
use std::io::{self, Read};
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::NAME;
use crate::agents::{AFTER_WRITE_EVENT, Agent, BEFORE_STOP_EVENT, Hook};
use crate::base::json::loads_payload;
use crate::base::posix_path;
use crate::base::text::one_line;
use crate::fsx::{self, Component, Dir, FileType, Mode};
use crate::git::{Git, environment};
use crate::rt::Deadline;
use crate::rt::watch::{self, Watch};
use session::STATE;

/// What starts each notice for the user.
pub const PREFIX: &str = "oss-sidecar: ";
/// The log of failures in the sidecar's `.state/`.
pub const LOG_NAME: &str = "hook-errors.log";
/// What a failure at the deadline says.
const OUT_OF_TIME: &str = "it ran out of time";

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// What one hook call has found so far, for its output on failure.
pub(crate) struct Call<'w> {
    pub agent: Agent,
    pub event: String,
    /// A link was found, so failures earn a notice.
    pub linked: bool,
    /// The sidecar, once the link checks out: where failures are logged.
    pub store: Option<String>,
    pub context: Vec<String>,
    pub notices: Vec<String>,
    /// At Stop, what makes the turn go on.
    block: Option<Block>,
    watch: &'w Watch,
}

/// What makes a turn go on at Stop, unless the call fails.
struct Block {
    /// Why, for the model. One that rests on the session's state being saved
    /// comes by [`Call::give_saved`].
    reason: String,
    /// What the user is told in its place when the call fails.
    instead: Option<String>,
}

impl Call<'_> {
    fn new<'w>(agent: Agent, event: &str, watch: &'w Watch) -> Call<'w> {
        Call {
            agent,
            event: event.to_owned(),
            linked: false,
            store: None,
            context: Vec::new(),
            notices: Vec::new(),
            block: None,
            watch,
        }
    }

    /// The output, given the failure that ended the call, if any.
    fn output(&self, failure: Option<&str>) -> Vec<u8> {
        let mut notices = self.notices.clone();
        let mut block = self.block.as_ref();
        if failure.is_some() {
            notices.extend(block.take().and_then(|block| block.instead.clone()));
        }
        if let Some(failure) = failure.filter(|_| self.linked) {
            let failure = one_line(failure);
            notices.push(format!(
                "{PREFIX}the hook failed ({failure}); run `{NAME} doctor`."
            ));
        }
        let context = self.context.join("\n");
        let reason = block.map(|block| block.reason.as_str());
        let out = self.agent.render(&self.event, &context, &notices, reason);
        rendered(&out)
    }

    /// Makes what the call has found so far the output at the deadline.
    pub fn publish(&self) {
        self.watch.publish(self.output(Some(OUT_OF_TIME)));
    }

    /// Makes what the call has found the output at the deadline once its
    /// state is saved, which alone gives the block.
    pub fn publish_saved(&self) {
        self.watch.publish_saved(self.output(None));
    }

    /// Adds `context` and `notices`, which rest on the session's state being
    /// saved, and publishes them both before and after the save: a deadline
    /// before it gives them now and may give them again, but never loses
    /// them. `block`, the reason for the turn to go on, is given only after
    /// the save. What the call had is returned for [`Call::take_back`].
    pub fn give_saved(
        &mut self,
        context: Vec<String>,
        notices: Vec<String>,
        block: Option<String>,
    ) -> Given {
        let given = Given {
            context: self.context.len(),
            notices: self.notices.len(),
        };
        self.context.extend(context);
        self.notices.extend(notices);
        self.block = block.map(|reason| Block {
            reason,
            instead: None,
        });
        self.publish();
        self.publish_saved();
        given
    }

    /// Takes back what [`Call::give_saved`] added, as the state that the
    /// save would have changed keeps it, and publishes what is left.
    pub fn take_back(&mut self, given: Given) {
        self.context.truncate(given.context);
        self.notices.truncate(given.notices);
        self.block = None;
        self.publish();
    }
}

/// What a call had before [`Call::give_saved`].
pub(crate) struct Given {
    context: usize,
    notices: usize,
}

/// `lines` as notices for the user.
fn prefixed<'a>(lines: impl IntoIterator<Item = &'a String>) -> impl Iterator<Item = String> {
    lines.into_iter().map(|line| format!("{PREFIX}{line}"))
}

/// One JSON object on a line.
fn rendered(out: &Value) -> Vec<u8> {
    let mut data = serde_json::to_vec(out).expect("a JSON value always serializes");
    data.push(b'\n');
    data
}

/// Answers the hook call with the command line `args`, which follow
/// `hook`, and exits 0. `started` is when the process started, from which
/// the call's time counts.
pub fn main(started: Instant, args: &[OsString]) -> ! {
    let known = match args {
        [agent, event] => Agent::named(agent).and_then(|agent| {
            let hook = agent.hook(event.to_str()?)?;
            Some((agent, hook))
        }),
        _ => None,
    };
    let Some((agent, hook)) = known else {
        Watch::new(started).finish(b"{}\n");
    };
    let event = hook.event;
    let watch = Arc::new(Watch::new(started + budget(&hook)));
    if watch.start().is_err() {
        // No deadline can be kept.
        watch.finish(b"{}\n");
    }
    let deadline = Deadline::watched(Arc::clone(&watch));
    let mut call = Call::new(agent, event, &watch);
    let env = environment();
    let git = Git::new(&deadline, &env);
    let ran = panic::catch_unwind(AssertUnwindSafe(|| dispatch(&mut call, &git, &env)));
    let failure = match ran {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(why) => Some(panicked(&*why)),
    };
    if failure.is_some() && deadline.check().is_err() {
        // The watchdog answers.
        watch::park();
    }
    if let (Some(failure), Some(store)) = (&failure, &call.store) {
        let _ = log(&git, store, agent, event, failure);
    }
    watch.finish(&call.output(failure.as_deref()))
}

/// The failure of a call that panicked with `why`, which holds the message.
fn panicked(why: &(dyn Any + Send)) -> String {
    let text = why.downcast_ref::<String>().map(String::as_str);
    match text.or_else(|| why.downcast_ref::<&str>().copied()) {
        Some(text) => format!("it panicked: {text}"),
        None => "it panicked".to_owned(),
    }
}

/// The time a call of `hook` may take. A debug build takes it from
/// `OSS_SIDECAR_HOOK_BUDGET_MS` when that is set, for the tests.
fn budget(hook: &Hook) -> Duration {
    #[cfg(debug_assertions)]
    if let Some(millis) = std::env::var("OSS_SIDECAR_HOOK_BUDGET_MS")
        .ok()
        .and_then(|millis| millis.parse().ok())
    {
        return Duration::from_millis(millis);
    }
    hook.budget
}

fn dispatch(call: &mut Call, git: &Git, env: &[(OsString, OsString)]) -> Result<()> {
    let payload = read_payload()?;
    let cwd = posix_path::abspath(".")?;
    let run = match call.event.as_str() {
        "SessionStart" => session_start::run,
        AFTER_WRITE_EVENT => project::after_write,
        BEFORE_STOP_EVENT => before_stop::run,
        _ => events::run,
    };
    run(call, &payload, git, env, &cwd)
}

/// The payload on stdin: a JSON object, or nothing at all.
fn read_payload() -> Result<Map<String, Value>> {
    let mut data = Vec::new();
    io::stdin().lock().read_to_end(&mut data)?;
    if data.trim_ascii().is_empty() {
        return Ok(Map::new());
    }
    match loads_payload(&data)? {
        Value::Object(payload) => Ok(payload),
        _ => Err("the payload is not a JSON object".into()),
    }
}

/// Appends the failure to the sidecar's `.state/`, if the sidecar ignores
/// it. Neither `.state` nor the log may be a symlink, so the line cannot
/// land anywhere else, such as in the checkout.
fn log(git: &Git, store: &str, agent: Agent, event: &str, failure: &str) -> Result<()> {
    git.deadline().check()?;
    if !session::state_usable(git, store)? {
        return Ok(());
    }
    let dir = Dir::open_under(
        store,
        &[Component::of(STATE)],
        Some(Mode::from_raw_mode(0o777)),
    )?;
    let file = dir.open_append(Component::of(LOG_NAME), Mode::from_raw_mode(0o600))?;
    if fsx::fstat(&file)?.kind() != FileType::RegularFile {
        return Ok(());
    }
    let agent = agent.name();
    let line = format!("{} {agent} {event}: {}\n", utc_now(), one_line(failure));
    io::Write::write_all(&mut &file, line.as_bytes())?;
    Ok(())
}

/// The time now in UTC, as `2026-12-18T05:04:03+00:00`.
fn utc_now() -> String {
    // SAFETY: both only write what they are given, and a zeroed `tm` is one.
    let now = unsafe {
        let mut now = std::mem::zeroed::<libc::tm>();
        libc::gmtime_r(&libc::time(std::ptr::null_mut()), &mut now);
        now
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}+00:00",
        now.tm_year + 1900,
        now.tm_mon + 1,
        now.tm_mday,
        now.tm_hour,
        now.tm_min,
        now.tm_sec
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_is_written_in_utc() {
        let stamp = utc_now();
        assert_eq!(stamp.len(), "2026-12-18T05:04:03+00:00".len(), "{stamp}");
        assert!(
            stamp.starts_with("20") && stamp.ends_with("+00:00"),
            "{stamp}"
        );
    }

    #[test]
    fn a_panic_is_told_with_its_message() {
        let caught = |f: fn()| panicked(&*panic::catch_unwind(f).unwrap_err());
        assert_eq!(caught(|| panic!("boom")), "it panicked: boom");
        assert_eq!(caught(|| panic!("at {}", 1)), "it panicked: at 1");
        assert_eq!(caught(|| panic::panic_any(1)), "it panicked");
    }

    #[test]
    fn a_block_is_given_only_after_the_save() {
        let watch = Watch::new(Instant::now());
        let mut call = Call::new(Agent::Claude, "Stop", &watch);
        call.linked = true;
        let decision = |out: &[u8]| {
            let out: Value = serde_json::from_slice(out).unwrap();
            out.get("decision").cloned()
        };
        let given = call.give_saved(Vec::new(), vec!["n".into()], Some("go on".into()));
        // What the watchdog gives at a deadline before the save, and after.
        let (before, after) = watch.published();
        assert_eq!(decision(&before), None);
        assert_eq!(decision(&after.unwrap()), Some("block".into()));
        // What the call gives once saved, and after any failure.
        assert_eq!(decision(&call.output(None)), Some("block".into()));
        assert_eq!(decision(&call.output(Some("boom"))), None);
        // A failed save takes it back.
        call.take_back(given);
        assert_eq!(decision(&watch.published().0), None);
        assert_eq!(decision(&call.output(None)), None);
    }

    #[test]
    fn a_failed_call_tells_what_the_turn_would_have_gone_on_for() {
        let watch = Watch::new(Instant::now());
        let mut call = Call::new(Agent::Claude, BEFORE_STOP_EVENT, &watch);
        call.linked = true;
        call.block = Some(Block {
            reason: "go on".into(),
            instead: Some("the check failed".into()),
        });
        call.publish();
        let read = |out: &[u8]| -> Value { serde_json::from_slice(out).unwrap() };
        for out in [watch.published().0, call.output(Some("boom"))] {
            let out = read(&out);
            let notices = out["systemMessage"].as_str().unwrap();
            assert!(notices.starts_with("the check failed\n"), "{notices}");
            assert_eq!(out.get("decision"), None);
        }
        let out = read(&call.output(None));
        assert_eq!(
            out,
            serde_json::json!({"decision": "block", "reason": "go on"})
        );
    }

    #[test]
    fn a_failure_is_told_only_where_a_link_was_found() {
        let watch = Watch::new(Instant::now());
        let mut call = Call::new(Agent::Claude, "SessionStart", &watch);
        assert_eq!(call.output(Some("boom")), b"{}\n");
        call.linked = true;
        let out: Value = serde_json::from_slice(&call.output(Some("a\nb"))).unwrap();
        let notice = "oss-sidecar: the hook failed (a\\nb); run `oss-sidecar doctor`.";
        assert_eq!(out, serde_json::json!({"systemMessage": notice}));
        call.context.push("ready".into());
        let out: Value = serde_json::from_slice(&call.output(None)).unwrap();
        assert_eq!(out["hookSpecificOutput"]["additionalContext"], "ready");
    }
}

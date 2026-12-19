//! `oss-sidecar hook <agent> <event>`: the entry of the global agent hooks,
//! Python's `hook`.
//!
//! The call always exits 0 and writes stdout once, with one JSON object. On
//! an error or at the deadline it writes `{}`, or what the call prepared
//! so far, and, where a link exists, one notice for the user that names
//! `oss-sidecar doctor`. Nothing about a failure reaches the
//! model. The watchdog of [`Watch`] ends the call at its deadline. See
//! "Hooks: one global dispatcher" and "Injected context" in docs/design.md.

mod events;
pub mod repair;
pub mod session;
mod session_start;
mod translations;
mod workspace;

use std::error::Error;
use std::ffi::OsString;
use std::io::{self, Read};
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use crate::NAME;
use crate::agents::{self, Agent};
use crate::base::json::loads_payload;
use crate::base::posix_path;
use crate::base::text::one_line;
use crate::fsx::{self, Component, Dir, FileType, Mode};
use crate::git::Git;
use crate::prelude::REPO_ENV;
use crate::rt::Deadline;
use crate::rt::watch::{self, Watch};
use session::STATE;

/// What starts each notice for the user.
pub const PREFIX: &str = "oss-sidecar: ";
/// The log of failures in the sidecar's `.state/`.
pub const LOG_NAME: &str = "hook-errors.log";
/// What a failure at the deadline says.
const OUT_OF_TIME: &str = "it ran out of time";
/// The largest payload read; a larger one is no agent's.
const MAX_PAYLOAD: u64 = 16 << 20;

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
    /// At Stop, why the turn goes on, for the model: given only once the
    /// session's state is saved, never with a failure.
    block: Option<String>,
    /// From here on, running out of time still returns the context.
    pub prepared: bool,
    watch: &'w Watch,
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
            prepared: false,
            watch,
        }
    }

    /// The output, given the failure that ended the call, if any.
    fn output(&self, failure: Option<&str>) -> Vec<u8> {
        let mut notices = self.notices.clone();
        if let Some(failure) = failure.filter(|_| self.linked) {
            let failure = one_line(failure);
            notices.push(format!(
                "{PREFIX}the hook failed ({failure}); run `{NAME} doctor`."
            ));
        }
        let context = self.prepared.then(|| self.context.join("\n"));
        let block = self.block.as_deref().filter(|_| failure.is_none());
        let out = self
            .agent
            .render(&self.event, context.as_deref(), &notices, block);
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
            prepared: self.prepared,
        };
        self.context.extend(context);
        self.notices.extend(notices);
        self.block = block;
        self.prepared = true;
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
        self.prepared = given.prepared;
        self.publish();
    }
}

/// What a call had before [`Call::give_saved`].
pub(crate) struct Given {
    context: usize,
    notices: usize,
    prepared: bool,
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
    let call = match args {
        [agent, event] => Agent::named(agent).zip(event.to_str()),
        _ => None,
    };
    let Some((agent, event)) = call else {
        Watch::new(started).finish(b"{}\n");
    };
    close_inherited_on_exec();
    let watch = Arc::new(Watch::new(started + budget(event)));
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
        Err(_) => Some("it panicked".to_owned()),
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

/// The time a call for `event` may take. A debug build takes it from
/// `OSS_SIDECAR_HOOK_BUDGET_MS` when that is set, for the tests.
fn budget(event: &str) -> Duration {
    #[cfg(debug_assertions)]
    if let Some(millis) = std::env::var("OSS_SIDECAR_HOOK_BUDGET_MS")
        .ok()
        .and_then(|millis| millis.parse().ok())
    {
        return Duration::from_millis(millis);
    }
    agents::budget(event)
}

/// What Git and the rest of the call run with: this process's environment,
/// without what would choose another repository than the one asked about,
/// and with Git kept from fetching what a partial clone lacks.
fn environment() -> Vec<(OsString, OsString)> {
    let mut env: Vec<_> = std::env::vars_os()
        .filter(|(key, _)| !REPO_ENV.iter().any(|name| key == name))
        .collect();
    env.push(("GIT_NO_LAZY_FETCH".into(), "1".into()));
    env
}

fn dispatch(call: &mut Call, git: &Git, env: &[(OsString, OsString)]) -> Result<()> {
    let payload = read_payload()?;
    if !call.agent.events().contains(&call.event.as_str()) {
        return Ok(());
    }
    let cwd = posix_path::abspath(".")?;
    if call.event == "SessionStart" {
        session_start::run(call, &payload, git, env, &cwd)
    } else {
        events::run(call, &payload, git, env, &cwd)
    }
}

/// The payload on stdin: a JSON object, or nothing at all.
fn read_payload() -> Result<Map<String, Value>> {
    let mut data = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_PAYLOAD + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > MAX_PAYLOAD {
        return Err("the payload is too large".into());
    }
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
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Howard Hinnant's civil_from_days, for days since 1970-01-01.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (hour, minute, second) = (rest / 3_600, rest % 3_600 / 60, rest % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}+00:00")
}

/// Keeps the descriptors this process inherited, beyond the standard
/// three, from the programs it runs, as Python's `close_fds` does.
fn close_inherited_on_exec() {
    let Ok(entries) = std::fs::read_dir("/dev/fd") else {
        return;
    };
    let fds: Vec<i32> = entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|fd| *fd > 2)
        .collect();
    for fd in fds {
        // SAFETY: plain system calls; a descriptor already closed, such as
        // the directory's own, fails harmlessly.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }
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
    fn a_failure_is_told_only_where_a_link_was_found() {
        let watch = Watch::new(Instant::now());
        let mut call = Call::new(Agent::Claude, "SessionStart", &watch);
        call.context.push("ready".into());
        assert_eq!(call.output(Some("boom")), b"{}\n");
        call.linked = true;
        let out: Value = serde_json::from_slice(&call.output(Some("a\nb"))).unwrap();
        let notice = "oss-sidecar: the hook failed (a\\nb); run `oss-sidecar doctor`.";
        assert_eq!(out, serde_json::json!({"systemMessage": notice}));
        call.prepared = true;
        let out: Value = serde_json::from_slice(&call.output(None)).unwrap();
        assert_eq!(out["hookSpecificOutput"]["additionalContext"], "ready");
    }
}

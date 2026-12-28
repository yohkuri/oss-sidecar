//! Child processes with their output captured, bounded by the call's
//! deadline.
//!
//! Under a deadline, or given a timeout, a child starts in a session of its
//! own, away from any terminal, and stopping it reaches its descendants:
//! its process group gets SIGTERM, then SIGKILL after [`GRACE`]. Otherwise
//! it runs as long as it takes. Both pipes are read to their end, which a
//! descendant holding them delays, and only then is the child waited for.
//! Input given is written meanwhile, as the child reads it; one that stops
//! reading gets no more, which needs SIGPIPE ignored, as Rust's runtime
//! leaves it. A server, which answers and stays, is stopped once it has
//! answered ([`Options::until`]).
//!
//! The leader is not reaped before the last signal goes to its group, so
//! that the group's id cannot have passed to another process. That needs
//! SIGCHLD not to be ignored, which `main` sees to.
//!
//! Ctrl-C during a command stops the child too, as [`super::interrupt`]
//! says. SIGTERM comes before SIGKILL, so that Git removes its lock files.
//!
//! Under a [`Watch`], the child starts through it and is registered there,
//! and the watchdog stops it at the deadline. The leader is then reaped only
//! once it is off the register before the deadline, as [`Watch`] says.

use std::ffi::{CString, OsStr, OsString};
use std::fmt;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use super::deadline::{Deadline, Expired};
use super::interrupt;
use super::watch::Watch;

/// The time between SIGTERM and SIGKILL to a child's group.
pub const GRACE: Duration = Duration::from_millis(200);

const READ_SIZE: usize = 64 * 1024;

/// The pauses of a wait for a child to exit.
const FIRST_PAUSE: Duration = Duration::from_millis(1);
const LONGEST_PAUSE: Duration = Duration::from_millis(50);

/// How to run a child, beyond its arguments.
#[derive(Debug, Default, Clone, Copy)]
pub struct Options<'a> {
    /// The directory to start it in, instead of this process's.
    pub cwd: Option<&'a Path>,
    /// Its whole environment, instead of this process's.
    pub env: Option<&'a [(OsString, OsString)]>,
    /// The time it may take, counted once it has started.
    pub timeout: Option<Duration>,
    /// What it reads on its stdin, which is closed at its end. Without it,
    /// its stdin is `/dev/null`.
    pub input: Option<&'a [u8]>,
    /// Whether its stdout so far holds all that is wanted. The child's stdin
    /// stays open until it does, and then the child is stopped, not waited
    /// for, so [`Output::code`] says nothing of it. One whose stdout ends
    /// before that is waited for as any other.
    pub until: Option<fn(&[u8]) -> bool>,
    /// Whether its stdout goes to `/dev/null`, for one that prints a secret,
    /// instead of into [`Output::stdout`].
    pub discard_stdout: bool,
}

/// What a child left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// The exit status, or the negated signal that ended it.
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Why a child left no [`Output`]. Whenever a child had started, it has
/// been stopped, as far as signals reach it.
#[derive(Debug)]
pub enum Error {
    /// The call's deadline passed.
    Expired,
    /// The child took longer than its timeout.
    Timeout,
    /// A signal came, which ends the command once [`interrupt::hold`] does.
    Interrupted,
    /// It could not start.
    NotStarted(io::Error),
    /// Reading its pipes or waiting for it failed once it had started.
    Os(io::Error),
}

impl From<Expired> for Error {
    fn from(_: Expired) -> Error {
        Error::Expired
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Expired => Expired.fmt(f),
            Error::Timeout => f.write_str("the child timed out"),
            Error::Interrupted => f.write_str("interrupted"),
            Error::NotStarted(e) => write!(f, "could not start: {e}"),
            Error::Os(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

/// Runs `argv` with its output captured. The deadline, when it passes
/// first, wins over a timeout or another error.
pub fn run<S: AsRef<OsStr>>(
    deadline: &Deadline,
    argv: &[S],
    options: Options<'_>,
) -> Result<Output, Error> {
    deadline.check()?;
    let _held = interrupt::hold();
    check_interrupt()?;
    let own_session = deadline.is_armed() || options.timeout.is_some() || options.until.is_some();
    let watch = deadline.watch();
    let spawned = match watch {
        Some(watch) => watch.spawn(|pid| spawn(argv, options, true, Some(pid)), Child::id)?,
        None => spawn(argv, options, own_session, None),
    };
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            deadline.check()?;
            return Err(Error::NotStarted(e));
        }
    };
    #[cfg(test)]
    tests::event(tests::Event::Spawned(child.id()));
    // A deadline that passed while the child started ends the first wait.
    let timeout = options.timeout.map(|timeout| Instant::now() + timeout);
    let limit = earliest(deadline.limit(), timeout);
    let finished = communicate(&mut child, options, limit, watch);
    // An expired watch leaves the child to its watchdog.
    if finished
        .as_ref()
        .is_err_and(|e| !matches!(e, Error::Expired))
    {
        stop(&mut child, own_session, watch);
        // The pipes still open close with it, before the last check.
        drop(child);
    }
    deadline.check()?;
    check_interrupt()?;
    finished
}

/// `Interrupted` once a signal is pending.
fn check_interrupt() -> Result<(), Error> {
    if interrupt::pending() {
        return Err(Error::Interrupted);
    }
    Ok(())
}

/// Starts the child, its own session's leader when `own_session`. Given
/// `pid`, the child writes its id there once it leads its session.
fn spawn<S: AsRef<OsStr>>(
    argv: &[S],
    options: Options<'_>,
    own_session: bool,
    pid: Option<RawFd>,
) -> io::Result<Child> {
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]);
    if let Some(env) = options.env {
        command
            .env_clear()
            .envs(env.iter().map(|(name, value)| (name, value)));
    }
    let cwd = options
        .cwd
        .map(|cwd| CString::new(cwd.as_os_str().as_bytes()));
    let cwd = cwd.transpose()?;
    let stdin = match options.input {
        Some(_) => Stdio::piped(),
        None => Stdio::null(),
    };
    let stdout = match options.discard_stdout {
        true => Stdio::null(),
        false => Stdio::piped(),
    };
    command.stdin(stdin).stdout(stdout).stderr(Stdio::piped());
    // The directory is changed here, after the id is written, rather than by
    // std before: a directory that is slow to reach would otherwise keep a
    // started child from the watchdog.
    // SAFETY: setsid, getpid, write and chdir are async-signal-safe, and the
    // closure allocates nothing.
    unsafe {
        command.pre_exec(move || {
            if own_session && libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if let Some(fd) = pid {
                let id = libc::getpid();
                libc::write(fd, (&raw const id).cast(), size_of::<libc::pid_t>());
            }
            if let Some(cwd) = &cwd
                && libc::chdir(cwd.as_ptr()) < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn()
}

/// The child's output and status, once both pipes end and it exits, or once
/// it is stopped for having said all that [`Options::until`] wants;
/// `Timeout` when `limit` comes first.
fn communicate(
    child: &mut Child,
    options: Options<'_>,
    limit: Option<Instant>,
    watch: Option<&Watch>,
) -> Result<Output, Error> {
    let input = options.input.unwrap_or_default();
    let (stdout, stderr, said) = read_all(child, input, options.until, limit)?;
    let code = match said {
        true => stop(child, true, watch).map_or(-libc::SIGKILL, code),
        false => wait(child, limit, watch)?,
    };
    Ok(Output {
        code,
        stdout,
        stderr,
    })
}

/// The earlier of two limits, either of which may be absent.
fn earliest(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        _ => a.or(b),
    }
}

/// The exit status, or the negated signal.
pub(super) fn code(status: ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|signal| -signal))
        .unwrap_or_default()
}

/// Both of the child's pipes to their end, each closed there, with `input`
/// written to its stdin meanwhile, which is closed once all of it is
/// written or the child stops reading it. With `until`, its stdin stays open
/// while its stdout does, and the reading ends early, with true, once `until`
/// holds. `Timeout` when `limit` comes first.
fn read_all(
    child: &mut Child,
    mut input: &[u8],
    until: Option<fn(&[u8]) -> bool>,
    limit: Option<Instant>,
) -> Result<(Vec<u8>, Vec<u8>, bool), Error> {
    let mut stdin = child.stdin.take().filter(|_| !input.is_empty());
    if let Some(pipe) = &stdin {
        // Else a write larger than the room in the pipe would wait for it.
        let flags = rustix::fs::fcntl_getfl(pipe).map_err(|e| Error::Os(e.into()))?;
        rustix::fs::fcntl_setfl(pipe, flags | rustix::fs::OFlags::NONBLOCK)
            .map_err(|e| Error::Os(e.into()))?;
    }
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut buf = vec![0; READ_SIZE];
    while child.stdout.is_some() || child.stderr.is_some() || stdin.is_some() {
        // With nothing left to write it is only held open, and always ready.
        let writing = stdin.as_ref().filter(|_| !input.is_empty());
        // poll ignores the entry of a closed pipe, whose fd is negative.
        let mut fds = [
            pollfd(child.stdout.as_ref().map(AsRawFd::as_raw_fd), libc::POLLIN),
            pollfd(child.stderr.as_ref().map(AsRawFd::as_raw_fd), libc::POLLIN),
            pollfd(writing.map(AsRawFd::as_raw_fd), libc::POLLOUT),
        ];
        poll(&mut fds, limit)?;
        if fds[0].revents != 0 {
            drain(&mut child.stdout, &mut buf, &mut stdout)?;
            if until.is_some_and(|until| until(&stdout)) {
                return Ok((stdout, stderr, true));
            }
        }
        if fds[1].revents != 0 {
            drain(&mut child.stderr, &mut buf, &mut stderr)?;
        }
        if fds[2].revents != 0 {
            feed(&mut stdin, &mut input)?;
        }
        // Once all is written, it is held open only for an answer to come.
        if input.is_empty() && (until.is_none() || child.stdout.is_none()) {
            stdin = None;
        }
    }
    Ok((stdout, stderr, false))
}

/// The entry of `poll` that waits for `events` on `fd`, or none.
pub(super) fn pollfd(fd: Option<i32>, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        fd: fd.unwrap_or(-1),
        events,
        revents: 0,
    }
}

/// Waits until a pipe is ready; `Timeout` once `limit` has passed, and
/// `Interrupted` after a signal.
fn poll(fds: &mut [libc::pollfd], limit: Option<Instant>) -> Result<(), Error> {
    loop {
        check_interrupt()?;
        let mut left = limit.map(|limit| limit.saturating_duration_since(Instant::now()));
        if left == Some(Duration::ZERO) {
            return Err(Error::Timeout);
        }
        // A signal ends the wait, but not one that came just before it.
        if interrupt::taken_over() {
            left = Some(left.map_or(LONGEST_PAUSE, |left| left.min(LONGEST_PAUSE)));
        }
        // Rounded up, so that the wait does not end short of the limit.
        let millis = left.map_or(-1, |left| {
            i32::try_from(left.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX)
        });
        // SAFETY: the array outlives the call, and its length is the one given.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
        if ready < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(Error::Os(e));
        }
        if ready > 0 {
            return Ok(());
        }
    }
}

/// One read from a ready pipe, which is dropped at its end.
fn drain(pipe: &mut Option<impl Read>, buf: &mut [u8], out: &mut Vec<u8>) -> Result<(), Error> {
    let Some(reader) = pipe else {
        return Ok(());
    };
    match reader.read(buf) {
        Ok(0) => *pipe = None,
        Ok(n) => out.extend_from_slice(&buf[..n]),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
        Err(e) => return Err(Error::Os(e)),
    }
    Ok(())
}

/// One write to a ready stdin. A child that stops reading gets no more: the
/// pipe is dropped.
fn feed(pipe: &mut Option<ChildStdin>, input: &mut &[u8]) -> Result<(), Error> {
    let Some(writer) = pipe else {
        return Ok(());
    };
    match writer.write(input) {
        Ok(n) => *input = &input[n..],
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => *pipe = None,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) => {}
        Err(e) => return Err(Error::Os(e)),
    }
    Ok(())
}

/// The child's exit code once it exits, reaped; `Timeout` when `limit`
/// comes first, and `Interrupted` after a signal, which the child may not have
/// got.
fn wait(child: &mut Child, limit: Option<Instant>, watch: Option<&Watch>) -> Result<i32, Error> {
    if limit.is_none() && !interrupt::taken_over() {
        return reap(child, watch);
    }
    let pid = child.id() as libc::pid_t;
    let ended = pause_until(limit, || {
        Ok((exited(pid, false)? || interrupt::pending()).then_some(()))
    });
    match ended.map_err(Error::Os)? {
        // Not reaped, so that its group can still be stopped.
        _ if interrupt::pending() => Err(Error::Interrupted),
        Some(()) => reap(child, watch),
        None => Err(Error::Timeout),
    }
}

/// Waits for the child and reaps it. Under a watch, only once it is off the
/// register before the deadline; `Expired` leaves it to the watchdog.
fn reap(child: &mut Child, watch: Option<&Watch>) -> Result<i32, Error> {
    if let Some(watch) = watch {
        exited(child.id() as libc::pid_t, true).map_err(Error::Os)?;
        if !watch.release(child.id()) {
            return Err(Error::Expired);
        }
    }
    child.wait().map(code).map_err(Error::Os)
}

/// Asks `probe` with growing pauses between, until it gives a value or
/// `limit`, if any, passes. It asks at least once.
pub(crate) fn pause_until<T>(
    limit: Option<Instant>,
    mut probe: impl FnMut() -> io::Result<Option<T>>,
) -> io::Result<Option<T>> {
    let mut pause = FIRST_PAUSE;
    loop {
        if let Some(value) = probe()? {
            return Ok(Some(value));
        }
        let left = limit.map(|limit| limit.saturating_duration_since(Instant::now()));
        if left == Some(Duration::ZERO) {
            return Ok(None);
        }
        std::thread::sleep(left.map_or(pause, |left| pause.min(left)));
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}

/// Stops a child that has not been reaped, and reaps it if it exits in
/// time: SIGTERM, then SIGKILL after the grace, to its group when it is in a
/// session of its own, and else to it alone.
fn stop(child: &mut Child, own_session: bool, watch: Option<&Watch>) -> Option<ExitStatus> {
    #[cfg(test)]
    tests::event(tests::Event::Stopping);
    let pid = child.id() as libc::pid_t;
    let target = if own_session { -pid } else { pid };
    let settled = || exits_by(pid, Some(Instant::now() + GRACE));
    signal(target, libc::SIGTERM);
    let _ = settled();
    // The group may outlive its leader, so SIGKILL goes to it either way.
    signal(target, libc::SIGKILL);
    let status = match settled() {
        Ok(true) if watch.is_none_or(|watch| watch.release(child.id())) => child.wait().ok(),
        _ => None,
    };
    #[cfg(test)]
    tests::event(tests::Event::Stopped(status));
    status
}

/// Sends `signal` to `target`, a child not yet reaped, or its negated id for
/// the group it leads.
pub(super) fn signal(target: libc::pid_t, signal: libc::c_int) {
    // SAFETY: a plain system call.
    unsafe { libc::kill(target, signal) };
}

/// Whether the child `pid` exits before `limit`, if any, without reaping it.
pub(super) fn exits_by(pid: libc::pid_t, limit: Option<Instant>) -> io::Result<bool> {
    let ended = pause_until(limit, || Ok(exited(pid, false)?.then_some(())))?;
    Ok(ended.is_some())
}

/// Whether the child `pid` has exited, seen without reaping it; with
/// `block`, once it has.
pub(super) fn exited(pid: libc::pid_t, block: bool) -> io::Result<bool> {
    let mut options = libc::WEXITED | libc::WNOWAIT;
    if !block {
        options |= libc::WNOHANG;
    }
    loop {
        // SAFETY: an all-zero siginfo_t is valid, and waitid only writes it.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: as above; the pointer is to the local siginfo_t.
        if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, options) } == 0 {
            // Under WNOHANG, a child still running leaves si_pid zero.
            // SAFETY: waitid filled in the fields of a child's state.
            return Ok(unsafe { info.si_pid() } != 0);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::{Cell, RefCell};
    use std::fs;
    use std::rc::Rc;

    use super::*;
    use crate::base::posix_path::join;
    use crate::base::testdir::{TestDir, executable};

    /// The steps of `run` at which a test can act.
    pub(super) enum Event {
        /// The child started; its pid.
        Spawned(u32),
        /// Stopping the child begins.
        Stopping,
        /// It was stopped; its status if it was reaped.
        Stopped(Option<ExitStatus>),
    }

    type Hook = Box<dyn Fn(&Event)>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub(super) fn event(event: Event) {
        HOOK.with_borrow(|hook| {
            if let Some(hook) = hook {
                hook(&event);
            }
        });
    }

    /// Lets the test act at each step of the runs on its thread.
    fn on_event(hook: impl Fn(&Event) + 'static) {
        HOOK.set(Some(Box::new(hook)));
    }

    fn on_spawn(hook: impl Fn(u32) + 'static) {
        on_event(move |event| {
            if let Event::Spawned(pid) = event {
                hook(*pid);
            }
        });
    }

    fn sh<'a>(script: &'a str, args: &[&'a str]) -> Vec<&'a str> {
        ["sh", "-c", script, "sh"]
            .into_iter()
            .chain(args.iter().copied())
            .collect()
    }

    fn armed(budget: Duration) -> Deadline {
        Deadline::after(budget)
    }

    fn timeout(timeout: Duration) -> Options<'static> {
        Options {
            timeout: Some(timeout),
            ..Options::default()
        }
    }

    /// The pid a child wrote to `path`, once it has.
    fn written_pid(path: &str) -> libc::pid_t {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let text = fs::read_to_string(path).unwrap_or_default();
            if let Ok(pid) = text.trim().parse() {
                return pid;
            }
            assert!(Instant::now() < end, "{path}: no pid written");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Whether the process is gone, once its parent had time to reap it.
    fn gone(pid: libc::pid_t) -> bool {
        let end = Instant::now() + Duration::from_secs(2);
        loop {
            // SAFETY: signal 0 only asks whether the process exists.
            if unsafe { libc::kill(pid, 0) } != 0
                && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    const BACKGROUND_CHILD: &str = r#"sleep 30 & echo $! > "$1"; wait"#;

    #[test]
    fn children_are_killed_at_the_deadline() {
        let dir = TestDir::new();
        let pidfile = join(dir.path(), "pid");
        let deadline = armed(Duration::from_millis(500));
        let began = Instant::now();
        let result = run(
            &deadline,
            &sh(BACKGROUND_CHILD, &[&pidfile]),
            Options::default(),
        );
        assert!(matches!(result, Err(Error::Expired)), "{result:?}");
        assert!(began.elapsed() < Duration::from_secs(5));
        assert!(gone(written_pid(&pidfile)));
    }

    #[test]
    fn deadline_inside_popen_still_kills_the_child() {
        // As if the deadline passed before the spawn returned.
        let spawned = Rc::new(Cell::new(None));
        let seen = spawned.clone();
        let deadline = armed(Duration::from_millis(100));
        on_spawn(move |pid| {
            seen.set(Some(pid));
            std::thread::sleep(Duration::from_millis(200));
        });
        let began = Instant::now();
        let result = run(&deadline, &["sleep", "30"], Options::default());
        assert!(matches!(result, Err(Error::Expired)), "{result:?}");
        assert!(began.elapsed() < Duration::from_secs(5));
        // Reaped as well as killed: nothing of the pid is left.
        assert!(gone(spawned.get().expect("spawned") as libc::pid_t));
    }

    #[test]
    fn deadline_during_the_grace_still_sends_sigkill() {
        // The child ignores SIGTERM; the deadline passes while the group
        // that timed out waits out the grace.
        let dir = TestDir::new();
        let pidfile = join(dir.path(), "pid");
        let ready = pidfile.clone();
        let stopping = Rc::new(Cell::new(None));
        let stopped = Rc::new(Cell::new(None));
        let (stopping_seen, stopped_seen) = (stopping.clone(), stopped.clone());
        on_event(move |event| match event {
            Event::Spawned(_) => {
                written_pid(&ready);
            }
            Event::Stopping => stopping_seen.set(Some(Instant::now())),
            Event::Stopped(status) => stopped_seen.set(Some((Instant::now(), *status))),
        });
        let deadline = armed(Duration::from_millis(250));
        let until = deadline.limit().unwrap();
        let script = r#"trap '' TERM; echo $$ > "$1"; sleep 30"#;
        let result = run(
            &deadline,
            &sh(script, &[&pidfile]),
            timeout(Duration::from_millis(100)),
        );
        assert!(matches!(result, Err(Error::Expired)), "{result:?}");
        let stopping = stopping.get().expect("stopped");
        assert!(
            stopping < until,
            "the timeout, not the deadline, began the stop"
        );
        let (stopped, status) = stopped.get().expect("stopped");
        assert!(stopped >= until, "the deadline passed during the grace");
        assert_eq!(
            status.and_then(|status| status.signal()),
            Some(libc::SIGKILL)
        );
    }

    #[test]
    fn the_group_gets_sigterm_before_sigkill() {
        let dir = TestDir::new();
        let pidfile = join(dir.path(), "pid");
        let termfile = join(dir.path(), "term");
        let ready = pidfile.clone();
        on_spawn(move |_| {
            written_pid(&ready);
        });
        let script = r#"trap 'echo term > "$2"; exit 0' TERM; echo $$ > "$1"; sleep 30 & wait"#;
        let argv = sh(script, &[&pidfile, &termfile]);
        let result = run(
            &Deadline::unarmed(),
            &argv,
            timeout(Duration::from_millis(100)),
        );
        assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
        assert_eq!(fs::read_to_string(&termfile).unwrap(), "term\n");
    }

    #[test]
    fn unarmed_run_just_runs() {
        let deadline = Deadline::unarmed();
        let output = run(&deadline, &sh("echo hi", &[]), Options::default()).unwrap();
        assert_eq!(output.stdout, b"hi\n");
        assert_eq!(deadline.remaining(), None);
    }

    #[test]
    fn an_unarmed_timeout_kills_the_whole_group() {
        let dir = TestDir::new();
        let pidfile = join(dir.path(), "pid");
        let result = run(
            &Deadline::unarmed(),
            &sh(BACKGROUND_CHILD, &[&pidfile]),
            timeout(Duration::from_millis(500)),
        );
        assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
        assert!(gone(written_pid(&pidfile)));
        let output = run(
            &Deadline::unarmed(),
            &sh("echo hi", &[]),
            timeout(Duration::from_secs(5)),
        )
        .unwrap();
        assert_eq!(output.stdout, b"hi\n");
    }

    #[test]
    fn a_timeout_before_the_deadline_is_a_timeout() {
        let result = run(
            &armed(Duration::from_secs(60)),
            &["sleep", "30"],
            timeout(Duration::from_millis(100)),
        );
        assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
    }

    #[test]
    fn a_passed_deadline_starts_nothing() {
        let started = Rc::new(Cell::new(false));
        let seen = started.clone();
        on_spawn(move |_| seen.set(true));
        let result = run(&Deadline::passed(), &["true"], Options::default());
        assert!(matches!(result, Err(Error::Expired)), "{result:?}");
        assert!(!started.get());
    }

    #[test]
    fn the_status_and_both_outputs_are_kept_apart() {
        let unarmed = Deadline::unarmed();
        let output = run(
            &unarmed,
            &sh("echo out; echo err >&2; exit 3", &[]),
            Options::default(),
        );
        assert_eq!(
            output.unwrap(),
            Output {
                code: 3,
                stdout: b"out\n".to_vec(),
                stderr: b"err\n".to_vec(),
            }
        );
        let exit_128 = run(&unarmed, &sh("exit 128", &[]), Options::default()).unwrap();
        assert_eq!(exit_128.code, 128);
        let killed = run(&unarmed, &sh("kill -KILL $$", &[]), Options::default()).unwrap();
        assert_eq!(killed.code, -libc::SIGKILL);
    }

    #[test]
    fn a_missing_program_does_not_start() {
        for deadline in [Deadline::unarmed(), armed(Duration::from_secs(60))] {
            let result = run(
                &deadline,
                &["/nonexistent/oss-sidecar-test"],
                Options::default(),
            );
            assert!(
                matches!(&result, Err(Error::NotStarted(e)) if e.kind() == io::ErrorKind::NotFound),
                "{result:?}"
            );
        }
    }

    #[test]
    fn the_directory_and_environment_are_the_ones_given() {
        // The program is only on the PATH given, not on this process's.
        let dir = TestDir::new();
        let bin = join(dir.path(), "bin");
        fs::create_dir(&bin).unwrap();
        let probe = join(&bin, "oss-sidecar-test-probe");
        let script = "#!/bin/sh\npwd -P\necho \"$ONLY:${HOME-unset}\"\n";
        executable(&probe, script, 0o755);
        let env = [
            (OsString::from("ONLY"), OsString::from("1")),
            (OsString::from("PATH"), OsString::from(&bin)),
        ];
        let options = Options {
            cwd: Some(Path::new(dir.path())),
            env: Some(&env),
            ..Options::default()
        };
        let argv = ["oss-sidecar-test-probe"];
        let output = run(&Deadline::unarmed(), &argv, options).unwrap();
        let real = fs::canonicalize(dir.path()).unwrap();
        let want = format!("{}\n1:unset\n", real.display());
        assert_eq!(String::from_utf8(output.stdout).unwrap(), want);
        let inherited = run(&Deadline::unarmed(), &argv, Options::default());
        assert!(
            matches!(inherited, Err(Error::NotStarted(_))),
            "{inherited:?}"
        );
    }

    #[test]
    fn a_discarded_stdout_is_not_kept() {
        let options = Options {
            discard_stdout: true,
            ..Options::default()
        };
        let script = sh("echo secret; echo why >&2; exit 3", &[]);
        let output = run(&Deadline::unarmed(), &script, options).unwrap();
        assert_eq!((output.code, output.stdout), (3, vec![]));
        assert_eq!(output.stderr, b"why\n");
    }

    #[test]
    fn a_nul_byte_starts_nothing() {
        let spawned = Rc::new(Cell::new(false));
        let seen = spawned.clone();
        on_spawn(move |_| seen.set(true));
        let bad_env = [(OsString::from("A"), OsString::from("b\0c"))];
        let cases = [
            (vec!["a\0b"], None),
            (sh("true", &["a\0b"]), None),
            (sh("true", &[]), Some(&bad_env[..])),
        ];
        for (argv, env) in cases {
            let options = Options {
                env,
                ..Options::default()
            };
            let result = run(&Deadline::unarmed(), &argv, options);
            assert!(
                matches!(&result, Err(Error::NotStarted(e)) if e.kind() == io::ErrorKind::InvalidInput),
                "{argv:?}: {result:?}"
            );
        }
        assert!(!spawned.get());
    }

    #[test]
    fn a_session_of_its_own_only_with_a_deadline_or_a_timeout() {
        let leads = Rc::new(Cell::new(None));
        let seen = leads.clone();
        on_spawn(move |pid| {
            let pid = pid as libc::pid_t;
            // SAFETY: plain queries about a child that has not been reaped.
            seen.set(Some(unsafe {
                libc::getsid(pid) == pid && libc::getpgid(pid) == pid
            }));
        });
        let argv = ["sleep", "0.1"];
        let cases = [
            (Deadline::unarmed(), Options::default(), false),
            (Deadline::unarmed(), timeout(Duration::from_secs(5)), true),
            (armed(Duration::from_secs(60)), Options::default(), true),
        ];
        for (deadline, options, want) in cases {
            leads.set(None);
            run(&deadline, &argv, options).unwrap();
            assert_eq!(leads.get(), Some(want), "{deadline:?} {options:?}");
        }
    }

    #[test]
    fn output_lasts_until_every_holder_of_the_pipes_closes_them() {
        let began = Instant::now();
        let script = "(sleep 0.3; echo late) & echo early";
        let output = run(&Deadline::unarmed(), &sh(script, &[]), Options::default()).unwrap();
        assert_eq!(output.stdout, b"early\nlate\n");
        assert!(began.elapsed() >= Duration::from_millis(300));
    }

    #[test]
    fn a_child_that_outlives_its_pipes_still_times_out() {
        let began = Instant::now();
        let script = "exec >&- 2>&-; exec sleep 30";
        let result = run(
            &Deadline::unarmed(),
            &sh(script, &[]),
            timeout(Duration::from_millis(200)),
        );
        assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn both_pipes_are_read_past_their_capacity() {
        // stderr first, so that reading stdout alone to its end would stall.
        let script = "head -c 200000 /dev/zero >&2; head -c 300000 /dev/zero";
        let result = run(
            &Deadline::unarmed(),
            &sh(script, &[]),
            timeout(Duration::from_secs(10)),
        );
        let output = result.unwrap();
        assert_eq!(
            (output.stdout.len(), output.stderr.len()),
            (300_000, 200_000)
        );
    }

    fn input(input: &[u8]) -> Options<'_> {
        Options {
            input: Some(input),
            ..timeout(Duration::from_secs(10))
        }
    }

    #[test]
    fn input_is_written_while_the_output_is_read() {
        // More than the pipes hold each way, so that writing it all before
        // reading would stall.
        let data: Vec<u8> = (0..1_000_000u32).map(|i| i as u8).collect();
        let output = run(&Deadline::unarmed(), &["cat"], input(&data)).unwrap();
        assert_eq!((output.code, output.stdout == data), (0, true));
        let output = run(&Deadline::unarmed(), &["cat"], input(b"")).unwrap();
        assert_eq!(output.stdout, b"");
        // Without input, stdin is at its end from the start.
        let output = run(
            &Deadline::unarmed(),
            &["cat"],
            timeout(Duration::from_secs(10)),
        );
        assert_eq!(output.unwrap().stdout, b"");
    }

    #[test]
    fn a_child_that_stops_reading_gets_no_more() {
        let data = vec![b'x'; 1_000_000];
        let script = "head -c 1 >/dev/null; echo done";
        let output = run(&Deadline::unarmed(), &sh(script, &[]), input(&data)).unwrap();
        assert_eq!((output.code, output.stdout), (0, b"done\n".to_vec()));
    }

    #[test]
    fn input_goes_on_after_the_output_ends() {
        let dir = TestDir::new();
        let file = dir.at("read");
        let data = vec![b'x'; 1_000_000];
        let script = r#"exec >&- 2>&-; cat > "$1""#;
        // Nor does waiting for an answer that can no longer come end it.
        let never: fn(&[u8]) -> bool = |_| false;
        for until in [None, Some(never)] {
            let options = Options {
                until,
                ..input(&data)
            };
            let output = run(&Deadline::unarmed(), &sh(script, &[&file]), options).unwrap();
            assert_eq!(output.code, 0);
            assert_eq!(fs::read(&file).unwrap().len(), data.len());
        }
    }

    #[test]
    fn a_child_that_reads_nothing_still_times_out() {
        let data = vec![b'x'; 1_000_000];
        let began = Instant::now();
        let options = Options {
            input: Some(&data),
            ..timeout(Duration::from_millis(200))
        };
        let result = run(&Deadline::unarmed(), &sh("sleep 30", &[]), options);
        assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    /// What `script` leaves, asked `question` until it prints `answer`.
    fn answer(script: &str, args: &[&str], limit: Duration) -> Result<Output, Error> {
        let options = Options {
            input: Some(b"question\n"),
            until: Some(|stdout| stdout.ends_with(b"answer\n")),
            ..timeout(limit)
        };
        run(&Deadline::unarmed(), &sh(script, args), options)
    }

    const LONG: Duration = Duration::from_secs(10);

    #[test]
    fn stdin_stays_open_until_the_answer() {
        let dir = TestDir::new();
        // A shell gives what it runs in the background no stdin of its own.
        let script = r#"exec 3<&0
            { cat <&3 >/dev/null; echo > "$1"; } &
            sleep 0.3
            [ -e "$1" ] && exit 1
            echo answer"#;
        let output = answer(script, &[&dir.at("closed")], LONG).unwrap();
        assert_eq!(output.stdout, b"answer\n");
    }

    #[test]
    fn an_answer_is_kept_when_the_child_does_not_end() {
        let dir = TestDir::new();
        let pidfile = dir.at("pid");
        let script = r#"trap '' TERM; sleep 30 & echo $! > "$1"; read -r _; echo answer; wait"#;
        let output = answer(script, &[&pidfile], LONG).unwrap();
        assert_eq!(output.stdout, b"answer\n");
        assert!(gone(written_pid(&pidfile)));
    }

    #[test]
    fn a_child_that_ends_without_the_answer_is_not_waited_out() {
        for script in [
            "read -r _; echo why >&2; exit 3",
            // It reads to the end of its stdin, but can say nothing more.
            "exec >&-; cat >/dev/null; echo why >&2; exit 3",
        ] {
            let output = answer(script, &[], LONG).unwrap();
            assert_eq!((output.code, &output.stderr[..]), (3, &b"why\n"[..]));
        }
    }

    #[test]
    fn a_child_that_never_answers_times_out() {
        let script = "echo no; cat >/dev/null";
        let result = answer(script, &[], Duration::from_millis(300));
        assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
    }
}

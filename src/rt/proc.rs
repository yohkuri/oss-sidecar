//! Child processes with their output captured, bounded by the call's
//! deadline, from Python's `deadline.run` and `kill_group`.
//!
//! Under a deadline, or given a timeout, a child starts in a session of its
//! own, away from any terminal, and stopping it reaches its descendants:
//! its process group gets SIGTERM, then SIGKILL after [`GRACE`]. Otherwise
//! it runs as long as it takes, as with Python's `subprocess.run`. Both
//! pipes are read to their end, which a descendant holding them delays, and
//! only then is the child waited for, as Python's `communicate` does. Input
//! given is written meanwhile, as the child reads it; one that stops
//! reading gets no more, which needs SIGPIPE ignored, as Rust's runtime
//! leaves it. A server, which answers and stays, is stopped once it has
//! answered ([`Options::until`]).
//!
//! Unlike Python, the leader is not reaped before the last signal goes to
//! its group, so that the group's id cannot have passed to another process.
//! That needs the children to be this process's to reap: with SIGCHLD
//! ignored the system reaps them, and a child found gone that way gets no
//! signal and its run is [`Error::Lost`], since how it ended is unknown.
//! Python counts it as exited with 0.
//!
//! The program is looked up as Python's `subprocess` does, not as the C
//! library's `execvp`. A name with a slash is the only candidate; any other
//! is tried in each directory of the PATH of the environment given, or of
//! this process's, and of `/bin:/usr/bin` when there is no PATH. The child
//! execs the candidates in turn, passing over one that is no program
//! (ENOEXEC), which `execvp` would run with `/bin/sh`. When none starts,
//! the error is the first that is neither ENOENT nor ENOTDIR, else the
//! last. The child does that itself, after the fork, so every child is
//! forked rather than spawned with `posix_spawn`.
//!
//! Ctrl-C during a command stops the child too, as [`super::interrupt`]
//! says. One that shares the terminal's session has had its own SIGINT, and
//! gets SIGTERM before SIGKILL as well, so that Git removes its lock files.
//!
//! Under a [`Watch`], the child starts through it and is registered there,
//! and the watchdog stops it at the deadline. The leader is then reaped only
//! once it is off the register before the deadline, as [`Watch`] says.

use std::collections::BTreeMap;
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

/// The pauses of a wait for a child to exit, as Python's `Popen.wait`.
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

/// What a child left: Python's `CompletedProcess`.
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
    /// The child took longer than its timeout: Python's `TimeoutExpired`.
    Timeout,
    /// A SIGINT came, which ends the command once [`interrupt::hold`] does.
    Interrupted,
    /// It could not start.
    NotStarted(io::Error),
    /// Reading its pipes or waiting for it failed once it had started.
    Os(io::Error),
    /// It was reaped elsewhere, as happens with SIGCHLD ignored, so how it
    /// ended is unknown. It gets no signal: its id may name another
    /// process by now.
    Lost,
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
            Error::Lost => f.write_str("the child was reaped elsewhere; how it ended is unknown"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::NotStarted(e) | Error::Os(e) => Some(e),
            _ => None,
        }
    }
}

/// Runs `argv` with its output captured. The deadline, when
/// it passes first, wins over a timeout or another error, as it does in
/// Python, where it raises over them.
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
        .is_err_and(|e| !matches!(e, Error::Lost | Error::Expired))
    {
        stop(&mut child, own_session, watch);
        // The pipes still open close with it, before the last check.
        drop(child);
    }
    deadline.check()?;
    check_interrupt()?;
    finished
}

/// `Interrupted` once a SIGINT is pending.
fn check_interrupt() -> Result<(), Error> {
    if interrupt::pending() {
        return Err(Error::Interrupted);
    }
    Ok(())
}

/// The PATH of a child whose environment has none: Python's `os.defpath`.
const DEFAULT_PATH: &[u8] = b"/bin:/usr/bin";

/// Starts the child, its own session's leader when `own_session`. Given
/// `pid`, the child writes its id there once it leads its session.
fn spawn<S: AsRef<OsStr>>(
    argv: &[S],
    options: Options<'_>,
    own_session: bool,
    pid: Option<RawFd>,
) -> io::Result<Child> {
    let Some((program, args)) = argv.split_first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no program to run",
        ));
    };
    let exec = Exec::new(program, args, options.env)?;
    let cwd = options
        .cwd
        .map(|cwd| c_string(cwd.as_os_str().as_bytes().to_vec()));
    let cwd = cwd.transpose()?;
    // Only std's checks and set-up read the command: the closure below
    // execs the program with the arguments `exec` holds.
    let mut command = Command::new(program);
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
    // SAFETY: std calls the closure after the fork, once it has set up the
    // pipes, and before its own execvp, which is never reached. setsid,
    // getpid, write, chdir and the exec calls are async-signal-safe, and the
    // closure allocates nothing: everything it reads was built above.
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
            Err(exec.run())
        });
    }
    command.spawn()
}

/// What the child execs, built before the fork so that the child only
/// reads it.
struct Exec {
    /// Python's `executable_list`.
    candidates: Vec<CString>,
    argv: CStrings,
    /// None to keep this process's environment, as Python's `execv`.
    envp: Option<CStrings>,
}

impl Exec {
    fn new<S: AsRef<OsStr>>(
        program: &S,
        args: &[S],
        env: Option<&[(OsString, OsString)]>,
    ) -> io::Result<Exec> {
        let program = program.as_ref().as_bytes();
        // A name given twice keeps its last value, so that the PATH searched
        // is the one the child gets.
        let env = env.map(|env| {
            let mut merged: BTreeMap<&OsStr, &OsStr> = BTreeMap::new();
            for (name, value) in env {
                merged.insert(name, value);
            }
            merged
        });
        let path = match &env {
            Some(env) => env
                .get(OsStr::new("PATH"))
                .map(|path| path.as_bytes().to_vec()),
            None => std::env::var_os("PATH").map(|path| path.as_bytes().to_vec()),
        };
        let envp = env.map(|env| {
            CStrings::new(
                env.into_iter()
                    .map(|(name, value)| [name.as_bytes(), b"=", value.as_bytes()].concat()),
            )
        });
        let args = args.iter().map(|arg| arg.as_ref().as_bytes().to_vec());
        Ok(Exec {
            candidates: candidates(program, path.as_deref())?,
            argv: CStrings::new(std::iter::once(program.to_vec()).chain(args))?,
            envp: envp.transpose()?,
        })
    }

    /// Execs each candidate in turn, as Python's `_posixsubprocess` does,
    /// and returns only when none started, with the error it reports.
    fn run(&self) -> io::Error {
        let mut first = None;
        let mut last = libc::ENOENT;
        for candidate in &self.candidates {
            // SAFETY: each array is null-terminated and outlives the call.
            unsafe {
                match &self.envp {
                    Some(envp) => {
                        libc::execve(candidate.as_ptr(), self.argv.as_ptr(), envp.as_ptr())
                    }
                    None => libc::execv(candidate.as_ptr(), self.argv.as_ptr()),
                };
            }
            last = io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EINVAL);
            if first.is_none() && last != libc::ENOENT && last != libc::ENOTDIR {
                first = Some(last);
            }
        }
        io::Error::from_raw_os_error(first.unwrap_or(last))
    }
}

/// Python's `executable_list`: the name alone when it has a slash, else the
/// name joined, as `posixpath.join` does, to each directory of `path`, or
/// of [`DEFAULT_PATH`] when there is none.
fn candidates(name: &[u8], path: Option<&[u8]>) -> io::Result<Vec<CString>> {
    if name.contains(&b'/') {
        return Ok(vec![c_string(name.to_vec())?]);
    }
    path.unwrap_or(DEFAULT_PATH)
        .split(|&byte| byte == b':')
        .map(|dir| {
            let mut candidate = dir.to_vec();
            if !dir.is_empty() && !dir.ends_with(b"/") {
                candidate.push(b'/');
            }
            candidate.extend_from_slice(name);
            c_string(candidate)
        })
        .collect()
}

fn c_string(bytes: Vec<u8>) -> io::Result<CString> {
    CString::new(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "nul byte found in provided data",
        )
    })
}

/// C strings and the null-terminated array of pointers to them, as execve
/// takes them.
struct CStrings {
    /// Kept for the pointers, which point into their buffers.
    _strings: Vec<CString>,
    pointers: Vec<*const libc::c_char>,
}

// SAFETY: the pointers point into the heap buffers of the strings, which
// this owns and never changes; moving it moves the vectors' handles, not
// the buffers, so they stay valid, and nothing writes through them.
unsafe impl Send for CStrings {}
// SAFETY: as above; the type has no method that changes it.
unsafe impl Sync for CStrings {}

impl CStrings {
    fn new(items: impl IntoIterator<Item = Vec<u8>>) -> io::Result<CStrings> {
        let strings: Vec<CString> = items.into_iter().map(c_string).collect::<io::Result<_>>()?;
        let pointers = strings
            .iter()
            .map(|string| string.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();
        Ok(CStrings {
            _strings: strings,
            pointers,
        })
    }

    fn as_ptr(&self) -> *const *const libc::c_char {
        self.pointers.as_ptr()
    }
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

/// Python's `returncode`.
fn code(status: ExitStatus) -> i32 {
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
/// `Interrupted` after a SIGINT. A wait that returns late, with the pipes at
/// their end, is caught by [`wait`].
fn poll(fds: &mut [libc::pollfd], limit: Option<Instant>) -> Result<(), Error> {
    loop {
        check_interrupt()?;
        let mut left = limit.map(|limit| limit.saturating_duration_since(Instant::now()));
        if left == Some(Duration::ZERO) {
            return Err(Error::Timeout);
        }
        // A SIGINT ends the wait, but not one that came just before it.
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
        #[cfg(test)]
        tests::event(tests::Event::Polled);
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

/// One write to a ready stdin. A child that stops reading gets no more, as
/// Python's `communicate` gives it: the pipe is dropped.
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
/// comes first, as Python's `communicate` checks its timeout after each
/// wait, and `Interrupted` after a SIGINT. Without a limit a SIGINT does not
/// end the wait: from a terminal, the child had it too. A leader found
/// exited only after the limit is left to [`stop`], which can still reach
/// the descendants it may have left.
fn wait(child: &mut Child, limit: Option<Instant>, watch: Option<&Watch>) -> Result<i32, Error> {
    let Some(limit) = limit else {
        return reap(child, watch);
    };
    let pid = child.id() as libc::pid_t;
    let state = pause_until(limit, || {
        let state = leader(pid, false)?;
        Ok(Some(state).filter(|state| *state != Leader::Running || interrupt::pending()))
    });
    match state.map_err(Error::Os)? {
        Some(Leader::Gone) => Err(lost(child, watch)),
        // Not reaped, so that its group can still be stopped.
        _ if interrupt::pending() => Err(Error::Interrupted),
        Some(Leader::Exited) if Instant::now() < limit => reap(child, watch),
        _ => Err(Error::Timeout),
    }
}

/// Waits for the child and reaps it; `Lost` when it was reaped already.
/// Under a watch, only once it is off the register before the deadline;
/// `Expired` leaves it to the watchdog.
fn reap(child: &mut Child, watch: Option<&Watch>) -> Result<i32, Error> {
    if let Some(watch) = watch {
        let pid = child.id() as libc::pid_t;
        if leader(pid, true).map_err(Error::Os)? == Leader::Gone {
            return Err(lost(child, Some(watch)));
        }
        if !watch.release(child.id()) {
            return Err(Error::Expired);
        }
    }
    match child.wait() {
        Ok(status) => Ok(code(status)),
        Err(e) if e.raw_os_error() == Some(libc::ECHILD) => Err(Error::Lost),
        Err(e) => Err(Error::Os(e)),
    }
}

/// A child reaped elsewhere, whose id may name another process by now, so
/// it leaves the register.
fn lost(child: &Child, watch: Option<&Watch>) -> Error {
    if let Some(watch) = watch {
        watch.release(child.id());
    }
    Error::Lost
}

/// Asks `probe` with growing pauses between, until it gives a value or
/// `limit` passes. It asks at least once.
pub(crate) fn pause_until<T>(
    limit: Instant,
    mut probe: impl FnMut() -> io::Result<Option<T>>,
) -> io::Result<Option<T>> {
    let mut pause = FIRST_PAUSE;
    loop {
        if let Some(value) = probe()? {
            return Ok(Some(value));
        }
        let left = limit.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        std::thread::sleep(pause.min(left));
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}

/// The first state seen that is not running; `None` when the child still
/// runs once `limit` has passed. A state seen after a late pause may come
/// past the limit, which is why [`wait`] checks the time again.
fn settled(pid: libc::pid_t, limit: Instant) -> io::Result<Option<Leader>> {
    pause_until(limit, || {
        Ok(Some(leader(pid, false)?).filter(|state| *state != Leader::Running))
    })
}

/// Stops a child that has not been reaped, and reaps it if it exits in
/// time. One in a session of its own is stopped with its group, as Python's
/// `kill_group`; one that is not, alone, as `subprocess.run` does.
fn stop(child: &mut Child, own_session: bool, watch: Option<&Watch>) -> Option<ExitStatus> {
    #[cfg(test)]
    tests::event(tests::Event::Stopping);
    let unreaped = matches!(
        leader(child.id() as libc::pid_t, false),
        Ok(Leader::Running | Leader::Exited)
    );
    // Reaped elsewhere, its id may name another process by now.
    let status = if !unreaped {
        lost(child, watch);
        None
    } else if own_session {
        stop_group(child, watch)
    } else {
        if interrupt::pending() {
            let pid = child.id() as libc::pid_t;
            // SAFETY: a plain system call on a child not yet reaped.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let _ = settled(pid, Instant::now() + GRACE);
        }
        #[cfg(test)]
        tests::event(tests::Event::Signal(libc::SIGKILL));
        let _ = child.kill();
        child.wait().ok()
    };
    #[cfg(test)]
    tests::event(tests::Event::Stopped(status));
    status
}

/// SIGTERM to the group of a child not yet reaped, SIGKILL after the
/// grace, and the leader's status if it exits in time. Nothing more is sent
/// once the leader is gone without being reaped here, as its id may name
/// another process by then.
fn stop_group(child: &mut Child, watch: Option<&Watch>) -> Option<ExitStatus> {
    let group = child.id() as libc::pid_t;
    signal_group(group, libc::SIGTERM);
    if let Ok(Some(Leader::Gone)) = settled(group, Instant::now() + GRACE) {
        lost(child, watch);
        return None;
    }
    // The group may outlive its leader, so SIGKILL goes to the group either way.
    signal_group(group, libc::SIGKILL);
    match settled(group, Instant::now() + GRACE) {
        Ok(Some(Leader::Exited)) => {}
        Ok(Some(Leader::Gone)) => {
            lost(child, watch);
            return None;
        }
        _ => return None,
    }
    if watch.is_some_and(|watch| !watch.release(child.id())) {
        return None;
    }
    child.wait().ok()
}

/// Sends `signal` to the group of a leader not yet reaped, so that the
/// group's id is still the child's.
pub(super) fn signal_group(group: libc::pid_t, signal: libc::c_int) {
    #[cfg(test)]
    tests::event(tests::Event::Signal(signal));
    // SAFETY: a plain system call.
    unsafe { libc::killpg(group, signal) };
}

/// Where a child stands, seen without reaping it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Leader {
    Running,
    /// Exited, and left for this process to reap.
    Exited,
    /// No child of this process any more: the system reaped it, as it does
    /// with SIGCHLD ignored.
    Gone,
}

/// Where the child `pid` stands; with `block`, once it is no longer
/// running.
pub(super) fn leader(pid: libc::pid_t, block: bool) -> io::Result<Leader> {
    loop {
        // SAFETY: an all-zero siginfo_t is valid, and waitid only writes it.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let mut options = libc::WEXITED | libc::WNOWAIT;
        if !block {
            options |= libc::WNOHANG;
        }
        // SAFETY: as above; the pointer is to the local siginfo_t.
        if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, options) } == 0 {
            // Under WNOHANG, a child still running leaves si_pid zero.
            // SAFETY: waitid filled in the fields of a child's state.
            let exited = unsafe { info.si_pid() } != 0;
            return Ok(if exited {
                Leader::Exited
            } else {
                Leader::Running
            });
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::EINTR) => {}
            Some(libc::ECHILD) => return Ok(Leader::Gone),
            _ => return Err(e),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::{Cell, RefCell};
    use std::fs;
    use std::os::unix::ffi::OsStringExt;
    use std::rc::Rc;

    use super::*;
    use crate::base::posix_path::join;
    use crate::base::testdir::{TestDir, executable};

    /// The steps of `run` at which a test can act.
    pub(super) enum Event {
        /// The child started; its pid.
        Spawned(u32),
        /// A wait for the pipes ended.
        Polled,
        /// Stopping the child begins.
        Stopping,
        /// A signal goes to the child's group.
        Signal(libc::c_int),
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

    /// Reaps the child `pid` behind the back of std's handle, as the system
    /// does with SIGCHLD ignored.
    fn reap(pid: u32) {
        let pid = pid as libc::pid_t;
        // SAFETY: a plain system call on a child of this process.
        assert_eq!(unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) }, pid);
    }

    /// Makes every child that a run on this thread starts reaped elsewhere.
    pub(crate) fn reap_on_spawn() {
        on_spawn(reap);
    }

    fn sh<'a>(script: &'a str, args: &[&'a str]) -> Vec<&'a str> {
        ["sh", "-c", script, "sh"]
            .into_iter()
            .chain(args.iter().copied())
            .collect()
    }

    fn armed(budget: Duration) -> Deadline {
        Deadline::armed_now(budget)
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
            Event::Polled | Event::Signal(_) => {}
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
    fn a_wait_that_ends_past_the_timeout_is_a_timeout() {
        // The pipes end and the child exits in time, but the wait returns
        // late, as when this process was not scheduled.
        let slept = Rc::new(Cell::new(false));
        let late = slept.clone();
        on_event(move |event| {
            if matches!(event, Event::Polled) && !late.replace(true) {
                std::thread::sleep(Duration::from_millis(300));
            }
        });
        let result = run(
            &Deadline::unarmed(),
            &["true"],
            timeout(Duration::from_millis(100)),
        );
        assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
        assert!(slept.get());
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
        let empty: [&str; 0] = [];
        let result = run(&Deadline::unarmed(), &empty, Options::default());
        assert!(matches!(result, Err(Error::NotStarted(_))), "{result:?}");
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

    /// `dir/prog`, of `body` with `mode`.
    fn program(dir: &str, body: &str, mode: u32) {
        fs::create_dir_all(dir).unwrap();
        executable(&join(dir, "prog"), body, mode);
    }

    /// What `argv` printed, or the error number of its failure to start.
    fn started(argv: &[&str], path: &OsStr, cwd: Option<&str>) -> Result<String, i32> {
        let env = [(OsString::from("PATH"), path.to_owned())];
        let options = Options {
            cwd: cwd.map(Path::new),
            env: Some(&env),
            ..Options::default()
        };
        match run(&Deadline::unarmed(), argv, options) {
            Ok(output) => Ok(String::from_utf8(output.stdout).unwrap()),
            Err(Error::NotStarted(e)) => Err(e.raw_os_error().expect("an OS error")),
            Err(e) => panic!("{e:?}"),
        }
    }

    #[test]
    fn the_program_is_looked_up_as_python_does() {
        // Python 3.14's subprocess.run gives these, measured.
        let dir = TestDir::new();
        let at = |name: &str| join(dir.path(), name);
        let (noexec, good, noperm, file, missing) = (
            at("noexec"),
            at("good"),
            at("noperm"),
            at("file"),
            at("missing"),
        );
        program(&noexec, "echo wrong\n", 0o755);
        program(&good, "#!/bin/sh\necho right\n", 0o755);
        program(&noperm, "#!/bin/sh\necho noperm\n", 0o644);
        fs::write(&file, "").unwrap();
        let right = Ok("right\n".to_owned());
        let cases = [
            (format!("{noexec}:{good}"), right.clone()),
            (noexec.clone(), Err(libc::ENOEXEC)),
            (format!("{noperm}:{noexec}"), Err(libc::EACCES)),
            (format!("{noexec}:{noperm}"), Err(libc::ENOEXEC)),
            (format!("{missing}:{noexec}"), Err(libc::ENOEXEC)),
            (missing.clone(), Err(libc::ENOENT)),
            (file.clone(), Err(libc::ENOTDIR)),
            (format!("{missing}:{file}"), Err(libc::ENOTDIR)),
            (format!("{file}:{missing}"), Err(libc::ENOENT)),
        ];
        for (path, want) in cases {
            assert_eq!(started(&["prog"], path.as_ref(), None), want, "{path}");
        }
        // An empty directory is the child's working directory.
        assert_eq!(started(&["prog"], "".as_ref(), Some(&good)), right);
        // A name with a slash is not looked up.
        let named = join(&noexec, "prog");
        assert_eq!(started(&[&named], good.as_ref(), None), Err(libc::ENOEXEC));
        // A directory that is not UTF-8 is passed over like any other.
        let mut path = OsString::from_vec(b"\xff:".to_vec());
        path.push(&good);
        assert_eq!(started(&["prog"], &path, None), right);
    }

    #[test]
    fn the_candidates_are_pythons_executable_list() {
        let list = |name: &str, path: Option<&str>| {
            candidates(name.as_bytes(), path.map(str::as_bytes))
                .unwrap()
                .into_iter()
                .map(|candidate| candidate.into_string().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(list("git", None), ["/bin/git", "/usr/bin/git"]);
        assert_eq!(list("git", Some("")), ["git"]);
        assert_eq!(
            list("git", Some("a/:b::/")),
            ["a/git", "b/git", "git", "/git"]
        );
        assert_eq!(list("./git", Some("/bin")), ["./git"]);
        assert_eq!(list("/usr/bin/git", None), ["/usr/bin/git"]);
        // Bytes that are no UTF-8 are kept as they are.
        let bytes = candidates(b"prog", Some(b"\xff:/good")).unwrap();
        let bytes: Vec<_> = bytes.iter().map(|c| c.as_bytes()).collect();
        assert_eq!(bytes, [&b"\xff/prog"[..], b"/good/prog"]);
    }

    #[test]
    fn with_no_environment_given_this_processs_path_is_searched() {
        let path = std::env::var_os("PATH");
        let exec = Exec::new(&"git", &[], None).unwrap();
        let want = candidates(b"git", path.as_deref().map(OsStrExt::as_bytes));
        assert_eq!(exec.candidates, want.unwrap());
        assert!(exec.envp.is_none());
    }

    #[test]
    fn with_no_path_the_default_one_is_searched() {
        let exec = Exec::new(&"true", &[], Some(&[])).unwrap();
        let got: Vec<_> = exec.candidates.iter().map(|c| c.to_bytes()).collect();
        assert_eq!(got, [&b"/bin/true"[..], b"/usr/bin/true"]);
        let output = run(
            &Deadline::unarmed(),
            &["true"],
            Options {
                env: Some(&[]),
                ..Options::default()
            },
        );
        assert_eq!(output.unwrap().code, 0);
    }

    #[test]
    fn the_first_argument_is_the_name_given() {
        // With no operand after its script, sh sets $0 to its argv[0].
        let out = started(
            &["sh", "-c", r#"echo "$0""#],
            "/bin:/usr/bin".as_ref(),
            None,
        );
        assert_eq!(out, Ok("sh\n".to_owned()));
    }

    #[test]
    fn a_name_given_twice_keeps_its_last_value() {
        let dir = TestDir::new();
        let good = join(dir.path(), "good");
        program(&good, "#!/bin/sh\necho \"$ONE:$PATH\"\n", 0o755);
        let env = [
            (OsString::from("PATH"), OsString::from("/nonexistent")),
            (OsString::from("ONE"), OsString::from("first")),
            (OsString::from("ONE"), OsString::from("last")),
            (OsString::from("PATH"), OsString::from(&good)),
        ];
        let options = Options {
            env: Some(&env),
            ..Options::default()
        };
        let output = run(&Deadline::unarmed(), &["prog"], options).unwrap();
        let want = format!("last:{good}\n");
        assert_eq!(String::from_utf8(output.stdout).unwrap(), want);
        // Each name reaches the child once. The PATH given has no env, so it
        // is named in full.
        let output = run(&Deadline::unarmed(), &["/usr/bin/env"], options).unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let mut lines: Vec<_> = text
            .lines()
            .filter(|line| line.starts_with("ONE=") || line.starts_with("PATH="))
            .collect();
        lines.sort_unstable();
        assert_eq!(lines, ["ONE=last".to_owned(), format!("PATH={good}")]);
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
    fn a_pid_that_is_no_child_is_gone() {
        assert_eq!(leader(1, false).unwrap(), Leader::Gone);
    }

    #[test]
    fn a_child_reaped_elsewhere_gets_no_signal() {
        // As when SIGCHLD is ignored: the leader's id may name another
        // process by now.
        let signals = Rc::new(RefCell::new(Vec::new()));
        let seen = signals.clone();
        on_event(move |event| {
            if let Event::Signal(signal) = event {
                seen.borrow_mut().push(*signal);
            }
        });
        let mut child = Command::new("true").process_group(0).spawn().unwrap();
        reap(child.id());
        assert_eq!(stop(&mut child, true, None), None);
        let mut alone = Command::new("true").spawn().unwrap();
        reap(alone.id());
        assert_eq!(stop(&mut alone, false, None), None);
        assert!(signals.borrow().is_empty(), "{:?}", signals.borrow());
    }

    #[test]
    fn a_run_whose_child_is_reaped_elsewhere_is_lost_and_stops_nothing() {
        // With no deadline and no timeout, stopping would kill the leader's
        // id, which may name another process by now.
        let cases = [
            (Deadline::unarmed(), Options::default()),
            (Deadline::unarmed(), timeout(Duration::from_secs(60))),
            (armed(Duration::from_secs(60)), Options::default()),
        ];
        on_event(|event| match event {
            Event::Spawned(pid) => reap(*pid),
            Event::Stopping | Event::Signal(_) => panic!("a lost child is stopped"),
            _ => {}
        });
        for (deadline, options) in cases {
            let result = run(&deadline, &["true"], options);
            assert!(
                matches!(result, Err(Error::Lost)),
                "{options:?}: {result:?}"
            );
        }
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

//! Child processes with their output captured, bounded by the call's
//! deadline, from Python's `deadline.run` and `kill_group`.
//!
//! Under a deadline, or given a timeout, a child starts in a session of its
//! own, away from any terminal, and stopping it reaches its descendants:
//! its process group gets SIGTERM, then SIGKILL after [`GRACE`]. Otherwise
//! it runs as long as it takes, as with Python's `subprocess.run`. Both
//! pipes are read to their end, which a descendant holding them delays, and
//! only then is the child waited for, as Python's `communicate` does.
//!
//! Unlike Python, the leader is not reaped before the last signal goes to
//! its group, so that the group's id cannot have passed to another process.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use super::deadline::{Deadline, Expired};

/// The time between SIGTERM and SIGKILL to a child's group.
pub const GRACE: Duration = Duration::from_millis(200);

const READ_SIZE: usize = 64 * 1024;

/// The pauses of a wait for a child to exit, as Python's `Popen.wait`.
const FIRST_PAUSE: Duration = Duration::from_micros(500);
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
}

/// What a child left: Python's `CompletedProcess`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// The exit status, or the negated signal that ended it.
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Why a child left no [`Output`]. After `Expired` and `Timeout` its group
/// has been stopped.
#[derive(Debug)]
pub enum Error {
    /// The call's deadline passed.
    Expired,
    /// The child took longer than its timeout: Python's `TimeoutExpired`.
    Timeout,
    /// It could not start, or its pipes failed: Python's `OSError`.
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
            Error::Os(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Os(e) => Some(e),
            _ => None,
        }
    }
}

/// Runs `argv` with no input and its output captured. The deadline, when
/// it passes first, wins over a timeout or another error, as it does in
/// Python, where it raises over them.
pub fn run<S: AsRef<OsStr>>(
    deadline: &Deadline,
    argv: &[S],
    options: Options<'_>,
) -> Result<Output, Error> {
    deadline.check()?;
    let Some((program, args)) = argv.split_first() else {
        let e = io::Error::new(io::ErrorKind::InvalidInput, "no program to run");
        return Err(Error::Os(e));
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = options.cwd {
        command.current_dir(cwd);
    }
    if let Some(env) = options.env {
        command.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
    }
    let own_session = deadline.is_armed() || options.timeout.is_some();
    if own_session {
        // SAFETY: setsid is async-signal-safe, and the closure touches
        // nothing else between fork and exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            deadline.check()?;
            return Err(Error::Os(e));
        }
    };
    #[cfg(test)]
    tests::after_spawn(child.id());
    // A deadline that passed while the child started ends the first wait.
    let until = options.timeout.map(|timeout| Instant::now() + timeout);
    let limit = earliest(deadline.limit(), until);
    let mut pipes = Pipes {
        stdout: child.stdout.take(),
        stderr: child.stderr.take(),
    };
    let finished = communicate(&mut child, &mut pipes, limit);
    if finished.is_err() {
        stop(&mut child, own_session);
        drop(pipes);
    }
    deadline.check()?;
    finished
}

/// The child's output and status, once both pipes end and it exits;
/// `Timeout` when `limit` comes first.
fn communicate(
    child: &mut Child,
    pipes: &mut Pipes,
    limit: Option<Instant>,
) -> Result<Output, Error> {
    let (stdout, stderr) = pipes.read_all(limit)?;
    let status = wait(child, limit)?.ok_or(Error::Timeout)?;
    Ok(Output {
        code: code(status),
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

/// A child's output pipes, each dropped at its end.
struct Pipes {
    stdout: Option<std::process::ChildStdout>,
    stderr: Option<std::process::ChildStderr>,
}

impl Pipes {
    /// Both pipes to their end; `Timeout` when `limit` comes first.
    fn read_all(&mut self, limit: Option<Instant>) -> Result<(Vec<u8>, Vec<u8>), Error> {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let mut buf = vec![0; READ_SIZE];
        while self.stdout.is_some() || self.stderr.is_some() {
            // poll ignores the entry of a closed pipe, whose fd is negative.
            let mut fds = [
                pollfd(self.stdout.as_ref().map(AsRawFd::as_raw_fd)),
                pollfd(self.stderr.as_ref().map(AsRawFd::as_raw_fd)),
            ];
            if !poll(&mut fds, limit)? {
                return Err(Error::Timeout);
            }
            if fds[0].revents != 0 {
                drain(&mut self.stdout, &mut buf, &mut stdout)?;
            }
            if fds[1].revents != 0 {
                drain(&mut self.stderr, &mut buf, &mut stderr)?;
            }
        }
        Ok((stdout, stderr))
    }
}

fn pollfd(fd: Option<i32>) -> libc::pollfd {
    libc::pollfd {
        fd: fd.unwrap_or(-1),
        events: libc::POLLIN,
        revents: 0,
    }
}

/// Waits for a pipe to be ready, or to be interrupted; `false` once `limit`
/// has passed.
fn poll(fds: &mut [libc::pollfd; 2], limit: Option<Instant>) -> Result<bool, Error> {
    let millis = match limit {
        None => -1,
        Some(limit) => {
            let left = limit.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            // Rounded up, so that the wait does not end short of the limit.
            i32::try_from(left.as_micros().div_ceil(1000)).unwrap_or(i32::MAX)
        }
    };
    // SAFETY: the array outlives the call, and its length is the one given.
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
    if ready < 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(Error::Os(e));
        }
    }
    Ok(true)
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

/// Reaps the child once it exits; `None` when `limit` comes first.
fn wait(child: &mut Child, limit: Option<Instant>) -> Result<Option<ExitStatus>, Error> {
    let Some(limit) = limit else {
        return child.wait().map(Some).map_err(Error::Os);
    };
    let mut status = None;
    pause_until(limit, || {
        status = child.try_wait()?;
        Ok(status.is_some())
    })
    .map_err(Error::Os)?;
    Ok(status)
}

/// Asks `done` with growing pauses between, until it says yes or `limit`
/// passes; whether it said yes.
fn pause_until(limit: Instant, mut done: impl FnMut() -> io::Result<bool>) -> io::Result<bool> {
    let mut pause = FIRST_PAUSE;
    loop {
        if done()? {
            return Ok(true);
        }
        let left = limit.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(false);
        }
        std::thread::sleep(pause.min(left));
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}

/// Stops a child that has not been reaped, and reaps it if it exits in
/// time. One in a session of its own is stopped with its group, as Python's
/// `kill_group`; one that is not, alone, as `subprocess.run` does.
fn stop(child: &mut Child, own_session: bool) {
    if !own_session {
        let _ = child.kill();
        let _ = child.wait();
        return;
    }
    let group = child.id() as libc::pid_t;
    // SAFETY: plain system calls. The leader is not reaped until the last
    // of them, so the group's id is still the child's.
    unsafe { libc::killpg(group, libc::SIGTERM) };
    let _ = pause_until(Instant::now() + GRACE, || Ok(exited(group)));
    // The group may outlive its leader, so SIGKILL goes to the group either way.
    unsafe { libc::killpg(group, libc::SIGKILL) };
    let _ = pause_until(Instant::now() + GRACE, || Ok(child.try_wait()?.is_some()));
}

/// Whether the child has exited, leaving it to be reaped.
fn exited(pid: libc::pid_t) -> bool {
    loop {
        // SAFETY: an all-zero siginfo_t is valid, and waitid only writes it.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let options = libc::WEXITED | libc::WNOWAIT | libc::WNOHANG;
        // SAFETY: as above; the pointer is to the local siginfo_t.
        if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, options) } == 0 {
            // Under WNOHANG, a child still running leaves si_pid zero.
            // SAFETY: waitid filled in the fields of a child's state.
            return unsafe { info.si_pid() } != 0;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return true;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::base::testdir::TestDir;

    type Hook = Box<dyn Fn(u32)>;

    thread_local! {
        static AFTER_SPAWN: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    /// Lets a test act between the child's start and the wait for it.
    pub(super) fn after_spawn(pid: u32) {
        AFTER_SPAWN.with_borrow(|hook| {
            if let Some(hook) = hook {
                hook(pid);
            }
        });
    }

    fn on_spawn(hook: impl Fn(u32) + 'static) {
        AFTER_SPAWN.set(Some(Box::new(hook)));
    }

    fn sh(script: &str, args: &[&str]) -> Vec<String> {
        ["sh", "-c", script, "sh"]
            .iter()
            .chain(args)
            .map(|s| s.to_string())
            .collect()
    }

    fn armed(budget: Duration) -> Deadline {
        Deadline::armed(Instant::now(), budget).unwrap()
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
        let pidfile = format!("{}/pid", dir.path());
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
        static SPAWNED: AtomicU32 = AtomicU32::new(0);
        let deadline = armed(Duration::from_millis(100));
        on_spawn(|pid| {
            SPAWNED.store(pid, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(200));
        });
        let result = run(&deadline, &["sleep", "30"], Options::default());
        assert!(matches!(result, Err(Error::Expired)), "{result:?}");
        // Reaped as well as killed: nothing of the pid is left.
        assert!(gone(SPAWNED.load(Ordering::SeqCst) as libc::pid_t));
    }

    #[test]
    fn deadline_during_the_grace_still_sends_sigkill() {
        // The child ignores SIGTERM; the deadline passes while the group
        // that timed out waits out the grace.
        let dir = TestDir::new();
        let pidfile = format!("{}/pid", dir.path());
        let ready = pidfile.clone();
        on_spawn(move |_| {
            written_pid(&ready);
        });
        let deadline = armed(Duration::from_millis(250));
        let script = r#"trap '' TERM; echo $$ > "$1"; sleep 30"#;
        let began = Instant::now();
        let result = run(
            &deadline,
            &sh(script, &[&pidfile]),
            timeout(Duration::from_millis(100)),
        );
        assert!(matches!(result, Err(Error::Expired)), "{result:?}");
        assert!(began.elapsed() >= GRACE);
        assert!(gone(written_pid(&pidfile)));
    }

    #[test]
    fn the_group_gets_sigterm_before_sigkill() {
        let dir = TestDir::new();
        let pidfile = format!("{}/pid", dir.path());
        let termfile = format!("{}/term", dir.path());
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
        let output = run(
            &Deadline::unarmed(),
            &sh("echo hi", &[]),
            Options::default(),
        )
        .unwrap();
        assert_eq!(output.stdout, b"hi\n");
        assert_eq!(Deadline::unarmed().remaining(), None);
    }

    #[test]
    fn an_unarmed_timeout_kills_the_whole_group() {
        let dir = TestDir::new();
        let pidfile = format!("{}/pid", dir.path());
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
        static STARTED: AtomicU32 = AtomicU32::new(0);
        on_spawn(|_| {
            STARTED.fetch_add(1, Ordering::SeqCst);
        });
        let deadline = armed(Duration::from_millis(20));
        std::thread::sleep(Duration::from_millis(40));
        let result = run(&deadline, &["true"], Options::default());
        assert!(matches!(result, Err(Error::Expired)), "{result:?}");
        assert_eq!(STARTED.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_child_inside_a_held_block_outlives_the_deadline() {
        let deadline = armed(Duration::from_millis(100));
        let inner = RefCell::new(None);
        let held = deadline.held(|| {
            let result = run(
                &deadline,
                &sh("sleep 0.3; echo done", &[]),
                Options::default(),
            );
            *inner.borrow_mut() = Some(
                result
                    .map(|output| output.stdout)
                    .map_err(|e| e.to_string()),
            );
        });
        assert_eq!(held, Err(Expired));
        assert_eq!(inner.into_inner(), Some(Ok(b"done\n".to_vec())));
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
    fn a_missing_program_is_an_os_error() {
        for deadline in [Deadline::unarmed(), armed(Duration::from_secs(60))] {
            let result = run(
                &deadline,
                &["/nonexistent/oss-sidecar-test"],
                Options::default(),
            );
            assert!(
                matches!(&result, Err(Error::Os(e)) if e.kind() == io::ErrorKind::NotFound),
                "{result:?}"
            );
        }
        let empty: [&str; 0] = [];
        let result = run(&Deadline::unarmed(), &empty, Options::default());
        assert!(matches!(result, Err(Error::Os(_))), "{result:?}");
    }

    #[test]
    fn the_directory_and_environment_are_the_ones_given() {
        let dir = TestDir::new();
        let env = [
            (OsString::from("ONLY"), OsString::from("1")),
            (OsString::from("PATH"), OsString::from("/usr/bin:/bin")),
        ];
        let options = Options {
            cwd: Some(Path::new(dir.path())),
            env: Some(&env),
            timeout: None,
        };
        let script = r#"pwd -P; echo "$ONLY:${HOME-unset}""#;
        let output = run(&Deadline::unarmed(), &sh(script, &[]), options).unwrap();
        let real = fs::canonicalize(dir.path()).unwrap();
        let want = format!("{}\n1:unset\n", real.display());
        assert_eq!(String::from_utf8(output.stdout).unwrap(), want);
    }

    #[test]
    fn a_session_of_its_own_only_with_a_deadline_or_a_timeout() {
        static LEADS: AtomicU32 = AtomicU32::new(2);
        on_spawn(|pid| {
            let pid = pid as libc::pid_t;
            // SAFETY: plain queries about a child that has not been reaped.
            let leads = unsafe { libc::getsid(pid) == pid && libc::getpgid(pid) == pid };
            LEADS.store(u32::from(leads), Ordering::SeqCst);
        });
        let argv = ["sleep", "0.1"];
        let cases = [
            (Deadline::unarmed(), Options::default(), 0),
            (Deadline::unarmed(), timeout(Duration::from_secs(5)), 1),
            (armed(Duration::from_secs(60)), Options::default(), 1),
        ];
        for (deadline, options, leads) in cases {
            LEADS.store(2, Ordering::SeqCst);
            run(&deadline, &argv, options).unwrap();
            assert_eq!(
                LEADS.load(Ordering::SeqCst),
                leads,
                "{deadline:?} {options:?}"
            );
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
}

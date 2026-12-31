//! Running a script of the user's from a hook call.
//!
//! Unlike [`super::proc::run`], which starts a child in a session of its
//! own, this leaves it in the hook's process group: an agent that ends a hook
//! kills that group, and the script has to go with it. Nor does the watchdog
//! know of the child, so this stops it well before the call's deadline.
//!
//! Its streams are files, not pipes, so that a process it leaves behind
//! keeps nobody waiting.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use super::Deadline;
use super::proc::{GRACE, code, exits_by, signal};
use crate::fsx::read_range;

/// The time of the call that is left to stop a script, and to tell of it.
const RESERVE: Duration = Duration::from_secs(5);

/// What to run, and where.
#[derive(Debug, Clone, Copy)]
pub struct Script<'a> {
    pub program: &'a str,
    pub args: &'a [&'a str],
    pub cwd: &'a str,
    /// Its whole environment.
    pub env: &'a [(OsString, OsString)],
    pub streams: Streams<'a>,
}

/// The files that a script reads and writes, from where each is by now.
#[derive(Debug, Clone, Copy)]
pub struct Streams<'a> {
    pub stdin: &'a File,
    pub stdout: &'a File,
    pub stderr: &'a File,
}

/// How much of a script's stderr is looked through for why it could not run,
/// in bytes, and how much of the line found there is kept, in characters.
const LOOKED_THROUGH: u64 = 4000;
const SAID: usize = 200;

/// The time that a script may take under `deadline`, None for any.
pub fn limit(deadline: &Deadline) -> Option<Duration> {
    Some(deadline.remaining()?.saturating_sub(RESERVE))
}

/// Whether `deadline` is too near for a script to run.
pub fn out_of_time(deadline: &Deadline) -> bool {
    limit(deadline) == Some(Duration::ZERO)
}

/// How a script ended.
#[derive(Debug, PartialEq, Eq)]
pub enum End {
    /// By itself, with this exit status.
    Exited(i32),
    /// By this signal, which the tool did not send.
    Killed(i32),
    /// The deadline came too near, so it was stopped, or did not start.
    OutOfTime,
    /// It did no work, since `why`: it did not start, or exited with 126 or
    /// 127, as a shell does for what it cannot run. `said` is the last line on
    /// its stderr, the script's own words.
    NotRun { why: String, said: Option<String> },
}

/// Runs the script to its end. An error is one that kept it from being waited
/// for.
pub fn run(deadline: &Deadline, script: Script) -> io::Result<End> {
    let left = limit(deadline);
    if left == Some(Duration::ZERO) {
        return Ok(End::OutOfTime);
    }
    let until = left.map(|left| Instant::now() + left);
    let streams = script.streams;
    let mut command = Command::new(script.program);
    command
        .args(script.args)
        .env_clear()
        .envs(script.env.iter().map(|(name, value)| (name, value)))
        .current_dir(script.cwd)
        .stdin(streams.stdin.try_clone()?)
        .stdout(streams.stdout.try_clone()?)
        .stderr(streams.stderr.try_clone()?);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            let why = format!("could not run: {e}");
            return Ok(End::NotRun { why, said: None });
        }
    };
    let ended = exits_by(child.id() as libc::pid_t, until);
    if !matches!(ended, Ok(true)) {
        stop(&mut child);
        return ended.map(|_| End::OutOfTime);
    }
    Ok(match code(child.wait()?) {
        code @ (126 | 127) => {
            let said = tail(streams.stderr, LOOKED_THROUGH).unwrap_or_default();
            let said = said.lines().rfind(|line| !line.trim().is_empty());
            End::NotRun {
                why: format!("exited with {code}"),
                said: said.map(|line| line.chars().take(SAID).collect()),
            }
        }
        signal if signal < 0 => End::Killed(-signal),
        code => End::Exited(code),
    })
}

/// The last lines of what `file` holds, at most `limit` bytes of them, as
/// [`plain`] text. Only a line that is longer by itself, or with the empty
/// ones after it, is cut, between two characters.
pub fn tail(file: &File, limit: u64) -> io::Result<String> {
    let end = file.metadata()?.len();
    let start = end.saturating_sub(limit);
    // With the byte before, which tells whether a line starts there.
    let cut = start > 0;
    let data = read_range(file, start - u64::from(cut)..end)?;
    let shown = |rest: &[u8]| plain(&String::from_utf8_lossy(rest));
    let text = shown(&data);
    if !cut {
        return Ok(text);
    }
    // As shown, where a carriage return ends a line too.
    Ok(match text.split_once('\n') {
        Some((_, lines)) if !lines.trim().is_empty() => lines.to_owned(),
        _ => {
            let rest = &data[1..];
            let inside = |byte: &u8| byte & 0xc0 == 0x80;
            let skip = rest.iter().take_while(|byte| inside(byte)).count();
            shown(&rest[skip.min(3)..])
        }
    })
}

/// `text` without what only a terminal understands: the sequences that start
/// with ESC, such as those for colors, which `rustfmt --check` prints into a
/// file too, and the control characters but line feeds and tabs. What a
/// carriage return would have overwritten is a line of its own.
fn plain(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                // One that names a character set has it after.
                Some('(' | ')') => {
                    chars.next();
                }
                // One that holds a text, such as where a link leads, up to BEL
                // or ESC \, and never past its line.
                Some(']' | 'P' | '_' | '^') => {
                    let mut last = ' ';
                    while let Some(c) = chars.next_if(|&c| c != '\n') {
                        if c == '\x07' || (last, c) == ('\x1b', '\\') {
                            break;
                        }
                        last = c;
                    }
                }
                _ => {}
            },
            '\r' if chars.peek().is_some_and(|c| !matches!(c, '\r' | '\n')) => plain.push('\n'),
            '\n' | '\t' => plain.push(c),
            c if c.is_control() => {}
            c => plain.push(c),
        }
    }
    plain
}

/// Stops the script and what it started: SIGTERM to the whole group, which
/// this process then has to survive, or to the script alone where the group
/// is not this process's own; then SIGKILL to the script. What it started
/// goes on if it ignores SIGTERM, since SIGKILL to the group would end this
/// process too, before it answered.
fn stop(child: &mut Child) {
    let pid = child.id() as libc::pid_t;
    // SAFETY: plain system calls. The signal is ignored only while it is
    // sent, so that no later child starts out ignoring it.
    unsafe {
        if libc::getpgrp() == libc::getpid() {
            let before = libc::signal(libc::SIGTERM, libc::SIG_IGN);
            signal(0, libc::SIGTERM);
            libc::signal(libc::SIGTERM, before);
        } else {
            signal(pid, libc::SIGTERM);
        }
    }
    let _ = exits_by(pid, Some(Instant::now() + GRACE));
    signal(pid, libc::SIGKILL);
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use std::io::{Seek, Write};

    use super::*;
    use crate::base::testdir::TestDir;
    use crate::fsx::Dir;

    #[test]
    fn the_tail_starts_at_a_line_or_at_a_character() {
        let dir = TestDir::new();
        let dir = Dir::open(dir.path()).unwrap();
        let tail_of = |text: &[u8], limit| {
            let mut file = dir.unnamed().unwrap();
            file.write_all(text).unwrap();
            // Where a process that was left behind writes on.
            file.rewind().unwrap();
            let shown = tail(&file, limit).unwrap();
            assert_eq!(file.stream_position().unwrap(), 0);
            shown
        };
        for (text, limit, expected) in [
            ("", 4, ""),
            ("ab\ncd\n", 100, "ab\ncd\n"),
            ("ab\ncd\n", 6, "ab\ncd\n"),
            // Cut inside the first line, and right before the second.
            ("ab\ncd\n", 4, "cd\n"),
            ("ab\ncd\n", 3, "cd\n"),
            // A carriage return ends a line as well, once with a line feed.
            ("10%\r20%\rE\nF\n", 6, "E\nF\n"),
            ("10%\r20%\r\nF\n", 5, "F\n"),
            // One line that is longer by itself.
            ("abcdef", 3, "def"),
            ("abcdef\n", 3, "ef\n"),
            ("\u{3042}\u{3044}\u{3046}", 7, "\u{3044}\u{3046}"),
            // With nothing but empty lines after it.
            ("abcdef\n\n", 3, "f\n\n"),
            ("abcdef\n\x1b[0m\n", 7, "f\n\n"),
        ] {
            assert_eq!(
                tail_of(text.as_bytes(), limit),
                expected,
                "{text:?} {limit}"
            );
        }
        assert_eq!(tail_of(b"a\xffb", 10), "a\u{fffd}b");
        let colored = b"\x1b[31m-fn  a\x1b(B\x1b[m\r\n\tb\x07\x1b[1;32m";
        assert_eq!(tail_of(colored, 100), "-fn  a\n\tb");
        let link = b"\x1b]8;;https://example.com\x1b\\E1\x1b]8;;\x1b\\ a\x1b]0;title\x07b\x1b]c\nd";
        assert_eq!(tail_of(link, 100), "E1 ab\nd");
        assert_eq!(tail_of(b"1/2\r2/2\r\r\nend\r", 100), "1/2\n2/2\nend");
    }
}

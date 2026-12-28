//! Running a command at a terminal of its own, on which something is typed.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::fresh::Ran;

/// The two ends of a new terminal: ours and the command's.
pub fn terminal() -> (File, OwnedFd) {
    let (mut ours, mut its) = (0, 0);
    let null = std::ptr::null_mut();
    // SAFETY: both numbers are written before they are read.
    let opened = unsafe { libc::openpty(&mut ours, &mut its, null, null.cast(), null.cast()) };
    assert_eq!(opened, 0);
    // SAFETY: openpty returned them, and nothing else owns them.
    let (ours, its) = unsafe { (OwnedFd::from_raw_fd(ours), OwnedFd::from_raw_fd(its)) };
    for fd in [&ours, &its] {
        rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC).unwrap();
    }
    (File::from(ours), its)
}

/// What is said on a terminal, as it comes, and that it ended.
pub struct Said {
    text: Arc<Mutex<Vec<u8>>>,
    reader: JoinHandle<()>,
    typing: File,
}

impl Said {
    fn on(mut terminal: File) -> Said {
        let text = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&text);
        let typing = terminal.try_clone().unwrap();
        let reader = std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            // Linux ends it with an error once the command has gone.
            while let Ok(read @ 1..) = terminal.read(&mut buffer) {
                kept.lock().unwrap().extend(&buffer[..read]);
            }
        });
        Said {
            text,
            reader,
            typing,
        }
    }

    /// Types `text` on the terminal.
    pub fn type_in(&self, text: &str) {
        (&self.typing).write_all(text.as_bytes()).unwrap();
    }

    pub fn so_far(&self) -> String {
        shown(&self.text)
    }

    pub fn at_the_end(self) -> String {
        self.reader.join().unwrap();
        shown(&self.text)
    }
}

/// What a terminal was given, with the line ends that it was given.
fn shown(text: &Mutex<Vec<u8>>) -> String {
    let text = text.lock().unwrap().clone();
    String::from_utf8(text).unwrap().replace("\r\n", "\n")
}

const PAUSE: Duration = Duration::from_millis(10);

/// Waits for `done`, which must come well before the time a test has.
pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(PAUSE);
    }
}

/// Starts `command` in a process group of its own at a terminal, on which
/// `typed` was typed. What it says on stderr is read there, with what was
/// typed.
pub fn start(mut command: Command, typed: &str) -> (Child, Said) {
    let (mut ours, its) = terminal();
    ours.write_all(typed.as_bytes()).unwrap();
    let child = command
        .process_group(0)
        .stdin(its.try_clone().unwrap())
        .stdout(Stdio::piped())
        .stderr(its)
        .spawn()
        .unwrap();
    // The command, which goes here, holds the child's end of the terminal.
    (child, Said::on(ours))
}

/// Runs `command` at a terminal on which `typed` was typed.
pub fn run(command: Command, typed: &str) -> Ran {
    let (child, said) = start(command, typed);
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    Ran::read(out.status.code(), &text, said.at_the_end())
}

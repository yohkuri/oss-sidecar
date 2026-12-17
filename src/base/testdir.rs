//! A directory of the system's temporary directory for one test, removed
//! with everything in it when the test ends, and files in it. The library's
//! unit tests and the tests in tests/ share this file.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct TestDir(String);

impl TestDir {
    pub fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir();
        let base = base.to_str().expect("a UTF-8 temporary directory");
        let path = format!(
            "{}/oss-sidecar-test-{}-{n}",
            base.trim_end_matches('/'),
            std::process::id()
        );
        fs::create_dir(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        TestDir(path)
    }

    pub fn path(&self) -> &str {
        &self.0
    }

    /// The path of `name` in the directory.
    pub fn at(&self, name: &str) -> String {
        format!("{}/{name}", self.0)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A FIFO that only its owner can read and write.
pub fn fifo(path: &str) {
    let c_path = std::ffi::CString::new(path).unwrap();
    // SAFETY: a NUL-terminated path, read during the call only.
    let made = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(made, 0, "{path}: {}", std::io::Error::last_os_error());
}

/// An empty file with the given permissions.
pub fn file(path: &str, mode: u32) {
    fs::write(path, "").unwrap_or_else(|e| panic!("{path}: {e}"));
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// A file of `body` with `mode`, written by another process. A file
/// this one held open for writing could reach a child that another test
/// forks meanwhile, and Linux refuses to exec it while it is open there
/// (ETXTBSY).
pub fn executable(path: &str, body: &str, mode: u32) {
    let script = r#"printf '%s' "$2" > "$1""#;
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", script, "sh", path, body])
        .status()
        .unwrap();
    assert!(status.success(), "{path}: {status}");
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// The permission bits of what `path` leads to.
pub fn mode(path: &str) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

/// The names in the directory `path`, in order.
pub fn names(path: &str) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

//! A directory of the system's temporary directory for one test, removed
//! with everything in it when the test ends.

use std::fs;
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
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

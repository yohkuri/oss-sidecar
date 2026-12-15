//! The ownership records, in which the tool keeps what it created in a
//! clone: Python's `ownership`, of which only what the guard reads so far.
//!
//! Each worktree has one in its Git directory, and the one in the common
//! Git directory also names the sidecar that the last `link` verified. A
//! record left with nothing to keep is deleted. See "Ownership" in
//! docs/design.md.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use crate::base::json::{self, Value};
use crate::base::posix_path::join;
use crate::prelude::RECORD_PATH;

/// The only version of the records so far.
const VERSION: u64 = 1;

/// A record that cannot be read.
#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// The real path of the sidecar that the record in the common Git directory
/// `common_dir` names; None without a record, or when it names none.
pub fn store(common_dir: &str) -> Result<Option<String>, Error> {
    let path = join(common_dir, RECORD_PATH);
    let error = |why: &dyn fmt::Display| Error(format!("{path}: {why}"));
    let data = match fs::read(&path) {
        Ok(data) => data,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(error(&e)),
    };
    let record = json::loads_text(&data).map_err(|e| error(&e))?;
    let unknown = || error(&"not an ownership record");
    let record = record.as_object().ok_or_else(unknown)?;
    let version = record.get("version").map_or(Some(VERSION), Value::as_u64);
    match version.ok_or_else(unknown)? {
        VERSION => {}
        0 => return Err(unknown()),
        newer => {
            let name = crate::NAME;
            return Err(error(&format!(
                "record version {newer} is newer than this tool supports; upgrade {name}"
            )));
        }
    }
    let store = record.get("store").map(|store| {
        let store = store.as_str().ok_or_else(|| error(&"store is not a path"));
        store.map(str::to_owned)
    });
    store.transpose()
}

/// Whether any worktree of the clone has a record, also one that cannot be
/// read.
pub fn any(common_dir: &str) -> io::Result<bool> {
    let recorded = |git_dir: &Path| match fs::exists(git_dir.join(RECORD_PATH)) {
        // Beside the worktrees' directories, as a .DS_Store is.
        Err(e) if e.kind() == io::ErrorKind::NotADirectory => Ok(false),
        found => found,
    };
    if recorded(Path::new(common_dir))? {
        return Ok(true);
    }
    let worktrees = match fs::read_dir(join(common_dir, "worktrees")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        worktrees => worktrees?,
    };
    for worktree in worktrees {
        if recorded(&worktree?.path())? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::testdir::TestDir;

    fn read(record: &str) -> Result<Option<String>, String> {
        let dir = TestDir::new();
        fs::create_dir(dir.at("oss-sidecar")).unwrap();
        fs::write(dir.at(RECORD_PATH), record).unwrap();
        let path = format!("{}: ", dir.at(RECORD_PATH));
        store(dir.path()).map_err(|e| e.to_string().replace(&path, ""))
    }

    #[test]
    fn the_record_names_the_sidecar() {
        let record = r#"{"items": [], "store": "/s/foo-local", "version": 1}"#;
        assert_eq!(read(record), Ok(Some("/s/foo-local".to_owned())));
        assert_eq!(read(r#"{"items": [], "version": 1}"#), Ok(None));
        assert_eq!(store(TestDir::new().path()).unwrap(), None);
    }

    #[test]
    fn a_record_that_cannot_be_read_is_an_error() {
        for record in ["[]", r#"{"version": 0}"#, r#"{"version": "1"}"#] {
            assert_eq!(read(record), Err("not an ownership record".into()));
        }
        assert_eq!(
            read(r#"{"store": 1}"#),
            Err("store is not a path".to_owned())
        );
        assert!(read(r#"{"version": 2}"#).unwrap_err().contains("upgrade"));
        assert!(read("{").is_err());
    }

    #[test]
    fn a_record_in_any_worktree_counts() {
        let dir = TestDir::new();
        assert!(!any(dir.path()).unwrap());
        fs::create_dir_all(dir.at("worktrees/one/oss-sidecar")).unwrap();
        fs::write(dir.at("worktrees/.DS_Store"), "").unwrap();
        assert!(!any(dir.path()).unwrap());
        fs::write(dir.at("worktrees/one/oss-sidecar/owned.json"), "").unwrap();
        assert!(any(dir.path()).unwrap());
    }
}

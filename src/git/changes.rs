//! What changed in a worktree since HEAD, and what a commit held: Python's
//! `git.status_v2`, and `cat-file --batch`.

use std::time::Duration;

use super::repo::is_object_id;
use super::run::{Call, Error, Git, decode};
use crate::base::digest::sha256;

/// What `git status` says of a worktree.
#[derive(Debug, PartialEq, Eq)]
pub struct Changes {
    /// HEAD's object id, None before the first commit.
    pub head: Option<String>,
    pub detached: bool,
    /// The changed and untracked paths, from the worktree's root, without
    /// unmerged ones and the sources of renames and copies.
    pub paths: Vec<String>,
    /// The paths of the unmerged files.
    pub unmerged: Vec<String>,
    /// All that Git printed of it.
    pub raw: String,
}

impl Git<'_> {
    /// [`Changes`] of the worktree at `top`, among the paths `specs` match,
    /// in the time given. Of a submodule, only another commit counts.
    pub fn changes(&self, top: &str, specs: &[&str], timeout: Duration) -> Result<Changes, Error> {
        let mut args = vec![
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--no-ahead-behind",
            "--untracked-files=all",
            "--ignore-submodules=dirty",
            "--",
        ];
        args.extend(specs);
        let call = Call {
            timeout: Some(timeout),
            ..Call::CHECKED
        };
        let output = self.run(&args, top, call)?;
        let raw = decode(&output.stdout)?;
        let mut changes = Changes {
            head: None,
            detached: false,
            paths: Vec::new(),
            unmerged: Vec::new(),
            raw: raw.to_owned(),
        };
        let mut fields = raw.split('\0');
        while let Some(line) = fields.next() {
            // The path is the last field, after the number of others.
            let path = |others| line.splitn(others + 1, ' ').nth(others).map(str::to_owned);
            match line.split_once(' ') {
                Some(("#", "branch.head (detached)")) => changes.detached = true,
                Some(("#", header)) => {
                    if let Some(id) = header.strip_prefix("branch.oid ") {
                        // `(initial)` before the first commit.
                        changes.head = is_object_id(id).then(|| id.to_owned());
                    }
                }
                Some(("1", _)) => changes.paths.extend(path(8)),
                Some(("2", _)) => {
                    changes.paths.extend(path(9));
                    // Its source is in a field of its own.
                    fields.next();
                }
                Some(("u", _)) => changes.unmerged.extend(path(10)),
                Some(("?", path)) => changes.paths.push(path.to_owned()),
                _ => {}
            }
        }
        Ok(changes)
    }

    /// The SHA-256 of each of `paths`, from the root of the worktree at
    /// `top`, as the commit `commit` holds it, or None for one where it
    /// holds no file, in the time given.
    pub fn digests_at(
        &self,
        top: &str,
        commit: &str,
        paths: &[&str],
        timeout: Duration,
    ) -> Result<Vec<Option<String>>, Error> {
        let names = paths.iter().map(|path| format!("{commit}:{path}"));
        self.blobs(top, names, Some(timeout), |blob| blob.map(sha256))
    }

    /// What `read` makes of the content of each object that `names` names in
    /// the repository at `top`; it gets None for one that is missing or no
    /// blob. One Git reads them all.
    pub(super) fn blobs<T>(
        &self,
        top: &str,
        names: impl Iterator<Item = String>,
        timeout: Option<Duration>,
        mut read: impl FnMut(Option<&[u8]>) -> T,
    ) -> Result<Vec<T>, Error> {
        let names: String = names.map(|name| name + "\0").collect();
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let call = Call {
            timeout,
            input: Some(names.as_bytes()),
            ..Call::CHECKED
        };
        let output = self.run(&["cat-file", "--batch", "-Z"], top, call)?;
        let short = || Error::Failed("git cat-file --batch: the output ends early".to_owned());
        let mut rest = output.stdout.as_slice();
        let mut found = Vec::new();
        for _ in names.split_terminator('\0') {
            let end = rest.iter().position(|&b| b == 0).ok_or_else(short)?;
            let header = &rest[..end];
            rest = &rest[end + 1..];
            // `<name> missing` and `<name> ambiguous` end in no size.
            let mut fields = header.split(|&b| b == b' ');
            let object = match (fields.next(), fields.next(), fields.next(), fields.next()) {
                (Some(_), Some(kind), Some(size), None) => str::from_utf8(size)
                    .ok()
                    .and_then(|size| size.parse::<usize>().ok())
                    .map(|size| (kind, size)),
                _ => None,
            };
            let Some((kind, size)) = object else {
                found.push(read(None));
                continue;
            };
            let data = rest.get(..size).ok_or_else(short)?;
            rest = rest.get(size + 1..).ok_or_else(short)?;
            found.push(read((kind == b"blob").then_some(data)));
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::fixture::{Fixture, IDENTITY};

    const LONG: Duration = Duration::from_secs(10);

    fn add_and_commit(fx: &Fixture) {
        fx.setup(&["add", "-A"]);
        fx.commit();
    }

    #[test]
    fn changes_name_the_changed_and_untracked_paths_and_head() {
        let fx = Fixture::repo();
        let git = fx.git();
        fs::write(fx.dir.at("new.md"), "x").unwrap();
        let changes = git.changes(fx.path(), &["*.md"], LONG).unwrap();
        assert_eq!(changes.head, None);
        assert_eq!(changes.paths, ["new.md"]);
        for name in ["a b.md", "kept.md", "gone.md", "old.md", "other.txt"] {
            fs::write(fx.dir.at(name), name).unwrap();
        }
        add_and_commit(&fx);
        fs::write(fx.dir.at("a b.md"), "changed").unwrap();
        fs::remove_file(fx.dir.at("gone.md")).unwrap();
        fs::write(fx.dir.at("other.txt"), "changed").unwrap();
        fx.setup(&["mv", "old.md", "moved.md"]);
        fs::create_dir(fx.dir.at("sub")).unwrap();
        fs::write(fx.dir.at("sub/new.md"), "x").unwrap();
        let mut changes = git.changes(fx.path(), &["*.md"], LONG).unwrap();
        changes.paths.sort();
        assert_eq!(changes.head, Some(fx.head()));
        assert!(!changes.detached);
        assert_eq!(
            changes.paths,
            ["a b.md", "gone.md", "moved.md", "sub/new.md"]
        );
        fx.setup(&["checkout", "-q", "--detach"]);
        assert!(git.changes(fx.path(), &["*.md"], LONG).unwrap().detached);
    }

    #[test]
    fn a_submodule_changes_with_its_commit_alone() {
        let fx = Fixture::repo_with_commit();
        let sub = |args: &[&str]| fx.setup(&[&["-C", "sub"], &IDENTITY[..], args].concat());
        fx.setup(&["init", "-q", "sub"]);
        fs::write(fx.dir.at("sub/a"), "a").unwrap();
        sub(&["add", "a"]);
        sub(&["commit", "-q", "-m", "a"]);
        fx.setup(&["-c", "advice.addEmbeddedRepo=false", "add", "sub"]);
        fx.commit();
        let changes = || fx.git().changes(fx.path(), &[], LONG).unwrap();
        let clean = changes();
        assert!(clean.paths.is_empty());
        fs::write(fx.dir.at("sub/a"), "b").unwrap();
        fs::write(fx.dir.at("sub/new"), "x").unwrap();
        assert_eq!(changes(), clean);
        sub(&["commit", "-q", "-a", "-m", "b"]);
        assert_eq!(changes().paths, ["sub"]);
    }

    #[test]
    fn changes_leave_out_unmerged_paths() {
        let fx = Fixture::repo_with_commit();
        let git = fx.git();
        let commit = |text: &str| {
            fs::write(fx.dir.at("doc.md"), text).unwrap();
            add_and_commit(&fx);
        };
        commit("base");
        fx.setup(&["checkout", "-q", "-b", "other"]);
        commit("other");
        fx.setup(&["checkout", "-q", "main"]);
        commit("main");
        // Without an identity it can stop before the conflict.
        let merge = [&IDENTITY[..], &["merge", "other"]].concat();
        let merge = git.run(&merge, fx.path(), Call::UNCHECKED);
        assert_eq!(merge.unwrap().code, 1);
        let changes = git.changes(fx.path(), &[], LONG).unwrap();
        assert!(changes.paths.is_empty());
        assert_eq!(changes.unmerged, ["doc.md"]);
        assert!(changes.raw.contains(&fx.head()), "{}", changes.raw);
    }

    #[test]
    fn digests_at_a_commit_are_those_of_its_files() {
        let fx = Fixture::repo();
        fs::create_dir(fx.dir.at("dir.md")).unwrap();
        fs::write(fx.dir.at("dir.md/inner"), "x").unwrap();
        fs::write(fx.dir.at("a b.md"), "one").unwrap();
        fs::write(fx.dir.at("tw\no.md"), "two").unwrap();
        add_and_commit(&fx);
        let paths = ["a b.md", "missing.md", "dir.md", "tw\no.md", "a"];
        let digests = fx.git().digests_at(fx.path(), &fx.head(), &paths, LONG);
        let expected = [Some(sha256(b"one")), None, None, Some(sha256(b"two")), None];
        assert_eq!(digests.unwrap(), expected);
    }

    #[test]
    fn digests_at_fail_on_output_that_ends_early() {
        let mut fx = Fixture::new();
        fx.stub("git", "cat >/dev/null; printf 'x blob 10\\0ab'");
        let commit = "0".repeat(40);
        let result = fx.git().digests_at(fx.path(), &commit, &["a.md"], LONG);
        assert!(matches!(result, Err(Error::Failed(_))), "{result:?}");
    }
}

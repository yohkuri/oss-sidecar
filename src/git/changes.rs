//! What changed in a worktree since HEAD, and what a commit held: Python's
//! `git.status_v2`, and the `cat-file --batch` of the translations hooks.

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
}

impl Git<'_> {
    /// [`Changes`] of the worktree at `top`, among the paths `specs` match,
    /// in the time given.
    pub fn changes(&self, top: &str, specs: &[&str], timeout: Duration) -> Result<Changes, Error> {
        let mut args = vec![
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--no-ahead-behind",
            "--untracked-files=all",
            "--",
        ];
        args.extend(specs);
        let call = Call {
            timeout: Some(timeout),
            ..Call::CHECKED
        };
        let output = self.run(&args, top, call)?;
        let mut changes = Changes {
            head: None,
            detached: false,
            paths: Vec::new(),
        };
        let mut fields = decode(&output.stdout)?.split('\0');
        while let Some(entry) = fields.next() {
            if entry == "# branch.head (detached)" {
                changes.detached = true;
            } else if let Some(id) = entry.strip_prefix("# branch.oid ") {
                // `(initial)` before the first commit.
                changes.head = is_object_id(id).then(|| id.to_owned());
            } else if entry.starts_with("1 ") || entry.starts_with("2 ") {
                // The path is the last field, after 8 others or, for a rename
                // or copy, 9; its source follows in a field of its own.
                let renamed = entry.starts_with("2 ");
                let columns = if renamed { 10 } else { 9 };
                changes
                    .paths
                    .extend(entry.splitn(columns, ' ').last().map(str::to_owned));
                if renamed {
                    fields.next();
                }
            } else if let Some(path) = entry.strip_prefix("? ") {
                changes.paths.push(path.to_owned());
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
        let refused = if !is_object_id(commit) {
            Some("the commit is no object id")
        } else if paths.iter().any(|path| path.contains('\n')) {
            Some("a path holds a line feed")
        } else {
            None
        };
        self.check_input(refused)?;
        let mut input = String::new();
        for path in paths {
            input.push_str(commit);
            input.push(':');
            input.push_str(path);
            input.push('\n');
        }
        let call = Call {
            timeout: Some(timeout),
            input: Some(input.as_bytes()),
            ..Call::CHECKED
        };
        let output = self.run(&["cat-file", "--batch"], top, call)?;
        let short = || Error::Failed("git cat-file --batch: the output ends early".to_owned());
        let mut rest = output.stdout.as_slice();
        let mut digests = Vec::with_capacity(paths.len());
        for _ in paths {
            let end = rest.iter().position(|&b| b == b'\n').ok_or_else(short)?;
            let header = &rest[..end];
            rest = &rest[end + 1..];
            // `<name> missing` and `<name> ambiguous` end in no size.
            let mut fields = header.split(|&b| b == b' ');
            let found = match (fields.next(), fields.next(), fields.next(), fields.next()) {
                (Some(_), Some(kind), Some(size), None) => str::from_utf8(size)
                    .ok()
                    .and_then(|size| size.parse::<usize>().ok())
                    .map(|size| (kind, size)),
                _ => None,
            };
            let Some((kind, size)) = found else {
                digests.push(None);
                continue;
            };
            let data = rest.get(..size).ok_or_else(short)?;
            rest = rest.get(size + 1..).ok_or_else(short)?;
            digests.push((kind == b"blob").then(|| sha256(data)));
        }
        Ok(digests)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::fixture::Fixture;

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
        let merge = git.run(&["merge", "other"], fx.path(), Call::UNCHECKED);
        assert_ne!(merge.unwrap().code, 0);
        assert!(git.changes(fx.path(), &[], LONG).unwrap().paths.is_empty());
    }

    #[test]
    fn digests_at_a_commit_are_those_of_its_files() {
        let fx = Fixture::repo();
        fs::create_dir(fx.dir.at("dir.md")).unwrap();
        fs::write(fx.dir.at("dir.md/inner"), "x").unwrap();
        fs::write(fx.dir.at("a b.md"), "one").unwrap();
        fs::write(fx.dir.at("two.md"), "two").unwrap();
        add_and_commit(&fx);
        let paths = ["a b.md", "missing.md", "dir.md", "two.md", "a"];
        let digests = fx.git().digests_at(fx.path(), &fx.head(), &paths, LONG);
        let expected = [Some(sha256(b"one")), None, None, Some(sha256(b"two")), None];
        assert_eq!(digests.unwrap(), expected);
    }

    #[test]
    fn digests_at_refuse_what_cat_file_cannot_be_asked() {
        let mut fx = Fixture::repo_with_commit();
        let head = fx.head();
        for (commit, path) in [("HEAD", "a.md"), (head.as_str(), "a\nb.md")] {
            let result = fx.git().digests_at(fx.path(), commit, &[path], LONG);
            assert!(matches!(result, Err(Error::Invalid(_))), "{result:?}");
        }
        fx.deadline = crate::rt::Deadline::passed();
        let result = fx.git().digests_at(fx.path(), "HEAD", &["a.md"], LONG);
        assert!(matches!(result, Err(Error::Expired)), "{result:?}");
    }

    #[test]
    fn digests_at_fail_on_output_that_ends_early() {
        let mut fx = Fixture::new();
        fx.stub("git", "cat >/dev/null; printf 'x blob 10\\nab'");
        let commit = "0".repeat(40);
        let result = fx.git().digests_at(fx.path(), &commit, &["a.md"], LONG);
        assert!(matches!(result, Err(Error::Failed(_))), "{result:?}");
    }
}

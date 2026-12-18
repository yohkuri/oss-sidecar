//! What the stash holds: Python's `git.stash_refs` and `stash_paths`.

use super::run::{Call, Error, Git, decode};

impl Git<'_> {
    /// The stash entries, as `stash@{N}`, newest first.
    pub fn stash_refs(&self, cwd: &str) -> Result<Vec<String>, Error> {
        let list = self.out(&["stash", "list", "--format=%gd"], cwd, Call::CHECKED)?;
        Ok(list.lines().map(str::to_owned).collect())
    }

    /// The paths that the stash entry `stash` adds or changes: in its
    /// worktree and its index, and among the untracked and ignored files it
    /// keeps, in order.
    pub fn stash_paths(&self, cwd: &str, stash: &str) -> Result<Vec<String>, Error> {
        let (base, index, untracked) = (
            format!("{stash}^1"),
            format!("{stash}^2"),
            format!("{stash}^3"),
        );
        let diff =
            |to: &str| ["diff", "--no-renames", "--name-only", "-z", &base, to].map(str::to_owned);
        let commands = [
            diff(stash).to_vec(),
            diff(&index).to_vec(),
            // Only `stash -u` and `-a` make the third parent.
            ["ls-tree", "-r", "-z", "--name-only", &untracked]
                .map(str::to_owned)
                .to_vec(),
        ];
        let mut paths = Vec::new();
        for (index, args) in commands.into_iter().enumerate() {
            let output = if index < 2 {
                self.run(&args, cwd, Call::CHECKED)?
            } else {
                let Some(output) = self.find(&args, cwd)? else {
                    continue;
                };
                output
            };
            for path in decode(&output.stdout)?.split('\0') {
                if !path.is_empty() {
                    paths.push(path.to_owned());
                }
            }
        }
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::git::fixture::Fixture;

    #[test]
    fn each_kind_of_change_a_stash_keeps_is_found() {
        let fx = Fixture::repo_with_commit();
        let git = fx.git();
        assert!(git.stash_refs(fx.path()).unwrap().is_empty());
        fs::write(fx.dir.at("staged"), "").unwrap();
        fx.setup(&["add", "staged"]);
        fs::write(fx.dir.at("loose"), "").unwrap();
        fx.setup(&["stash", "-q", "-u"]);
        fs::write(fx.dir.at("other"), "").unwrap();
        fx.setup(&["add", "other"]);
        fx.setup(&["stash", "-q"]);
        let refs = git.stash_refs(fx.path()).unwrap();
        assert_eq!(refs, ["stash@{0}", "stash@{1}"]);
        assert_eq!(git.stash_paths(fx.path(), &refs[0]).unwrap(), ["other"]);
        assert_eq!(
            git.stash_paths(fx.path(), &refs[1]).unwrap(),
            ["loose", "staged"]
        );
    }
}

//! What Git makes of a path in a worktree: whether the project has it, and
//! whether it is ignored.

use std::ffi::OsString;

use super::run::{Call, Error, Git, decode};

/// With any of these set, Git reads names as patterns or refuses the ones it
/// is given here: `check-ignore` takes no pathspec magic.
const PATHSPEC_MODES: [&str; 4] = [
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

impl Git<'_> {
    /// Those of `paths`, relative to the worktree's root `top`, that the
    /// project has, or has anything below: in the index or at HEAD.
    ///
    /// Under core.ignoreCase the comparison ignores the case of ASCII
    /// letters, since the file system then takes `Gemini.md` and `GEMINI.md`
    /// for one file.
    ///
    /// Git reads the whole tree of HEAD for this, and so fetches what a
    /// partial clone without trees lacks of it.
    pub fn tracked_among<'p>(&self, top: &str, paths: &[&'p str]) -> Result<Vec<&'p str>, Error> {
        let ignore_case = self.ignore_case(top)?;
        let magic = if ignore_case { "icase" } else { "literal" };
        // With a slash at its end, a path matches no file or symlink there.
        let spec = |path: &&str| format!(":({magic}){}", path.trim_end_matches('/'));
        let specs: Vec<String> = paths.iter().map(spec).collect();
        let env = self.plain_env();
        let git = Git::new(self.deadline, &env);
        let list = |options: &[&str]| {
            let mut args = vec!["ls-files", "-z"];
            args.extend_from_slice(options);
            args.push("--");
            args.extend(specs.iter().map(String::as_str));
            git.run(&args, top, Call::CHECKED)
        };
        let output = match list(&["--with-tree=HEAD"]) {
            // Before the first commit there is only the index.
            Err(Error::Failed(_)) if !self.has_head(top)? => list(&[]),
            output => output,
        }?;
        let found: Vec<&str> = decode(&output.stdout)?.split('\0').collect();
        let mut tracked = paths.to_vec();
        tracked.retain(|path| {
            found
                .iter()
                .any(|name| at_or_below(name, path, ignore_case))
        });
        Ok(tracked)
    }

    /// Those of `paths`, relative to `top`, that Git ignores. A path ending
    /// in a slash is asked about as a directory, also when nothing is there.
    /// One that is tracked is never ignored, and one beyond a symlink is an
    /// error.
    pub fn ignored_among<'p>(&self, top: &str, paths: &[&'p str]) -> Result<Vec<&'p str>, Error> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let args = [&["check-ignore", "--"], paths].concat();
        let env = self.plain_env();
        let git = Git::new(self.deadline, &env);
        let output = git.ask_text(&args, top)?.unwrap_or_default();
        let mut ignored = paths.to_vec();
        ignored.retain(|path| output.lines().any(|line| line == *path));
        Ok(ignored)
    }

    /// The runner's environment without [`PATHSPEC_MODES`].
    fn plain_env(&self) -> Vec<(OsString, OsString)> {
        let mut env = self.env.to_vec();
        env.retain(|(key, _)| !PATHSPEC_MODES.iter().any(|mode| key == mode));
        env
    }
}

fn at_or_below(name: &str, path: &str, ignore_case: bool) -> bool {
    let path = path.trim_end_matches('/');
    let Some((start, rest)) = name.split_at_checked(path.len()) else {
        return false;
    };
    let same = if ignore_case {
        start.eq_ignore_ascii_case(path)
    } else {
        start == path
    };
    same && (rest.is_empty() || rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::git::fixture::Fixture;

    const ASKED: [&str; 3] = ["GEMINI.md", ".codex/", ".claude/settings.local.json"];

    /// A repository whose index holds `files`, in which case matters.
    fn holding(files: &[&str]) -> Fixture {
        let fx = Fixture::repo();
        fx.setup(&["config", "core.ignoreCase", "false"]);
        for file in files {
            let path = fx.dir.at(file);
            fs::create_dir_all(crate::base::posix_path::dirname(&path)).unwrap();
            fs::write(&path, "x\n").unwrap();
            fx.setup(&["add", "-f", file]);
        }
        fx
    }

    /// Deletes the tree object that `name` names.
    fn remove_tree(fx: &Fixture, name: &str) {
        let args = ["rev-parse", name];
        let tree = fx.git().out(&args, fx.path(), Call::CHECKED).unwrap();
        let (dir, rest) = tree.split_at(2);
        fs::remove_file(fx.dir.at(&format!(".git/objects/{dir}/{rest}"))).unwrap();
    }

    fn tracked(fx: &Fixture) -> Vec<&'static str> {
        fx.git().tracked_among(fx.path(), &ASKED).unwrap()
    }

    #[test]
    fn what_the_index_or_head_has_is_tracked() {
        let fx = holding(&["GEMINI.md", ".codex/rules/x", ".codexx", "sub/.claude/a"]);
        assert_eq!(tracked(&fx), ["GEMINI.md", ".codex/"]);
        fx.commit();
        fx.setup(&["rm", "-q", "-r", "--cached", "GEMINI.md", ".codex"]);
        assert_eq!(tracked(&fx), ["GEMINI.md", ".codex/"]);
        fx.commit();
        assert!(tracked(&fx).is_empty());
    }

    #[test]
    fn a_name_that_only_starts_alike_is_another() {
        let fx = holding(&[".codexx/a"]);
        let found = fx.git().tracked_among(fx.path(), &[".codex", ".codexx"]);
        assert_eq!(found.unwrap(), [".codexx"]);
    }

    #[test]
    fn case_matters_unless_the_file_system_ignores_it() {
        let fx = holding(&["Gemini.md", ".CODEX/x"]);
        fx.commit();
        assert!(tracked(&fx).is_empty());
        fx.setup(&["config", "core.ignoreCase", "true"]);
        assert_eq!(tracked(&fx), ["GEMINI.md", ".codex/"]);
    }

    #[test]
    fn a_name_is_no_pattern_whatever_the_environment_says() {
        let mut fx = holding(&["aXb", "GEMINI.md"]);
        fx.commit();
        for variable in ["GIT_GLOB_PATHSPECS", "GIT_LITERAL_PATHSPECS"] {
            fx.set_env(variable, "1");
            let found = fx.git().tracked_among(fx.path(), &["a*b", "GEMINI.md"]);
            assert_eq!(found.unwrap(), ["GEMINI.md"], "{variable}");
            fx.env.retain(|(key, _)| key != variable);
        }
    }

    #[test]
    fn an_index_or_a_head_that_does_not_read_is_an_error() {
        let fx = holding(&["a"]);
        fx.commit();
        remove_tree(&fx, "HEAD^{tree}");
        assert!(fx.git().tracked_among(fx.path(), &ASKED).is_err());
        let fx = holding(&[]);
        fs::write(fx.dir.at(".git/index"), "not an index\n").unwrap();
        assert!(fx.git().tracked_among(fx.path(), &ASKED).is_err());
    }

    #[test]
    fn names_and_directories_are_ignored_apart() {
        let fx = Fixture::repo();
        let ignored = || fx.git().ignored_among(fx.path(), &ASKED).unwrap();
        fs::write(fx.dir.at(".gitignore"), "/.claude/\n!/GEMINI.md\n").unwrap();
        fs::write(fx.dir.at(".git/info/exclude"), "/GEMINI.md\n/.codex/\n").unwrap();
        // The project's own rules win over info/exclude.
        assert_eq!(ignored(), [".codex/", ".claude/settings.local.json"]);
        fs::write(fx.dir.at(".gitignore"), "").unwrap();
        assert_eq!(ignored(), ["GEMINI.md", ".codex/"]);
    }

    #[test]
    fn a_path_git_cannot_check_is_an_error_not_a_no() {
        let fx = Fixture::repo();
        symlink(fx.path(), fx.dir.at(".claude")).unwrap();
        assert!(fx.git().ignored_among(fx.path(), &ASKED).is_err());
        assert_eq!(
            fx.git().ignored_among(fx.path(), &[]).unwrap(),
            [] as [&str; 0]
        );
    }
}

//! What Git makes of a path in a worktree: whether the project has it, and
//! with what text in it, and whether it is ignored.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use memchr::memmem;

use super::run::{Call, Error, Git, decode, failed};
use crate::base::posix_path::{below, join};

/// The paths in `git status --porcelain -z`, without the sources of
/// renames and copies.
pub fn status_paths(data: &[u8]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut fields = data.split(|&b| b == 0);
    while let Some(entry) = fields.next() {
        if entry.len() <= 3 {
            continue;
        }
        paths.push(String::from_utf8_lossy(&entry[3..]).into_owned());
        if entry[..2].iter().any(|&b| b == b'R' || b == b'C') {
            fields.next();
        }
    }
    paths
}

/// A directory in a worktree, or a symlink to one, and the files in it. The
/// paths are relative to the worktree's root.
#[derive(Debug)]
pub struct Directory {
    pub path: String,
    /// Whether any of its files is in the index. HEAD does not count, unlike
    /// for [`Git::tracked_among`].
    pub tracked: bool,
    /// Those that are not; the path itself for a symlink.
    pub untracked: Vec<String>,
}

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
        self.tracked_by(top, paths, paths, at_or_below)
    }

    /// Those of `files`, relative to the worktree's root `top` and each in
    /// one of the directories `dirs`, that the project has as files: in the
    /// index or at HEAD. Case counts as for [`Git::tracked_among`].
    pub fn tracked_files<'p>(
        &self,
        top: &str,
        dirs: &[&str],
        files: &[&'p str],
    ) -> Result<Vec<&'p str>, Error> {
        self.tracked_by(top, dirs, files, |name, file, ignore_case| {
            name == file || ignore_case && name.eq_ignore_ascii_case(file)
        })
    }

    /// Those of `asked` that are `by` a name in the index or at HEAD at or
    /// below `paths`, given the name, the one asked about and whether to
    /// ignore case.
    fn tracked_by<'p>(
        &self,
        top: &str,
        paths: &[&str],
        asked: &[&'p str],
        by: impl Fn(&str, &str, bool) -> bool,
    ) -> Result<Vec<&'p str>, Error> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        // In any case: which case counts is asked only where a name is found.
        let specs: Vec<String> = paths.iter().map(|path| in_any_case(path)).collect();
        let list = |options: &[&str]| {
            let mut args = vec!["ls-files", "-z"];
            args.extend_from_slice(options);
            args.push("--");
            args.extend(specs.iter().map(String::as_str));
            self.run(&args, top, Call::CHECKED)
        };
        let output = match list(&["--with-tree=HEAD"]) {
            // Before the first commit there is only the index.
            Err(Error::Failed(_)) if !self.has_head(top)? => list(&[]),
            output => output,
        }?;
        if output.stdout.is_empty() {
            return Ok(Vec::new());
        }
        let ignore_case = self.ignore_case(top)?;
        let found: Vec<&str> = decode(&output.stdout)?.split_terminator('\0').collect();
        let mut tracked = asked.to_vec();
        tracked.retain(|path| found.iter().any(|name| by(name, path, ignore_case)));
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
        let output = self.ask_text(&args, top)?.unwrap_or_default();
        let mut ignored = paths.to_vec();
        ignored.retain(|path| output.lines().any(|line| line == *path));
        Ok(ignored)
    }

    /// The files at `path` or below it, in any case, whose content in the
    /// index or at HEAD of the worktree at `top` is as `wanted` says, which for
    /// a symlink gets where it leads. One that Git cannot read is an error.
    pub fn committed_with(
        &self,
        top: &str,
        path: &str,
        wanted: impl Fn(&[u8]) -> bool,
    ) -> Result<Vec<String>, Error> {
        let spec = in_any_case(path);
        let listed = |args: &[&str]| -> Result<String, Error> {
            let args = [args, &["-z", "--", &spec]].concat();
            Ok(decode(&self.run(&args, top, Call::CHECKED)?.stdout)?.to_owned())
        };
        let mut blobs = BTreeSet::new();
        // Neither a submodule's commit, which is not in this repository, nor
        // a file that HEAD does not have.
        let mut add = |mode: &str, id: &str, name: &str| {
            if !matches!(mode, "160000" | "000000") {
                blobs.insert((name.to_owned(), id.to_owned()));
            }
        };
        let index = listed(&["ls-files", "--stage"])?;
        for entry in index.split_terminator('\0') {
            // The mode, the ID and the stage, then the name.
            if let Some((entry, name)) = entry.split_once('\t')
                && let [mode, id, _] = entry.split(' ').collect::<Vec<_>>()[..]
            {
                add(mode, id, name);
            }
        }
        // What HEAD has otherwise than the index.
        let head = match listed(&["diff-index", "--cached", "--no-abbrev", "HEAD"]) {
            // Before the first commit there is only the index.
            Err(Error::Failed(_)) if !self.has_head(top)? => String::new(),
            head => head?,
        };
        let fields: Vec<&str> = head.split_terminator('\0').collect();
        for entry in fields.chunks_exact(2) {
            // Both modes, both IDs and the state, then the name.
            let old: Vec<&str> = entry[0].trim_start_matches(':').split(' ').collect();
            if let [mode, _, id, ..] = old[..] {
                add(mode, id, entry[1]);
            }
        }
        let ids = blobs.iter().map(|(_, id)| id.clone());
        let held = self.blobs(top, ids, None, |blob| blob.map(&wanted))?;
        let mut found = Vec::new();
        for ((name, id), held) in blobs.into_iter().zip(held) {
            match held {
                Some(true) => found.push(name),
                Some(false) => {}
                None => return Err(Error::Failed(format!("Git cannot read {id}, {name}"))),
            }
        }
        // One that the index and HEAD both have, side by side here.
        found.dedup();
        Ok(found)
    }

    /// The directories of the name `name` that hold a file, in order,
    /// wherever they are in the worktree at `top`: also where Git ignores
    /// them, but not in another repository or worktree below it. What may not
    /// be read is passed over.
    pub fn directories(&self, top: &str, name: &str) -> Result<Vec<Directory>, Error> {
        // In any case, which the file system then settles.
        let itself = format!(":(glob,icase)**/{name}");
        let inside = format!("{itself}/**");
        let options = ["ls-files", "-z", "-t", "--cached", "--others", "--"];
        let args = [&options[..], &[&itself, &inside]].concat();
        let output = self.run(&args, top, Call::CHECKED)?;
        let mut found: BTreeMap<String, Directory> = BTreeMap::new();
        let entries = decode(&output.stdout)?.split_terminator('\0');
        // A letter for the state, `?` where it is not tracked.
        for (state, file) in entries.filter_map(|entry| entry.split_once(' ')) {
            let parts = file.split('/');
            let parts = parts.take_while(|part| !part.eq_ignore_ascii_case(name));
            let path = parts.chain([name]).collect::<Vec<_>>().join("/");
            let directory = found.entry(path).or_insert_with_key(|path| Directory {
                path: path.clone(),
                tracked: false,
                untracked: Vec::new(),
            });
            match state {
                "?" => directory.untracked.push(file.to_owned()),
                _ => directory.tracked = true,
            }
        }
        let there = |found: &Directory| Path::new(&join(top, &found.path)).is_dir();
        Ok(found.into_values().filter(there).collect())
    }
}

/// The rule that decides whether Git ignores a path: the file it is in,
/// relative to the worktree for the worktree's own `.gitignore` files, and
/// its pattern, which starts with `!` when it keeps the path from being
/// ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoreRule {
    pub source: String,
    pub pattern: String,
}

impl IgnoreRule {
    /// Whether the rule keeps the path from being ignored.
    pub fn is_negative(&self) -> bool {
        self.pattern.starts_with('!')
    }
}

impl Git<'_> {
    /// The rule that decides each of `paths`, relative to `top`, as
    /// `git check-ignore -v` names it; None for a path that no rule
    /// matches. A path ending in a slash is asked about as a directory, of
    /// which Git names no rule that shows it; without the slash, it names none
    /// while the directory is not there.
    pub fn ignore_rules(
        &self,
        top: &str,
        paths: &[&str],
    ) -> Result<Vec<Option<IgnoreRule>>, Error> {
        let mut input = Vec::new();
        for path in paths {
            input.extend_from_slice(path.as_bytes());
            input.push(0);
        }
        let args = ["check-ignore", "-v", "-n", "-z", "--stdin"];
        let call = Call {
            input: Some(&input),
            ..Call::UNCHECKED
        };
        let output = self.run(&args, top, call)?;
        // 1 when no path is ignored.
        if !matches!(output.code, 0 | 1) {
            return Err(failed(&args, &output));
        }
        // The source, the line number, the pattern and the path of each.
        let fields: Vec<&str> = decode(&output.stdout)?.split('\0').collect();
        if fields.len() != 4 * paths.len() + 1 {
            return Err(Error::Failed(
                "git check-ignore: the answer does not match the paths".to_owned(),
            ));
        }
        Ok(fields
            .chunks_exact(4)
            .map(|rule| {
                (!rule[0].is_empty()).then(|| IgnoreRule {
                    source: rule[0].to_owned(),
                    pattern: rule[2].to_owned(),
                })
            })
            .collect())
    }
}

/// The pathspec of `path` and what is below it, in any case. With a slash at
/// its end, it would match no file or symlink there.
fn in_any_case(path: &str) -> String {
    format!(":(icase){}", path.trim_end_matches('/'))
}

/// The ignore rule for the directory at `path` below that of the rules, which
/// matches nothing else.
pub fn directory_pattern(path: &str) -> String {
    let mut pattern = String::from("/");
    for c in path.chars() {
        if matches!(c, '\\' | '*' | '?' | '[') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern + "/"
}

/// Whether `name` is `path`, which may end in a slash, or below it.
pub fn at_or_below(name: &str, path: &str, ignore_case: bool) -> bool {
    if ignore_case {
        let [name, path] = [name, path].map(str::to_ascii_lowercase);
        return at_or_below(&name, &path, false);
    }
    let path = path.trim_end_matches('/');
    name == path || below(name, path).is_some()
}

/// Whether `text`, which is not empty, is somewhere in `data`.
pub fn holds(data: &[u8], text: &str) -> bool {
    memmem::find(data, text.as_bytes()).is_some()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn a_directory_pattern_escapes_what_is_special() {
        assert_eq!(directory_pattern("a/foo-local"), "/a/foo-local/");
        assert_eq!(directory_pattern(r"a[1]*?\"), r"/a\[1]\*\?\\/");
    }

    #[test]
    fn rename_sources_are_left_out() {
        let data = b"R  new.md\0old.md\0 M a.md\0 R moved.md\0was.md\0?? b c.md\0";
        assert_eq!(status_paths(data), ["new.md", "a.md", "moved.md", "b c.md"]);
        assert!(status_paths(b"").is_empty());
    }
    use crate::git::fixture::Fixture;
    use crate::git::run::PATHSPEC_MODES;

    const ASKED: [&str; 3] = ["GEMINI.md", ".codex/", ".claude/settings.local.json"];

    /// Writes the file `path` in the repository, in directories as it needs.
    fn put(fx: &Fixture, path: &str) {
        let path = fx.dir.at(path);
        fs::create_dir_all(crate::base::posix_path::dirname(&path)).unwrap();
        fs::write(&path, "x\n").unwrap();
    }

    /// A repository whose index holds `files`, in which case matters.
    fn holding(files: &[&str]) -> Fixture {
        let fx = Fixture::repo();
        fx.setup(&["config", "core.ignoreCase", "false"]);
        for file in files {
            put(&fx, file);
            fx.setup(&["add", "-f", file]);
        }
        fx
    }

    /// Deletes the object that `name` names.
    fn remove_object(fx: &Fixture, name: &str) {
        let args = ["rev-parse", name];
        let id = fx.git().out(&args, fx.path(), Call::CHECKED).unwrap();
        let (dir, rest) = id.split_at(2);
        fs::remove_file(fx.dir.at(&format!(".git/objects/{dir}/{rest}"))).unwrap();
    }

    #[test]
    fn what_the_index_and_head_hold_is_read() {
        let fx = Fixture::repo();
        let wanted = |data: &[u8]| holds(data, "/p/foo-local");
        let with = |path| fx.git().committed_with(fx.path(), path, wanted);
        assert_eq!(with("GEMINI.md").unwrap(), [""; 0]);
        fs::create_dir(fx.dir.at(".codex")).unwrap();
        symlink("/p/foo-local/config.md", fx.dir.at("Gemini.md")).unwrap();
        fs::write(fx.dir.at(".codex/a.toml"), "in = '/p/foo-local'\n").unwrap();
        fs::write(fx.dir.at(".codex/b.toml"), "none\n").unwrap();
        fx.setup(&["add", "-f", "."]);
        // Before the first commit, and in another case.
        assert_eq!(with("GEMINI.md").unwrap(), ["Gemini.md"]);
        assert_eq!(with(".codex/").unwrap(), [".codex/a.toml"]);
        fx.commit();
        fx.setup(&["rm", "-q", "--cached", "Gemini.md"]);
        assert_eq!(with("GEMINI.md").unwrap(), ["Gemini.md"]);
        // A commit of another repository, which is not here.
        let module = format!("160000,{},.codex/sub", "1".repeat(40));
        fx.setup(&["update-index", "--add", "--cacheinfo", &module]);
        assert_eq!(with(".codex/").unwrap(), [".codex/a.toml"]);

        // Not known is not taken for none.
        remove_object(&fx, ":.codex/b.toml");
        assert!(with(".codex/").is_err());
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
        fs::write(fx.dir.at(".git/info/exclude"), "/.codex/\n").unwrap();
        for variable in PATHSPEC_MODES {
            fx.set_env(variable, "1");
            let found = fx.git().tracked_among(fx.path(), &["a*b", "GEMINI.md"]);
            assert_eq!(found.unwrap(), ["GEMINI.md"], "{variable}");
            let ignored = fx.git().ignored_among(fx.path(), &[".codex/"]);
            assert_eq!(ignored.unwrap(), [".codex/"], "{variable}");
            fx.env.retain(|(key, _)| key != variable);
        }
    }

    #[test]
    fn an_index_or_a_head_that_does_not_read_is_an_error() {
        let fx = holding(&["a"]);
        fx.commit();
        remove_object(&fx, "HEAD^{tree}");
        assert!(fx.git().tracked_among(fx.path(), &ASKED).is_err());
        let fx = holding(&[]);
        fs::write(fx.dir.at(".git/index"), "not an index\n").unwrap();
        assert!(fx.git().tracked_among(fx.path(), &ASKED).is_err());
    }

    #[test]
    fn directories_are_found_wherever_they_are() {
        let fx = holding(&["both/.codex/a", "tracked/deep/.codex/b/c", "gone/.codex/a"]);
        fs::remove_dir_all(fx.dir.at("gone/.codex")).unwrap();
        fs::write(fx.dir.at(".gitignore"), "ignored/\n").unwrap();
        for path in [".codex/a", "both/.codex/b", "ignored/a b/.codex/a"] {
            put(&fx, path);
        }
        // In a repository of its own, and beside a .git that makes none.
        fx.setup(&["init", "-q", "repo"]);
        for path in ["repo/.codex/a", "broken/.git/x", "broken/.codex/a"] {
            put(&fx, path);
        }
        symlink("../both", fx.dir.at("tracked/.codex")).unwrap();
        // One in another case, where the file system takes it for the same.
        put(&fx, "upper/.CODEX/a");
        // None of these is a directory with a file.
        put(&fx, "file/.codex");
        put(&fx, "other/.codex-x/a");
        fs::create_dir_all(fx.dir.at("empty/.codex")).unwrap();
        symlink("nowhere", fx.dir.at("gone/.codex")).unwrap();
        let found = fx.git().directories(fx.path(), ".codex").unwrap();
        let shown = |dir: Directory| format!("{} {} {:?}", dir.path, dir.tracked, dir.untracked);
        let found: Vec<_> = found.into_iter().map(shown).collect();
        let mut want = vec![
            r#".codex false [".codex/a"]"#,
            r#"both/.codex true ["both/.codex/b"]"#,
            r#"broken/.codex false ["broken/.codex/a"]"#,
            r#"ignored/a b/.codex false ["ignored/a b/.codex/a"]"#,
            r#"tracked/.codex false ["tracked/.codex"]"#,
            "tracked/deep/.codex true []",
        ];
        if Path::new(&fx.dir.at("upper/.codex")).exists() {
            want.push(r#"upper/.codex false ["upper/.CODEX/a"]"#);
        }
        assert_eq!(found, want);
        fs::write(fx.dir.at(".git/index"), "not an index\n").unwrap();
        assert!(fx.git().directories(fx.path(), ".codex").is_err());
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

    #[test]
    fn ignore_rules_name_the_rule_that_decides() {
        let fx = Fixture::repo();
        fs::write(fx.dir.at(".gitignore"), "a/\nb.txt\n!b.txt\n").unwrap();
        // Git names a negation only for a path that is there.
        fs::write(fx.dir.at("b.txt"), "").unwrap();
        let rules = fx
            .git()
            .ignore_rules(fx.path(), &["a/", "b.txt", "c/"])
            .unwrap();
        let rule = |pattern: &str| IgnoreRule {
            source: ".gitignore".to_owned(),
            pattern: pattern.to_owned(),
        };
        assert_eq!(rules[0], Some(rule("a/")));
        assert!(!rule("a/").is_negative());
        assert_eq!(rules[1], Some(rule("!b.txt")));
        assert!(rule("!b.txt").is_negative());
        assert_eq!(rules[2], None);
        // Git fails for a path beyond a symlink, and so does the answer.
        symlink(".", fx.dir.at("link")).unwrap();
        assert!(
            fx.git()
                .ignore_rules(fx.path(), &["a/", "link/a/"])
                .is_err()
        );
    }
}

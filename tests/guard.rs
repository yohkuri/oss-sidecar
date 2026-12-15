//! The guard in a linked checkout: which commits it stops and which it lets
//! go on, run by hand as a hook runs it and from the hooks of real commits.

mod support;

use std::fs;
use std::os::unix::fs::symlink;
use std::process::Command;

use support::executable;
use support::linked::{IDENTITY, Linked, put, told};

const NAME: &str = "holds the sidecar's directory name 'foo-local'";

/// A linked checkout whose link `link` has verified, with one commit.
struct Guarded(Linked);

impl Guarded {
    fn new() -> Guarded {
        let fx = Guarded(Linked::new());
        fx.record(&format!(
            r#"{{"version": 1, "items": [], "store": "{}"}}"#,
            fx.store()
        ));
        fx.write("README.md", "# foo\n");
        fx.git(&["add", "README.md"]);
        fx.git_commit(&["-m", "init"]);
        fx
    }

    fn store(&self) -> String {
        self.0.at("foo-local")
    }

    fn record(&self, text: &str) {
        put(&self.0.at("foo/.git/oss-sidecar/owned.json"), text);
    }

    fn write(&self, path: &str, text: impl AsRef<[u8]>) {
        put(&self.0.at(&format!("foo/{path}")), text);
    }

    fn stage(&self, path: &str, text: impl AsRef<[u8]>) {
        self.write(path, text);
        self.git(&["add", "-f", "--", path]);
    }

    /// Runs Git in the checkout without the guard.
    fn git(&self, args: &[&str]) -> String {
        self.0.git(&[&["-C", "foo"], &IDENTITY[..], args].concat())
    }

    fn git_commit(&self, args: &[&str]) {
        self.git(&[&["commit", "-q"], args].concat());
    }

    /// A branch `name` with a commit that adds `file`, which holds the
    /// sidecar's name; main has gone on since.
    fn branch(&self, name: &str, file: &str) {
        self.git(&["switch", "-q", "-c", name]);
        self.stage(file, "foo-local\n");
        self.git_commit(&["-m", name]);
        self.git(&["switch", "-q", "main"]);
        self.stage("mine.txt", "mine\n");
        self.git_commit(&["-m", "mine"]);
    }

    fn guard(&self, args: &[&str]) -> Command {
        self.0.command("foo", &[&["guard"], args].concat())
    }

    /// What the guard says of a commit that `command` would check, without
    /// the lines' beginning; nothing when it lets the commit go on.
    fn said(&self, command: &mut Command) -> Vec<String> {
        let (code, out, err) = told(command);
        assert_eq!(out, "");
        let start = "oss-sidecar guard: ";
        let lines = err.lines().map(|line| line.strip_prefix(start).unwrap());
        let lines: Vec<String> = lines.map(str::to_owned).collect();
        assert_eq!(code, Some(i32::from(!lines.is_empty())), "{err}");
        lines
    }

    /// The problems in the index, as pre-commit finds them.
    fn found(&self) -> Vec<String> {
        problems(self.said(&mut self.guard(&["pre-commit"])))
    }

    /// The problems in the message `text`, as commit-msg finds them.
    fn found_in(&self, text: impl AsRef<[u8]>) -> Vec<String> {
        problems(self.message(text))
    }

    fn message(&self, text: impl AsRef<[u8]>) -> Vec<String> {
        fs::write(self.0.at("foo/.git/COMMIT_EDITMSG"), text).unwrap();
        self.said(&mut self.guard(&["commit-msg", ".git/COMMIT_EDITMSG"]))
    }

    /// Asserts that pre-commit stops because it cannot check, as `why`
    /// says.
    fn stops(&self, why: &str) {
        let said = self.said(&mut self.guard(&["pre-commit"]));
        assert_eq!(said.len(), 1, "{said:?}");
        let cannot = "pre-commit stopped, since the guard cannot check it: ";
        let told = said[0].strip_prefix(cannot).expect(&said[0]);
        assert!(told.contains(why), "{told}");
    }

    /// `git` in the checkout with the guard in its hooks, as `setup git`
    /// registers it: in the config, or as scripts for an older Git.
    fn hooked(&self, args: &[&str]) -> Command {
        self.hooked_in("foo", args)
    }

    fn hooked_in(&self, worktree: &str, args: &[&str]) -> Command {
        let config = self.0.at("gitconfig");
        if !fs::exists(&config).unwrap() {
            let exe = env!("CARGO_BIN_EXE_oss-sidecar");
            let (code, out, err) = self.0.run("home", &["setup", "git", "--exe", exe]);
            assert_eq!(code, Some(0), "{err}");
            if out.starts_with("[hook ") {
                fs::write(&config, out).unwrap();
            } else {
                let hooks = self.0.at("hooks");
                fs::create_dir(&hooks).unwrap();
                for script in out.trim_end().split("\n\n") {
                    let (name, body) = script.split_once('\n').unwrap();
                    let path = format!("{hooks}/{}", name.strip_prefix("# ").unwrap());
                    executable(&path, &format!("#!/bin/sh\n{body}\n"), 0o755);
                }
                fs::write(&config, format!("[core]\n\thooksPath = {hooks}\n")).unwrap();
            }
        }
        let mut git = self.0.isolated(Command::new("git"));
        git.args([&["-C", worktree], &IDENTITY[..], args].concat())
            .env("GIT_CONFIG_GLOBAL", config);
        git
    }

    /// Runs `args` with the hooks, which must succeed.
    fn passes(&self, args: &[&str]) {
        let (code, _, err) = told(&mut self.hooked(args));
        assert_eq!(code, Some(0), "{args:?}: {err}");
    }

    /// Runs `args` with the hooks, of which `hook` must stop it for `why`.
    fn stopped(&self, args: &[&str], hook: &str, why: &str) {
        let (code, _, err) = told(&mut self.hooked(args));
        assert_ne!(code, Some(0), "{args:?}");
        assert!(err.contains(why), "{err}");
        assert!(err.contains(&format!("{hook} stopped")), "{err}");
    }
}

/// `said` without its last line, which tells what to do.
fn problems(mut said: Vec<String>) -> Vec<String> {
    if let Some(last) = said.pop() {
        assert!(last.contains("stopped: the commit would carry"), "{last}");
        assert!(!said.is_empty());
    }
    said
}

#[test]
fn a_commit_goes_on_when_nothing_is_found() {
    let fx = Guarded::new();
    fx.stage("notes.txt", "nothing to see\n");
    assert!(fx.found().is_empty());
    fx.passes(&["commit", "-q", "-m", "fine"]);
    // What is there already is no matter, nor is its removal.
    fx.stage("old.txt", "foo-local\none\n");
    fx.git_commit(&["-m", "old"]);
    fx.stage("old.txt", "foo-local\ntwo\n");
    fx.passes(&["commit", "-q", "-m", "change"]);
    fx.git(&["rm", "-q", "old.txt"]);
    fx.passes(&["commit", "-q", "-m", "gone"]);
}

#[test]
fn a_commit_that_adds_a_trace_stops() {
    let fx = Guarded::new();
    fx.0.manifest(1, "[guard]\nforbid = [\"plans/\", \"秘密\"]\n");
    let store = fx.store();
    fx.stage("a.txt", format!("see {store}/config.md\n"));
    fx.stage("b.txt", "one\ntwo foo-local\n");
    fx.stage("c d.txt", "read plans/main.md\nこれは秘密\n");
    fx.stage("docs/foo-local.md", "text\n");
    let said = fx.said(&mut fx.guard(&["pre-commit"]));
    assert_eq!(
        said,
        [
            &format!("docs/foo-local.md (path): {NAME}"),
            &format!("a.txt:1: holds the sidecar's path '{store}'"),
            &format!("b.txt:2: {NAME}"),
            "c d.txt:1: holds the forbidden word 'plans/'",
            "c d.txt:2: holds the forbidden word '秘密'",
            "pre-commit stopped: the commit would carry the sidecar's traces into the public \
             repository. Remove them, or, if the directory name is meant to be public, run \
             oss-sidecar link --allow-name",
        ]
    );
    fx.stopped(&["commit", "-q", "-m", "a"], "pre-commit", NAME);
}

#[test]
fn the_path_is_found_from_the_home_directory() {
    let fx = Guarded::new();
    fs::rename(fx.store(), fx.0.at("home/notes")).unwrap();
    let store = fx.0.at("home/notes");
    fx.0.link(&store);
    fx.record(&format!(r#"{{"version": 1, "store": "{store}"}}"#));
    fx.stage("a.txt", "~/notes/config.md\n");
    assert_eq!(fx.found(), ["a.txt:1: holds the sidecar's path '~/notes'"]);
}

#[test]
fn a_link_through_a_symlink_has_two_names() {
    let fx = Guarded::new();
    symlink("foo-local", fx.0.at("shortcut")).unwrap();
    fx.0.link(&fx.0.at("shortcut"));
    fx.stage("a.txt", "foo-local\n");
    fx.stage("b.txt", "shortcut\n");
    let shortcut = "b.txt:1: holds the sidecar's directory name 'shortcut'";
    assert_eq!(fx.found(), [&format!("a.txt:1: {NAME}"), shortcut]);
}

#[test]
fn a_name_allowed_in_the_clone_passes() {
    let fx = Guarded::new();
    fx.git(&["config", "oss-sidecar.allowName", "foo-local"]);
    fx.stage("foo-local.txt", "foo-local\n");
    assert!(fx.found().is_empty());
    let store = fx.store();
    fx.stage("a.txt", &store);
    let want = format!("a.txt:1: holds the sidecar's path '{store}'");
    let said = fx.said(&mut fx.guard(&["pre-commit"]));
    assert_eq!(said[..said.len() - 1], [want]);
    // The path has no exception, so none is named.
    assert!(said[1].ends_with("Remove them"), "{said:?}");
    // Nor does it hold for a word that is forbidden too.
    fx.0.manifest(1, "[guard]\nforbid = [\"foo-local\"]\n");
    let said = fx.said(&mut fx.guard(&["pre-commit"]));
    assert!(
        said[0].contains("the forbidden word 'foo-local'"),
        "{said:?}"
    );
    assert!(said.last().unwrap().ends_with("Remove them"), "{said:?}");
    fx.0.manifest(1, "");
    // The exception is for that name only.
    fx.git(&["config", "oss-sidecar.allowName", "other"]);
    assert_eq!(fx.found().len(), 3);
}

#[test]
fn a_move_adds_its_new_path_and_a_copy_everything() {
    let fx = Guarded::new();
    let lines: String = (0..20).map(|i| format!("line {i}\n")).collect();
    fx.stage("old.txt", format!("{lines}foo-local\n"));
    fx.git_commit(&["-m", "old"]);
    fx.git(&["mv", "old.txt", "new.txt"]);
    assert!(fx.found().is_empty());
    fx.git(&["mv", "new.txt", "foo-local.txt"]);
    assert_eq!(fx.found(), [format!("foo-local.txt (path): {NAME}")]);
    // What the move changes besides, also where Git would take it for binary.
    fx.write(".git/info/attributes", "*.txt -diff\n");
    fx.git(&["mv", "foo-local.txt", "new.txt"]);
    fx.stage("new.txt", format!("{lines}foo-local\nfoo-local\n"));
    assert_eq!(fx.found(), [format!("new.txt:22: {NAME}")]);
    fx.git(&["reset", "-q", "--hard"]);
    fx.stage("copy.txt", format!("{lines}foo-local\n"));
    assert_eq!(fx.found(), [format!("copy.txt:21: {NAME}")]);
}

#[test]
fn nothing_hides_what_a_file_holds() {
    let fx = Guarded::new();
    let store = fx.store();
    fx.stage("plain.txt", format!("{store}\n"));
    fx.stage("tool.bin", format!("\0\n\0{store}\0"));
    symlink(&store, fx.0.at("foo/link")).unwrap();
    fx.git(&["add", "link"]);
    let path = format!("holds the sidecar's path '{store}'");
    let want = [
        format!("link:1: {path}"),
        format!("plain.txt:1: {path}"),
        format!("tool.bin:2: {path}"),
    ];
    assert_eq!(fx.found(), want);
    fx.write(".gitattributes", "* -diff\n");
    fx.write(".git/info/attributes", "*.txt diff=hidden\n");
    let settings = [
        ("diff.hidden.binary", "true"),
        ("diff.hidden.textconv", "true"),
        ("diff.hidden.command", "true"),
        ("diff.default.binary", "true"),
        ("diff.external", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("diff.noprefix", "true"),
        ("diff.orderFile", "/nonexistent"),
        ("diff.relative", "true"),
        ("diff.renames", "copies"),
        ("diff.interHunkContext", "9"),
        ("diff.submodule", "log"),
        ("diff.wordRegex", "."),
        ("color.ui", "always"),
        ("core.bigFileThreshold", "1"),
        ("core.quotePath", "true"),
    ];
    for (key, value) in settings {
        fx.git(&["config", key, value]);
    }
    fs::create_dir(fx.0.at("foo/sub")).unwrap();
    let mut command = fx.guard(&["pre-commit"]);
    command.env("GIT_DIFF_OPTS", "-u3");
    command.env("GIT_EXTERNAL_DIFF", "true");
    command.current_dir(fx.0.at("foo/sub"));
    assert_eq!(problems(fx.said(&mut command)), want);
}

#[test]
fn a_path_that_is_not_utf8_is_checked_as_it_is() {
    let fx = Guarded::new();
    // macOS refuses such a name in the working tree, so only in the index.
    let blob = fx.git(&["rev-parse", "HEAD:README.md"]);
    let entry = [
        format!("100644 {blob}\t").as_bytes(),
        b"caf\xe9/foo-local\0",
    ]
    .concat();
    fs::write(fx.0.at("entry"), entry).unwrap();
    let mut add = fx.0.isolated(Command::new("git"));
    add.args(["-C", "foo", "update-index", "-z", "--index-info"])
        .stdin(fs::File::open(fx.0.at("entry")).unwrap());
    assert_eq!(told(&mut add).0, Some(0));
    assert_eq!(
        fx.found(),
        [format!("caf\u{fffd}/foo-local (path): {NAME}")]
    );
}

#[test]
fn a_submodule_is_checked_by_its_path() {
    let fx = Guarded::new();
    let head = fx.git(&["rev-parse", "HEAD"]);
    let entry = format!("160000,{head},deps/foo-local");
    fx.git(&["config", "diff.ignoreSubmodules", "all"]);
    fx.git(&["update-index", "--add", "--cacheinfo", &entry]);
    assert_eq!(fx.found(), [format!("deps/foo-local (path): {NAME}")]);
    // Not by the line that Git makes up for its commit.
    fx.0.manifest(1, "[guard]\nforbid = [\"project\"]\n");
    // A file that comes after it in the comparison is read as any other.
    fx.stage("e.txt", "Subproject commit\n");
    let want = [
        format!("deps/foo-local (path): {NAME}"),
        "e.txt:1: holds the forbidden word 'project'".to_owned(),
    ];
    assert_eq!(fx.found(), want);
    fx.git_commit(&["-m", "deps"]);
    let entry = format!("160000,{},deps/foo-local", fx.git(&["rev-parse", "HEAD"]));
    fx.git(&["update-index", "--cacheinfo", &entry]);
    assert!(fx.found().is_empty());
}

#[test]
fn the_first_commit_is_checked() {
    let fx = Guarded::new();
    fx.git(&["switch", "-q", "--orphan", "fresh"]);
    fx.stage("a.txt", "foo-local\n");
    assert_eq!(fx.found(), [format!("a.txt:1: {NAME}")]);
}

#[test]
fn replace_refs_do_not_move_the_base() {
    let fx = Guarded::new();
    fx.stage("a.txt", "foo-local\n");
    let tree = fx.git(&["write-tree"]);
    let fake = fx.git(&["commit-tree", &tree, "-p", "HEAD", "-m", "fake"]);
    fx.git(&["replace", "HEAD", &fake]);
    assert_eq!(fx.found(), [format!("a.txt:1: {NAME}")]);
}

#[test]
fn commit_all_is_checked_in_its_temporary_index() {
    let fx = Guarded::new();
    fx.write("README.md", "# foo\nfoo-local\n");
    let why = format!("README.md:2: {NAME}");
    fx.stopped(&["commit", "-q", "-a", "-m", "a"], "pre-commit", &why);
    // Also in another worktree of the clone.
    fx.git(&["worktree", "add", "-q", "../topic"]);
    fs::write(fx.0.at("topic/README.md"), "foo-local\n").unwrap();
    let mut commit = fx.hooked_in("topic", &["commit", "-q", "-a", "-m", "a"]);
    let (code, _, err) = told(&mut commit);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains(&format!("README.md:1: {NAME}")), "{err}");
}

#[test]
fn what_a_later_pre_commit_hook_stages_is_checked() {
    let fx = Guarded::new();
    let mut scripts = fx.hooked(&["config", "core.hooksPath"]);
    if told(&mut scripts).0 == Some(0) {
        return; // With scripts, no other hook runs after the guard's.
    }
    executable(
        &fx.0.at("foo/.git/hooks/pre-commit"),
        "#!/bin/sh\necho foo-local > late.txt\ngit add late.txt\n",
        0o755,
    );
    fx.stage("ok.txt", "fine\n");
    let why = format!("late.txt:1: {NAME}");
    fx.stopped(&["commit", "-q", "-m", "fine"], "commit-msg", &why);
}

#[test]
fn a_message_is_checked_without_its_comments() {
    let fx = Guarded::new();
    let store = fx.store();
    fx.stage("ok.txt", "fine\n");
    let message = format!("see {store}");
    let why = format!("commit message line 1: holds the sidecar's path '{store}'");
    fx.stopped(&["commit", "-q", "-m", &message], "commit-msg", &why);

    assert!(fx.found_in("fix\n\n# On branch foo-local\n").is_empty());
    let line = |n| [format!("commit message line {n}: {NAME}")];
    assert_eq!(fx.found_in("fix\n\nfoo-local\n"), line(3));
    let cut = "------------------------ >8 ------------------------";
    assert!(
        fx.found_in(format!("fix\n# {cut}\n-foo-local\n"))
            .is_empty()
    );
    assert_eq!(fx.found_in(format!("fix\n{cut}\nfoo-local\n")), line(3));

    // The last of the two settings wins, and auto is `#`.
    fx.git(&["config", "core.commentChar", ";"]);
    assert!(fx.found_in("fix\n; foo-local\n").is_empty());
    assert_eq!(fx.found_in("fix\n# foo-local\n"), line(2));
    fx.git(&["config", "core.commentString", "//"]);
    assert!(fx.found_in("fix\n// foo-local\n").is_empty());
    assert_eq!(fx.found_in("fix\n; foo-local\n"), line(2));
    fx.git(&["config", "core.commentString", "auto"]);
    assert!(fx.found_in("fix\n# foo-local\n").is_empty());
}

#[test]
fn a_message_in_another_encoding_stops_only_for_words_that_need_utf8() {
    let fx = Guarded::new();
    let latin1 = b"caf\xe9\nfoo-local\n";
    let want = [format!("commit message line 2: {NAME}")];
    assert_eq!(fx.found_in(latin1), want);
    fx.git(&["config", "i18n.commitEncoding", "ISO-8859-1"]);
    assert_eq!(fx.found_in(latin1), want);
    assert!(fx.message(b"caf\xe9\n").is_empty());

    fx.0.manifest(1, "[guard]\nforbid = [\"privé\"]\n");
    let cannot = "commit-msg stopped, since the guard cannot check it: the commit message is \
                  not in UTF-8 but in ISO-8859-1, so 'privé' cannot be looked for in it";
    let said = fx.message(b"priv\xe9\n");
    assert!(said[0].starts_with(cannot), "{said:?}");
    // What it declares is enough.
    assert_eq!(fx.message("fine\n"), said);
    fx.git(&["config", "--unset", "i18n.commitEncoding"]);
    assert_eq!(fx.message(b"priv\xe9\n").len(), 1);
    let want = ["commit message line 1: holds the forbidden word 'privé'"];
    assert_eq!(fx.found_in("privé\n"), want);
    assert!(fx.message("café\n").is_empty());
}

#[test]
fn a_merge_answers_for_what_is_not_published() {
    let fx = Guarded::new();
    fx.branch("up", "up.txt");
    let merge = ["merge", "-q", "--no-ff", "--no-edit", "up"];
    let why = format!("up.txt:1: {NAME}");
    fx.stopped(&merge, "pre-merge-commit", &why);
    assert_eq!(fx.found(), [why.as_str()]);
    // On a remote that is not the public one, also one whose refs are
    // below the public one's.
    for name in ["private", "origin/private"] {
        let url = "https://github.com/example/private.git";
        fx.git(&["config", &format!("remote.{name}.url"), url]);
        fx.git(&["update-ref", &format!("refs/remotes/{name}/main"), "up"]);
        assert_eq!(fx.found(), [why.as_str()], "{name}");
    }
    fx.git(&["update-ref", "refs/remotes/origin/feature/up", "up"]);
    assert!(fx.found().is_empty());
    // What the merge itself adds still counts.
    fx.stage("evil.txt", "foo-local\n");
    fx.stage("up.txt", "foo-local\nfoo-local\n");
    let want = ["evil.txt:1", "up.txt:2"].map(|place| format!("{place}: {NAME}"));
    assert_eq!(fx.found(), want);
    fx.git(&["merge", "--abort"]);
    fx.passes(&merge);
}

#[test]
fn a_merge_without_a_trace_asks_nothing_about_its_parents() {
    let fx = Guarded::new();
    fx.branch("up", "up.txt");
    fx.git(&["update-ref", "refs/remotes/origin/main", "up"]);
    fx.git(&["merge", "-q", "--no-commit", "up"]);
    let compared = || {
        let calls = fx.0.git_calls(&mut fx.guard(&["pre-commit"]), "$*");
        calls.lines().filter(|call| call.contains(" diff ")).count()
    };
    assert_eq!(compared(), 2);
    fx.stage("up.txt", "fine\n");
    assert_eq!(compared(), 1);

    // Nor about the other parents once nothing is left.
    fx.git(&["merge", "--abort"]);
    fx.git(&["switch", "-q", "-c", "other", "HEAD~1"]);
    fx.stage("other.txt", "other\n");
    fx.git_commit(&["-m", "other"]);
    fx.git(&["update-ref", "refs/remotes/origin/other", "other"]);
    fx.git(&["switch", "-q", "main"]);
    fx.git(&["merge", "-q", "--no-commit", "up", "other"]);
    assert_eq!(compared(), 2);
}

#[test]
fn a_merged_tag_counts_as_its_commit() {
    let fx = Guarded::new();
    fx.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    fx.branch("up", "up.txt");
    fx.git(&["tag", "-a", "-m", "release", "v1", "up"]);
    fx.git(&["merge", "-q", "--no-ff", "--no-commit", "v1"]);
    assert_eq!(fx.found(), [format!("up.txt:1: {NAME}")]);
    fx.git(&["update-ref", "refs/remotes/origin/main", "up"]);
    assert!(fx.found().is_empty());
}

#[test]
fn a_merge_that_only_the_environment_names_exempts_nothing() {
    let fx = Guarded::new();
    fx.branch("up", "up.txt");
    fx.git(&["update-ref", "refs/remotes/origin/main", "up"]);
    fx.git(&["checkout", "up", "--", "up.txt"]);
    let head = format!("GITHEAD_{}", fx.git(&["rev-parse", "up"]));
    let mut command = fx.guard(&["pre-commit"]);
    let said = fx.said(command.env(&head, "up"));
    assert_eq!(problems(said), [format!("up.txt:1: {NAME}")]);
    // As Git names it for a merge.
    let mut command = fx.guard(&["pre-merge-commit"]);
    assert!(fx.said(command.env(&head, "up")).is_empty());
}

#[test]
fn a_link_that_cannot_be_verified_stops() {
    let fx = Guarded::new();
    let store = fx.store();
    fx.0.manifest(1, "[");
    fx.stops("the link does not check out: ");
    fx.0.manifest(1, "[guard]\nforbid = \"x\"\n");
    fx.stops("[guard] forbid must be a list");
    fx.0.manifest(1, "");

    let key = "remote.origin.url";
    fx.git(&["config", key, "https://github.com/example/moved.git"]);
    fx.stops("no remote matches github.com/example/foo; run oss-sidecar doctor");
    fx.git(&["config", key, "https://github.com/example/foo.git"]);

    fx.0.link("foo-local");
    fx.stops(&format!(
        "the link names foo-local, but oss-sidecar link verified {store}"
    ));
    fx.0.link(&fx.0.at("home"));
    fx.stops("run oss-sidecar link");
    fx.0.link(&store);

    fx.record("{");
    fx.stops("owned.json: ");
    fx.record(r#"{"version": 1}"#);
    fx.stops(&format!(
        "oss-sidecar link has not verified the link to {store}"
    ));
    fx.git(&["config", "--unset", "oss-sidecar.store"]);
    fx.stops("ownership records remain, but none names the sidecar; run oss-sidecar unlink");
    fs::remove_dir_all(fx.0.at("foo/.git/oss-sidecar")).unwrap();
    fx.stage("a.txt", &store);
    assert!(fx.found().is_empty());
}

#[test]
fn the_path_and_the_name_are_checked_without_a_manifest() {
    let fx = Guarded::new();
    fx.0.manifest(1, "[guard]\nforbid = [\"plans/\"]\n");
    fx.stage("a.txt", "foo-local\nplans/\n");
    assert_eq!(fx.found().len(), 2);
    let store = fx.store();
    fx.stage("b.txt", &store);
    let path = format!("b.txt:1: holds the sidecar's path '{store}'");
    let want = [format!("a.txt:1: {NAME}"), path];
    // An unlink cut off after it removed the link.
    fx.git(&["config", "--unset", "oss-sidecar.store"]);
    assert_eq!(fx.found(), want);
    fx.0.link(&fx.store());
    // A sidecar that is gone, as on a volume that is not mounted.
    fs::rename(fx.store(), fx.0.at("away")).unwrap();
    assert_eq!(fx.found(), want);
}

#[test]
fn a_checkout_path_with_a_line_break_stops() {
    let fx = Guarded::new();
    fs::rename(fx.0.at("foo"), fx.0.at("my\nfoo")).unwrap();
    let mut command = fx.0.command("my\nfoo", &["guard", "pre-commit"]);
    let said = fx.said(&mut command);
    assert!(said[0].contains("does one hold a line break?"), "{said:?}");
}

#[test]
fn a_bare_repository_passes_and_no_repository_stops() {
    let fx = Guarded::new();
    fx.git(&["clone", "-q", "--bare", ".", "../bare.git"]);
    let guard = ["guard", "pre-commit"];
    assert!(fx.said(&mut fx.0.command("bare.git", &guard)).is_empty());
    assert_eq!(fx.said(&mut fx.0.command("home", &guard)).len(), 1);
}

#[test]
fn a_hook_it_does_not_know_is_a_usage_error() {
    let fx = Guarded::new();
    for args in [&["post-commit"][..], &[]] {
        let (code, out, err) = told(&mut fx.guard(args));
        assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
    }
    let said = fx.said(&mut fx.guard(&["commit-msg"]));
    assert!(said[0].ends_with("Git named no message file"), "{said:?}");
    let said = fx.said(&mut fx.guard(&["pre-push", "--x", "/url"]));
    assert!(said[0].ends_with("checks no push yet"), "{said:?}");
}

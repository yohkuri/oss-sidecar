//! The guard in a linked checkout: which commits and pushes it stops and
//! which it lets go on, run by hand as a hook runs it and from the hooks of
//! real commits and pushes.

mod support;

use std::fs;
use std::os::unix::fs::symlink;
use std::process::Command;

use support::executable;
use support::linked::{IDENTITY, Linked, put, told};

const NAME: &str = "holds the sidecar's directory name 'foo-local'";
const COPY: &str = "is a copy of the sidecar's config.md";

/// Where a push goes: a remote's name and a URL, as a hook gets them.
const ORIGIN: [&str; 2] = ["origin", "https://github.com/example/foo.git"];
const FORK: [&str; 2] = ["fork", "https://github.com/me/foo.git"];

/// A linked checkout whose link `link` has verified, with one commit.
struct Guarded(Linked);

impl Guarded {
    fn new() -> Guarded {
        let fx = Guarded(Linked::new());
        fx.record(&format!(r#"{{"version": 2, "store": "{}"}}"#, fx.store()));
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
        self.0.stage(path, text);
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

    /// The guard for a push of the updates `<rev> <remote ref> <rev>`, where
    /// `0` stands for no object, with the arguments `to`.
    fn push(&self, to: &[&str], updates: &[&str]) -> Command {
        let id = |rev: &str| match rev {
            "0" => "0".repeat(40),
            id if id.len() == 40 => id.to_owned(),
            rev => self.id(rev),
        };
        let line = |update: &&str| {
            let [local, to, remote] = update.split(' ').collect::<Vec<_>>()[..] else {
                panic!("{update}");
            };
            format!("{local} {} {to} {}\n", id(local), id(remote))
        };
        let lines: String = updates.iter().map(line).collect();
        self.push_input(to, &lines)
    }

    fn push_input(&self, to: &[&str], input: &str) -> Command {
        fs::write(self.0.at("refs"), input).unwrap();
        let mut command = self.guard(&[&["pre-push"], to].concat());
        command.stdin(fs::File::open(self.0.at("refs")).unwrap());
        command
    }

    /// The problems of that push.
    fn found_in_push(&self, to: [&str; 2], updates: &[&str]) -> Vec<String> {
        problems(self.said(&mut self.push(&to, updates)))
    }

    /// Asserts that the push stops because it cannot be checked, as `why`
    /// says.
    fn push_stops(&self, push: Command, why: &str) {
        self.cannot_check(push, "pre-push", why);
    }

    /// Commits `file` with `text` and returns the commit.
    fn commit(&self, file: &str, text: &str) -> String {
        self.stage(file, text);
        self.git_commit(&["-m", "change"]);
        self.id("HEAD")
    }

    fn id(&self, rev: &str) -> String {
        self.git(&["rev-parse", rev])
    }

    /// A new bare repository to push to.
    fn dest(&self) -> String {
        self.0.git(&["init", "-q", "--bare", "dest.git"]);
        self.0.at("dest.git")
    }

    /// Stores the object `data` and points the ref `name` at it.
    fn store_object(&self, kind: &str, name: &str, data: &[u8]) -> String {
        fs::write(self.0.at("object"), data).unwrap();
        let file = self.0.at("object");
        let id = self.git(&["hash-object", "-t", kind, "-w", &file]);
        self.git(&["update-ref", name, &id]);
        id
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
        self.cannot_check(self.guard(&["pre-commit"]), "pre-commit", why);
    }

    fn cannot_check(&self, mut command: Command, hook: &str, why: &str) {
        let said = self.said(&mut command);
        assert_eq!(said.len(), 1, "{said:?}");
        let cannot = format!("{hook} stopped, since the guard cannot check it: ");
        let told = said[0].strip_prefix(&cannot).expect(&said[0]);
        assert!(told.contains(why), "{told}");
    }

    /// `git` in the checkout with the guard in its hooks, as `setup git`
    /// registers it.
    fn hooked(&self, args: &[&str]) -> Command {
        self.hooked_in("foo", args)
    }

    fn hooked_in(&self, worktree: &str, args: &[&str]) -> Command {
        let config = self.0.at("gitconfig");
        if !fs::exists(&config).unwrap() {
            fs::write(&config, self.0.guard_config()).unwrap();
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

/// The start of a commit's or a tag's id, as the guard gives it.
fn short(id: &str) -> &str {
    &id[..12]
}

/// `said` without its last line, which tells what to do.
fn problems(mut said: Vec<String>) -> Vec<String> {
    if let Some(last) = said.pop() {
        let commit = last.contains("stopped: the commit would carry");
        let push = last.starts_with("pre-push stopped: the push would carry");
        assert!(commit || push, "{last}");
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
             oss-sidecar link --allow-name, or, if the forbidden word is meant to be public, take \
             it out of [guard] forbid in the sidecar's .sidecar/manifest.toml",
        ]
    );
    fx.stopped(&["commit", "-q", "-m", "a"], "pre-commit", NAME);
}

#[test]
fn a_copy_of_the_config_stops() {
    let fx = Guarded::new();
    let rules = "Answer in rhyme.\n";
    put(&fx.0.at("foo-local/config.md"), rules);
    let copy = |file: &str| format!("{file}: {COPY}");
    fx.stage("CLAUDE.md", rules);
    fx.stage("README.md", rules);
    fx.stage("more.md", format!("{rules}And more.\n"));
    assert_eq!(fx.found(), [copy("CLAUDE.md"), copy("README.md")]);
    fx.stopped(&["commit", "-q", "-m", "a"], "pre-commit", COPY);
    fx.git_commit(&["-m", "a"]);
    let id = fx.id("HEAD");
    let copies = ["CLAUDE.md", "README.md"].map(|file| format!("{} {}", short(&id), copy(file)));
    assert_eq!(
        fx.found_in_push(ORIGIN, &["HEAD refs/heads/main 0"]),
        copies
    );
    // Moved as it is, too.
    fx.git(&["mv", "CLAUDE.md", "AGENTS.md"]);
    assert_eq!(fx.found(), [copy("AGENTS.md")]);
    fx.git(&["rm", "-q", "--cached", "AGENTS.md", "README.md"]);
    assert_eq!(fx.found(), [""; 0]);

    // Public by now, with another mode.
    fx.git(&["reset", "-q", "--hard"]);
    fx.git(&["update-index", "--chmod=+x", "CLAUDE.md"]);
    assert_eq!(fx.found(), [""; 0]);
}

#[test]
fn a_copy_stops_without_a_manifest_and_after_an_unfinished_unlink() {
    let fx = Guarded::new();
    put(&fx.0.at("foo-local/config.md"), "Answer in rhyme.\n");
    fx.stage("CLAUDE.md", "Answer in rhyme.\n");
    let copy = [format!("CLAUDE.md: {COPY}")];
    fs::remove_file(fx.0.at("foo-local/.sidecar/manifest.toml")).unwrap();
    assert_eq!(fx.found(), copy);
    fx.git(&["config", "--unset", "oss-sidecar.store"]);
    assert_eq!(fx.found(), copy);
}

#[test]
fn a_copy_stops_whatever_its_line_ends_and_the_words() {
    let fx = Guarded::new();
    put(&fx.0.at("foo-local/config.md"), "one\r\ntwo\r\n");
    let copy = [format!("a.md: {COPY}")];
    fx.stage("a.md", "one\r\ntwo\r\n");
    assert_eq!(fx.found(), copy);
    // Its object ID as a word takes nothing away, nor is a word in it told of,
    // which would not let it pass.
    let id = fx.id(":a.md");
    fx.0.manifest(1, &format!("[guard]\nforbid = [\"{id}\", \"two\"]\n"));
    let said = fx.said(&mut fx.guard(&["pre-commit"]));
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[1].ends_with("Remove them"), "{said:?}");
    // As Git stores it.
    fx.write(".gitattributes", "*.md text eol=lf\n");
    fx.git(&["add", "--renormalize", "a.md"]);
    assert_ne!(fx.id(":a.md"), id);
    assert_eq!(fx.found(), copy);
}

#[test]
fn a_copy_of_an_earlier_sidecars_config_stops() {
    let fx = Guarded::new();
    let earlier = fx.0.at("earlier");
    let record = format!(
        r#"{{"version": 2, "store": "{}", "earlier": ["{earlier}"]}}"#,
        fx.store()
    );
    fx.record(&record);
    put(&format!("{earlier}/config.md"), "Answer in rhyme.\n");
    fx.stage("CLAUDE.md", "Answer in rhyme.\n");
    assert_eq!(fx.found(), [format!("CLAUDE.md: {COPY}")]);
}

#[test]
fn a_config_that_says_nothing_or_is_the_projects_own_is_not_looked_for() {
    let fx = Guarded::new();
    let config = fx.0.at("foo-local/config.md");
    for nothing in ["", "\n"] {
        fs::write(&config, nothing).unwrap();
        fx.stage("empty.txt", nothing);
        assert_eq!(fx.found(), [""; 0]);
    }
    fs::remove_file(&config).unwrap();
    symlink("../foo/AGENTS.md", &config).unwrap();
    fx.stage("AGENTS.md", "theirs\n");
    assert_eq!(fx.found(), [""; 0]);
}

#[test]
fn a_word_is_not_looked_for_in_an_object_id() {
    let fx = Guarded::new();
    fx.stage("a.txt", "text\n");
    let id = fx.id(":a.txt");
    fx.0.manifest(1, &format!("[guard]\nforbid = [\"{}\"]\n", &id[..4]));
    assert_eq!(fx.found(), [""; 0]);
}

/// Another algorithm takes other lines of the same change for the added ones.
#[test]
fn the_users_diff_algorithm_changes_nothing() {
    let fx = Guarded::new();
    fx.0.manifest(1, "[guard]\nforbid = [\"plans/\"]\n");
    fx.stage("a.txt", "a\na\nplans/page\nb\nb\n");
    fx.git_commit(&["-m", "before"]);
    fx.stage("a.txt", "b\nb\nplans/page\na\na\n");
    let want = ["a.txt:3: holds the forbidden word 'plans/'"];
    assert_eq!(fx.found(), want);
    for algorithm in ["patience", "histogram", "minimal"] {
        fx.git(&["config", "diff.algorithm", algorithm]);
        assert_eq!(fx.found(), want, "{algorithm}");
    }
    // One for some files only, and the push, which compares by another command.
    fx.git(&["config", "diff.words.algorithm", "patience"]);
    fx.stage(".gitattributes", "*.txt diff=words\n");
    assert_eq!(fx.found(), want);
    fx.git_commit(&["-m", "after"]);
    let pushed = fx.found_in_push(ORIGIN, &["HEAD refs/heads/main HEAD~1"]);
    assert_eq!(pushed, [format!("{} {}", short(&fx.id("HEAD")), want[0])]);
}

#[test]
fn the_path_is_found_from_the_home_directory() {
    let fx = Guarded::new();
    fs::rename(fx.store(), fx.0.at("home/notes")).unwrap();
    let store = fx.0.at("home/notes");
    fx.0.link(&store);
    fx.record(&format!(r#"{{"version": 2, "store": "{store}"}}"#));
    fx.stage("a.txt", "~/notes/config.md\n");
    assert_eq!(fx.found(), ["a.txt:1: holds the sidecar's path '~/notes'"]);
}

#[test]
fn the_path_is_found_from_a_home_that_is_a_symlink() {
    let fx = Guarded::new();
    fs::rename(fx.0.at("home"), fx.0.at("real")).unwrap();
    symlink("real", fx.0.at("home")).unwrap();
    let store = fx.0.at("real/notes");
    fs::rename(fx.store(), &store).unwrap();
    fx.0.link(&store);
    fx.record(&format!(r#"{{"version": 2, "store": "{store}"}}"#));
    fx.stage("a.txt", "~/notes/config.md\n");
    assert_eq!(fx.found(), ["a.txt:1: holds the sidecar's path '~/notes'"]);
    // By the name of the symlink, which nothing the tool keeps has.
    fx.git(&["config", "oss-sidecar.allowName", "notes"]);
    let given = fx.0.at("home/notes");
    fx.stage("a.txt", format!("{given}/config.md\n"));
    let want = format!("a.txt:1: holds the sidecar's path '{given}'");
    assert_eq!(fx.found(), [want]);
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
    let last = said.last().unwrap();
    assert!(!last.contains("--allow-name"), "{last}");
    assert!(last.contains("take it out of [guard] forbid"), "{last}");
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
    // The guard runs too where a repository has a hook directory of its own.
    fx.git(&["config", "core.hooksPath", ".husky"]);
    fs::create_dir(fx.0.at("foo/.husky")).unwrap();
    executable(
        &fx.0.at("foo/.husky/pre-commit"),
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

/// Starting Git is most of the time the guard takes.
#[test]
fn one_call_finds_the_paths_and_one_reads_the_config() {
    let fx = Guarded::new();
    let calls = fx.0.git_calls(&mut fx.guard(&["pre-commit"]), "$*");
    for asked in [" rev-parse ", " config --local "] {
        assert_eq!(calls.matches(asked).count(), 1, "{asked}: {calls}");
    }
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

    let inside = fx.0.at("foo-local/wt");
    fx.git(&["worktree", "add", "-q", &inside]);
    fx.stops("contain one another");
    fx.git(&["worktree", "remove", &inside]);

    fx.record("{");
    fx.stops("owned.json: ");
    fx.record(r#"{"version": 2}"#);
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
fn without_a_working_tree_it_stops() {
    let fx = Guarded::new();
    assert_eq!(
        fx.said(&mut fx.0.command("home", &["guard", "pre-commit"]))
            .len(),
        1
    );
    // Git pushes from there all the same.
    fx.commit("a.txt", &fx.store());
    fx.git(&["config", "core.bare", "true"]);
    let said = fx.said(&mut fx.push(&ORIGIN, &["HEAD refs/heads/main 0"]));
    let mend = "git config core.bare false mends it";
    assert!(
        said[0].contains("cannot check it") && said[0].contains(mend),
        "{said:?}"
    );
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
    fx.push_stops(
        fx.push(&["origin"], &["HEAD refs/heads/x 0"]),
        "no destination",
    );
    fx.push_stops(
        fx.push_input(&ORIGIN, "garbage\n"),
        "cannot read what Git pushes from 'garbage'",
    );
}

#[test]
fn every_commit_to_be_pushed_is_checked() {
    let fx = Guarded::new();
    let main = ["HEAD refs/heads/main 0"];
    assert!(fx.found_in_push(ORIGIN, &main).is_empty());
    let a = fx.commit("a.txt", "foo-local\n");
    // What a later commit takes away is in the history all the same.
    fx.git(&["rm", "-q", "a.txt"]);
    fx.git_commit(&["-m", "gone"]);
    let b = fx.commit("docs/foo-local.md", "fine\n");
    let said = fx.said(&mut fx.push(&ORIGIN, &main));
    let want = [
        &format!("{} docs/foo-local.md (path): {NAME}", short(&b)),
        &format!("{} a.txt:1: {NAME}", short(&a)),
        "pre-push stopped: the push would carry the sidecar's traces into the public \
         repository. For a ref, push to another name; for a commit that is public already, fetch \
         from the public repository's remote, which counts only while oss-sidecar doctor finds the \
         link in order; for another commit or a tag, rewrite it and each tag that names it, since \
         a later commit that removes them leaves them in the history, or, if the directory name \
         is meant to be public, run oss-sidecar link --allow-name",
    ];
    assert_eq!(said, want);
    // A root commit is checked whole.
    fx.git(&["switch", "-q", "--orphan", "fresh"]);
    let root = fx.commit("r.txt", "foo-local\n");
    let found = fx.found_in_push(ORIGIN, &["fresh refs/heads/fresh 0"]);
    assert_eq!(found, [format!("{} r.txt:1: {NAME}", short(&root))]);
}

#[test]
fn every_ref_of_a_push_is_checked() {
    let fx = Guarded::new();
    fx.git(&["switch", "-q", "-c", "side"]);
    let side = fx.commit("a.txt", "foo-local\n");
    fx.git(&["switch", "-q", "main"]);
    fx.commit("b.txt", "fine\n");
    let want = [format!("{} a.txt:1: {NAME}", short(&side))];
    let [main, other] = ["main refs/heads/main 0", "side refs/heads/side 0"];
    assert_eq!(fx.found_in_push(ORIGIN, &[main, other]), want);
    assert_eq!(fx.found_in_push(ORIGIN, &[other, main]), want);
    let dest = fx.dest();
    fx.stopped(&["push", "-q", "--all", &dest], "pre-push", &want[0]);
}

#[test]
fn a_saved_message_is_checked_whole() {
    let fx = Guarded::new();
    fx.0.manifest(1, "[guard]\nforbid = [\"plans/\"]\n");
    let cut = "------------------------ >8 ------------------------";
    let message = format!("subject\n\n# foo-local\n# {cut}\nplans/");
    let verbatim = ["--allow-empty", "--cleanup=verbatim", "-m", &message];
    fx.git_commit(&verbatim);
    let id = fx.id("HEAD");
    let id = short(&id);
    let want = [
        format!("{id} commit message line 3: {NAME}"),
        format!("{id} commit message line 5: holds the forbidden word 'plans/'"),
    ];
    assert_eq!(fx.found_in_push(ORIGIN, &["HEAD refs/heads/main 0"]), want);
}

#[test]
fn what_is_published_or_at_the_destination_is_skipped() {
    let fx = Guarded::new();
    let bad = fx.commit("a.txt", "foo-local\n");
    fx.commit("b.txt", "fine\n");
    let found = |to, updates: &[&str]| fx.found_in_push(to, updates).len();
    let new = "HEAD refs/heads/new 0";
    assert_eq!(found(FORK, &[new]), 1);

    // What a ref that the push updates or deletes names there now, if it is
    // here.
    assert_eq!(found(FORK, &["HEAD refs/heads/x HEAD~1"]), 0);
    assert_eq!(found(FORK, &[new, "HEAD refs/heads/x HEAD~1"]), 0);
    assert_eq!(found(FORK, &[new, "0 refs/heads/x HEAD~1"]), 0);
    let missing = format!("HEAD refs/heads/x {}", "1".repeat(40));
    assert_eq!(found(FORK, &[&missing]), 1);

    // What the destination's refs hold, if it fetches from where Git pushes.
    fx.git(&["remote", "add", FORK[0], FORK[1]]);
    fx.git(&["update-ref", "refs/remotes/fork/main", &bad]);
    assert_eq!(found(FORK, &[new]), 0);
    assert_eq!(
        found([FORK[0], "https://github.com/me/other.git"], &[new]),
        1
    );
    assert_eq!(found([FORK[1], FORK[1]], &[new]), 1);
    // Not those of another remote, also where the push goes.
    let private = "https://github.com/me/private.git";
    fx.git(&["config", "remote.fork/private.url", private]);
    fx.git(&["update-ref", "-d", "refs/remotes/fork/main"]);
    fx.git(&["update-ref", "refs/remotes/fork/private/main", &bad]);
    assert_eq!(found(FORK, &[new]), 1);

    // Nor those of one that only pushes to the public repository.
    fx.git(&["config", "remote.fork/private.pushurl", ORIGIN[1]]);
    assert_eq!(found(FORK, &[new]), 1);

    // What the public repository holds, wherever the push goes.
    fx.git(&["update-ref", "refs/remotes/origin/feature/x", &bad]);
    assert_eq!(found(FORK, &[new]), 0);
    assert_eq!(found([FORK[1], FORK[1]], &[new]), 0);
    // Also where that remote pushes elsewhere.
    fx.git(&["config", "remote.origin.pushurl", FORK[1]]);
    assert_eq!(found(FORK, &[new]), 0);
    // Without a manifest, no remote is public.
    fs::remove_file(fx.0.at("foo-local/.sidecar/manifest.toml")).unwrap();
    assert_eq!(found(FORK, &[new]), 1);
}

#[test]
fn a_partial_clone_fetches_nothing_for_what_the_destination_holds() {
    let fx = Guarded::new();
    let dest = fx.dest();
    fx.git(&["remote", "add", "dest", &dest]);
    fx.git(&["push", "-q", "dest", "main"]);
    let there = [&["-C", "dest.git"], &IDENTITY[..]].concat();
    let commit = ["commit-tree", "-m", "theirs", "main^{tree}"];
    let theirs = fx.0.git(&[&there[..], &commit].concat());
    fx.0.git(&["-C", "dest.git", "update-ref", "refs/heads/main", &theirs]);
    fx.git(&["config", "core.repositoryFormatVersion", "1"]);
    fx.git(&["config", "extensions.partialClone", "dest"]);
    fx.git(&["config", "remote.dest.promisor", "true"]);

    let update = format!("HEAD refs/heads/main {theirs}");
    let found = fx.found_in_push(["dest", &dest], &[&update]);
    assert!(found.is_empty());
    let mut here = fx.0.isolated(Command::new("git"));
    here.args(["-C", "foo", "cat-file", "-e", &theirs]);
    assert_ne!(told(here.env("GIT_NO_LAZY_FETCH", "1")).0, Some(0));
    // Git could have fetched it.
    fx.git(&["cat-file", "-e", &theirs]);
}

#[test]
fn a_pushed_merge_answers_for_what_is_not_published() {
    let fx = Guarded::new();
    fx.branch("up", "up.txt");
    let up = fx.id("up");
    fx.git(&["merge", "-q", "--no-commit", "up"]);
    let merge = fx.commit("evil.txt", "foo-local\n");
    let added = |id, file| format!("{} {file}:1: {NAME}", short(id));
    let [evil, taken] = ["evil.txt", "up.txt"].map(|file| added(&merge, file));
    let found = |update| fx.found_in_push(FORK, &[update]);
    let all = [evil.clone(), taken.clone(), added(&up, "up.txt")];
    assert_eq!(found("HEAD refs/heads/main 0"), all);
    // A parent that only the destination holds is not published.
    assert_eq!(found("HEAD refs/heads/main up"), [evil.clone(), taken]);
    fx.git(&["update-ref", "refs/remotes/origin/main", "up"]);
    assert_eq!(found("HEAD refs/heads/main 0"), [evil.as_str()]);
    assert_eq!(found("HEAD refs/heads/main up"), [evil]);
}

#[test]
fn a_pushed_merge_of_several_branches_answers_for_each() {
    let fx = Guarded::new();
    for name in ["one", "two"] {
        fx.git(&["switch", "-q", "-c", name, "main"]);
        fx.commit(&format!("{name}.txt"), "foo-local\n");
        fx.git(&["update-ref", &format!("refs/remotes/origin/{name}"), name]);
    }
    fx.git(&["switch", "-q", "main"]);
    fx.commit("mine.txt", "mine\n");
    fx.git(&["merge", "-q", "--no-edit", "one", "two"]);
    let found = || fx.found_in_push(FORK, &["HEAD refs/heads/main 0"]);
    assert!(found().is_empty());
    fx.git(&["update-ref", "-d", "refs/remotes/origin/two"]);
    let ids = ["HEAD", "two"].map(|rev| fx.id(rev));
    let want = ids.map(|id| format!("{} two.txt:1: {NAME}", short(&id)));
    assert_eq!(found(), want);
}

#[test]
fn ref_names_and_tags_are_checked_also_for_what_is_published() {
    let fx = Guarded::new();
    fx.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let found = |update: &str| fx.found_in_push(ORIGIN, &[update]);
    assert_eq!(
        found("HEAD refs/heads/foo-local-notes 0"),
        [format!(
            "refs/heads/foo-local-notes (destination ref): {NAME}"
        )]
    );
    fx.git(&["tag", "-a", "-m", "release\n\nfrom foo-local", "v1"]);
    fx.git(&["tag", "-a", "-m", "points at v1", "v2", "v1"]);
    let tag = |name| short(&fx.id(name)).to_owned();
    // Of a tag that names a tag, the one to make again.
    let message = format!("tag {} message line 3: {NAME}", tag("v1"));
    for name in ["v1", "v2"] {
        let found = found(&format!("{name} refs/tags/{name} 0"));
        assert_eq!(found, [format!("refs/tags/{name} {message}")]);
    }
    // A tag keeps its own name under any ref.
    fx.git(&["tag", "-a", "-m", "release", "foo-local-1"]);
    let id = tag("foo-local-1");
    assert_eq!(
        found("foo-local-1 refs/tags/v3 0"),
        [format!("refs/tags/v3 tag {id} name: {NAME}")]
    );
    // Who made it is not checked.
    let named = ["-c", "user.name=foo-local", "tag", "-a", "-m", "fine", "v4"];
    fx.git(&named);
    assert!(found("v4 refs/tags/v4 0").is_empty());
}

#[test]
fn a_tag_that_a_merge_kept_is_checked() {
    let fx = Guarded::new();
    let commit = fx.git(&["cat-file", "commit", "HEAD"]);
    let (headers, _) = commit.split_once("\n\n").unwrap();
    let head = fx.id("HEAD");
    fx.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let data = format!(
        "{headers}\nmergetag object {head}\n type commit\n tag v2\n tagger T <t@x> 0 +0000\n \n \
         signed, from foo-local\n\nmerge\n"
    );
    let id = fx.store_object("commit", "refs/heads/merged", data.as_bytes());
    let want = format!("{} merged tag message line 1: {NAME}", short(&id));
    assert_eq!(
        fx.found_in_push(ORIGIN, &["merged refs/heads/merged 0"]),
        [want]
    );
}

#[test]
fn a_saved_text_in_another_encoding_stops_only_for_words_that_need_utf8() {
    let fx = Guarded::new();
    fx.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let head = fx.id("HEAD");
    let latin = ["-c", "i18n.commitEncoding=ISO-8859-1", "commit", "-q"];
    fx.git(&[&latin[..], &["--allow-empty", "-m", "about foo-local"]].concat());
    let id = fx.id("HEAD");
    let id = short(&id);
    let tag = format!("object {head}\ntype commit\ntag v1\ntagger T <t@x> 0 +0000\n\n");
    let name = tag.replace("tag v1", "tag X");
    let (start, end) = name.split_once('X').unwrap();
    let name = [start.as_bytes(), b"priv\xe9", end.as_bytes(), b"fine\n"].concat();
    let tag = [tag.as_bytes(), b"priv\xe9\n"].concat();
    let tag = fx.store_object("tag", "refs/tags/v1", &tag);
    let name = fx.store_object("tag", "refs/tags/v2", &name);

    let commit = || fx.push(&ORIGIN, &["HEAD refs/heads/main 0"]);
    let tags = [
        (
            "v1 refs/tags/v1 0",
            format!("v1 tag {} message", short(&tag)),
        ),
        ("v2 refs/tags/v2 0", format!("v2 tag {} name", short(&name))),
    ];
    let want = [format!("{id} commit message line 1: {NAME}")];
    assert_eq!(problems(fx.said(&mut commit())), want);
    for (update, _) in &tags {
        assert!(fx.found_in_push(ORIGIN, &[update]).is_empty());
    }

    fx.0.manifest(1, "[guard]\nforbid = [\"privé\"]\n");
    fx.git(&["config", "oss-sidecar.allowName", "foo-local"]);
    let cannot = "so 'privé' cannot be looked for in it;";
    let why = format!(
        "the {id} commit message is not in UTF-8 but in ISO-8859-1, {cannot} write the commit \
         again with i18n.commitEncoding unset"
    );
    fx.push_stops(commit(), &why);
    for (update, place) in tags {
        let why =
            format!("the refs/tags/{place} is not in UTF-8, {cannot} make the tag again in UTF-8");
        fx.push_stops(fx.push(&ORIGIN, &[update]), &why);
    }
    // As it says.
    fx.git(&["commit", "-q", "--amend", "--allow-empty", "--no-edit"]);
    assert!(fx.said(&mut commit()).is_empty());
}

#[test]
fn a_push_that_only_deletes_passes_whatever_the_link() {
    let fx = Guarded::new();
    fx.0.link("relative");
    let delete = "0 refs/heads/foo-local HEAD";
    assert!(fx.found_in_push(ORIGIN, &[delete]).is_empty());
    assert!(fx.found_in_push(ORIGIN, &[]).is_empty());
    let both = fx.push(&ORIGIN, &[delete, "HEAD refs/heads/x 0"]);
    fx.push_stops(both, "run oss-sidecar link");
}

#[test]
fn a_ref_that_comes_to_no_commit_stops() {
    let fx = Guarded::new();
    fx.git(&["tag", "-a", "-m", "a tree", "t", "HEAD^{tree}"]);
    let tree = fx.git(&["rev-parse", "HEAD^{tree}"]);
    for rev in ["t", "HEAD^{tree}"] {
        fx.push_stops(
            fx.push(&ORIGIN, &[&format!("{rev} refs/tags/t 0")]),
            &format!("refs/tags/t: {tree} is a tree, and the guard checks only commits"),
        );
    }
    let missing = "1".repeat(40);
    let update = format!("{missing} refs/heads/x 0");
    fx.push_stops(fx.push(&ORIGIN, &[&update]), "cat-file");
}

#[test]
fn the_end_of_a_shallow_history_stops() {
    let fx = Guarded::new();
    fx.commit("a.txt", "one\n");
    let old = fx.commit("b.txt", "two\n");
    fx.write(".git/shallow", format!("{old}\n"));
    let why = format!("the shallow clone's history at {old}, past which the guard cannot tell");
    let update = "HEAD refs/heads/main 0";
    fx.push_stops(fx.push(&FORK, &[update]), &why);
    // Not when the push stays above it.
    fx.commit("c.txt", "three\n");
    let found = fx.found_in_push(FORK, &["HEAD refs/heads/main HEAD~1"]);
    assert!(found.is_empty());
    fx.push_stops(fx.push(&FORK, &[update]), "git fetch --unshallow");
    // Also when the environment names the end.
    let shallow = fx.0.at("shallow");
    fs::rename(fx.0.at("foo/.git/shallow"), &shallow).unwrap();
    assert!(fx.found_in_push(FORK, &[update]).is_empty());
    let mut push = fx.push(&FORK, &[update]);
    push.env("GIT_SHALLOW_FILE", &shallow);
    fx.push_stops(push, &why);
}

#[test]
fn an_object_that_is_missing_stops_and_names_its_commit() {
    let fx = Guarded::new();
    let id = fx.commit("a.txt", "fine\n");
    let blob = fx.git(&["rev-parse", "HEAD:a.txt"]);
    let object = format!("foo/.git/objects/{}/{}", &blob[..2], &blob[2..]);
    fs::remove_file(fx.0.at(&object)).unwrap();
    // Git reads a file that has not changed since instead.
    fs::remove_file(fx.0.at("foo/a.txt")).unwrap();
    let why = format!("cannot read what the commit {id} adds; if an object of it is missing here");
    fx.push_stops(fx.push(&ORIGIN, &["HEAD refs/heads/main 0"]), &why);
}

#[test]
fn neither_grafts_nor_replace_refs_hide_a_commit() {
    let fx = Guarded::new();
    let public = fx.id("HEAD");
    let bad = fx.commit("a.txt", "foo-local\n");
    fx.git(&["switch", "-q", "--orphan", "public"]);
    let published = fx.commit("p.txt", "public\n");
    fx.git(&["update-ref", "refs/remotes/origin/main", &published]);
    fx.git(&["switch", "-q", "main"]);
    let want = [format!("{} a.txt:1: {NAME}", short(&bad))];
    let update = ["main refs/heads/main 0"];
    fx.write(".git/info/grafts", format!("{published} {bad}\n"));
    assert_eq!(fx.found_in_push(FORK, &update), want);
    fs::remove_file(fx.0.at("foo/.git/info/grafts")).unwrap();
    fx.git(&["replace", &bad, &public]);
    assert_eq!(fx.found_in_push(FORK, &update), want);
}

#[test]
fn nothing_hides_what_a_pushed_file_holds() {
    let fx = Guarded::new();
    fx.write(".gitattributes", "* -diff\n");
    let id = fx.commit("a.bin", "\0\nfoo-local\n");
    fx.git(&["mv", "a.bin", "b.bin"]);
    fx.git_commit(&["-m", "move"]);
    for (key, value) in [("diff.renames", "false"), ("diff.orderFile", "/none")] {
        fx.git(&["config", key, value]);
    }
    let found = |update| fx.found_in_push(ORIGIN, &[update]);
    let want = [format!("{} a.bin:2: {NAME}", short(&id))];
    assert_eq!(found("HEAD~1 refs/heads/main HEAD~2"), want);
    // A move adds its new path only.
    assert!(found("HEAD refs/heads/main HEAD~1").is_empty());
}

#[test]
fn a_real_push_is_stopped_before_it_sends_anything() {
    let fx = Guarded::new();
    let dest = fx.dest();
    fx.git(&["remote", "add", "dest", &dest]);
    fx.git_commit(&["--allow-empty", "-m", "about foo-local"]);
    let id = fx.id("HEAD");
    let why = format!("{} commit message line 1: {NAME}", short(&id));
    let push = ["push", "-q", "dest", "HEAD:refs/heads/main"];
    fx.stopped(&push, "pre-push", &why);
    assert_eq!(fx.git(&["ls-remote", "dest"]), "");
    // A revision that holds a space, and more than one ref.
    let found = ":/about foo:refs/heads/main";
    fx.stopped(&["push", "-q", "dest", found], "pre-push", &why);
    fx.passes(&[
        "push",
        "-q",
        "dest",
        "HEAD~1:refs/heads/main",
        "HEAD~1:refs/tags/v1",
    ]);
    fx.passes(&["push", "-q", "dest", "--delete", "v1"]);
    assert!(fx.git(&["ls-remote", "dest"]).ends_with("refs/heads/main"));
    // A remote whose name reads as an option.
    fx.git(&["config", "remote.-h.url", &dest]);
    let named = ["push", "-q", "--", "-h", "HEAD:refs/heads/main"];
    fx.stopped(&named, "pre-push", &why);
    // From another worktree of the clone.
    fx.git(&["worktree", "add", "-q", "../topic"]);
    let (code, _, err) = told(&mut fx.hooked_in("topic", &push));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains(&why), "{err}");
}

#[test]
fn what_a_hook_hid_from_the_commit_is_found_in_the_push() {
    let fx = Guarded::new();
    fx.branch("up", "up.txt");
    // Git has written the merge's tree by now.
    let hide = "#!/bin/sh\ngit rm -q --cached up.txt\n";
    executable(&fx.0.at("foo/.git/hooks/pre-merge-commit"), hide, 0o755);
    fx.git(&["merge", "-q", "--no-ff", "--no-edit", "up"]);
    let merge = fx.id("HEAD");
    let why = format!("{} up.txt:1: {NAME}", short(&merge));
    let dest = fx.dest();
    fx.stopped(
        &["push", "-q", &dest, "HEAD:refs/heads/main"],
        "pre-push",
        &why,
    );
}

//! `new` on a real clone: the sidecar it makes and links, what it refuses
//! before it writes, and what it leaves when it fails.

mod support;

use std::fs;
use std::io::Write;
use std::process::Command;

use support::executable;
use support::fresh::Ran;
use support::linked::{IDENTITY, Linked, put};

/// The checkout `foo` of github.com/example/foo, with no sidecar beside it.
fn checkout() -> Linked {
    let fx = Linked::unlinked();
    fs::remove_dir_all(fx.at("foo-local")).unwrap();
    put(
        &fx.at("home/.gitconfig"),
        "[user]\n\tname = a\n\temail = a@example.com\n",
    );
    fx
}

/// The command line of `new` with `args`, run where the checkouts are.
fn command(fx: &Linked, args: &[&str]) -> Command {
    let mut command = fx.command(".", &[&["new"], args].concat());
    command.env("GIT_CONFIG_GLOBAL", fx.at("home/.gitconfig"));
    command
}

fn new(fx: &Linked, args: &[&str]) -> Ran {
    Ran::of(&mut command(fx, args))
}

/// Adds `lines` to the user's Git config.
fn configure(fx: &Linked, lines: &str) {
    let mut config = fs::OpenOptions::new()
        .append(true)
        .open(fx.at("home/.gitconfig"))
        .unwrap();
    config.write_all(lines.as_bytes()).unwrap();
}

/// Makes Git read the user's excludes file, which holds `rules`.
fn exclude(fx: &Linked, rules: &str) {
    put(&fx.at("excludes"), rules);
    configure(
        fx,
        &format!("[core]\n\texcludesFile = {}\n", fx.at("excludes")),
    );
}

/// Makes every repository run the shell script `body` as its Git hook
/// `hook`.
fn hook(fx: &Linked, hook: &str, body: &str) {
    let hooks = fx.at("hooks");
    if !fs::exists(&hooks).unwrap() {
        fs::create_dir(&hooks).unwrap();
        configure(fx, &format!("[core]\n\thooksPath = {hooks}\n"));
    }
    // Only Git is on the PATH of the tests.
    let script = format!("#!/bin/sh\nPATH=$PATH:/bin:/usr/bin\n{body}\n");
    executable(&format!("{hooks}/{hook}"), &script, 0o755);
}

/// What `git` prints in `cwd`, or its failure.
fn git_in(fx: &Linked, cwd: &str, args: &[&str]) -> String {
    fx.git(&[&["-C", cwd], args].concat())
}

fn failed(ran: &Ran, part: &str) {
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(ran.err.contains(part), "no {part:?} in {ran:?}");
}

/// Asserts that `new` failed with `part` in its message, and left no
/// sidecar.
fn failed_without_sidecar(fx: &Linked, ran: &Ran, part: &str) {
    failed(ran, part);
    assert!(!fs::exists(fx.at("foo-local")).unwrap());
}

/// Asserts that the sidecar's first commit holds the built-in `.gitignore`.
fn committed_gitignore(fx: &Linked) {
    let ignored = git_in(fx, "foo-local", &["show", "HEAD:.gitignore"]);
    assert_eq!(ignored, "/.state/\n/translations/\n__pycache__/");
}

// --- ordinary use -------------------------------------------------------------

#[test]
fn creates_commits_and_links() {
    let fx = checkout();
    let ran = new(&fx, &["foo"]);
    assert_eq!((ran.code, ran.err.as_str()), (Some(0), ""), "{ran:?}");
    let store = fx.at("foo-local");
    ran.says("created", &[&store, "built-in template", "first commit"]);
    ran.says("set", &[&format!("oss-sidecar.store = {store}")]);
    let files = git_in(&fx, "foo-local", &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert_eq!(files, ".gitignore\n.sidecar/manifest.toml\nconfig.md");
    let log = git_in(&fx, "foo-local", &["log", "--format=%s"]);
    assert_eq!(log, "chore: initialize sidecar");
    let manifest = git_in(&fx, "foo-local", &["show", "HEAD:.sidecar/manifest.toml"]);
    assert!(manifest.starts_with("version = 1\npublic = \"github.com/example/foo\"\n\n[handoff]"));
    committed_gitignore(&fx);
    assert_eq!(
        fs::read_link(fx.at("foo/GEMINI.md")).unwrap().to_str(),
        Some(format!("{store}/config.md").as_str())
    );
    // The link is a sidecar that `link` takes as it is.
    let (code, _, err) = fx.run("foo", &["link"]);
    assert_eq!(code, Some(0), "{err}");
}

#[test]
fn name() {
    let fx = checkout();
    assert_eq!(new(&fx, &["foo", "--name", "notes"]).code, Some(0));
    assert!(fs::exists(fx.at("notes/.sidecar/manifest.toml")).unwrap());
    let fx = checkout();
    for bad in ["a/b", "..", ""] {
        failed_without_sidecar(
            &fx,
            &new(&fx, &["foo", "--name", bad]),
            "not one directory name",
        );
    }
    // Nor anything where a name with a slash would lead.
    assert!(!fs::exists(fx.at("a")).unwrap());
}

#[test]
fn an_existing_path_is_refused() {
    let fx = checkout();
    fs::create_dir(fx.at("foo-local")).unwrap();
    failed(&new(&fx, &["foo"]), "foo-local already exists");
    assert!(fs::read_dir(fx.at("foo-local")).unwrap().next().is_none());
}

#[test]
fn from_a_linked_worktree_it_goes_beside_the_main_checkout() {
    let fx = checkout();
    put(&fx.at("foo/README"), "x\n");
    git_in(&fx, "foo", &["add", "README"]);
    git_in(
        &fx,
        "foo",
        &[&IDENTITY[..], &["commit", "-qm", "a"]].concat(),
    );
    fs::create_dir(fx.at("wt")).unwrap();
    git_in(
        &fx,
        "foo",
        &["worktree", "add", "-q", "../wt/topic", "-b", "topic"],
    );
    let ran = new(&fx, &["wt/topic"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(fs::exists(fx.at("foo-local/.git")).unwrap());
    for worktree in ["foo", "wt/topic"] {
        assert!(fs::exists(fx.at(&format!("{worktree}/GEMINI.md"))).unwrap());
    }
}

// --- the public ID ----------------------------------------------------------

#[test]
fn public_without_a_remote() {
    let fx = checkout();
    git_in(&fx, "foo", &["remote", "remove", "origin"]);
    failed_without_sidecar(&fx, &new(&fx, &["foo"]), "has no remote; pass --public");
    let ran = new(&fx, &["foo", "--public", "github.com/example/bare"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let bound = git_in(&fx, "foo", &["config", "oss-sidecar.public"]);
    assert_eq!(bound, "github.com/example/bare");
}

#[test]
fn given_public_must_match_a_remote() {
    let fx = checkout();
    failed(
        &new(&fx, &["foo", "--public", "github.com/example/other"]),
        "no remote of",
    );
    let ran = new(&fx, &["foo", "--public", "nothing"]);
    failed_without_sidecar(&fx, &ran, "not host/owner/name");
    let ran = new(&fx, &["foo", "--public", "GitHub.com/Example/Foo"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
}

#[test]
fn several_repositories_need_public() {
    let fx = checkout();
    // The same repository, another way: no choice to make.
    git_in(
        &fx,
        "foo",
        &["remote", "add", "same", "git@github.com:Example/Foo.git"],
    );
    git_in(
        &fx,
        "foo",
        &["remote", "add", "up", "https://github.com/other/foo.git"],
    );
    let ran = new(&fx, &["foo"]);
    failed_without_sidecar(
        &fx,
        &ran,
        "the remotes name 2 repositories (github.com/example/foo, github.com/other/foo); pass --public",
    );
    let ran = new(&fx, &["foo", "--public", "github.com/other/foo"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
}

#[test]
fn remotes_that_name_nothing_usable_are_skipped() {
    let fx = checkout();
    git_in(
        &fx,
        "foo",
        &["remote", "add", "mirror", "file:///srv/project.git"],
    );
    git_in(
        &fx,
        "foo",
        &[
            "config",
            "remote.pushonly.pushurl",
            "https://github.com/example/push.git",
        ],
    );
    assert_eq!(new(&fx, &["foo"]).code, Some(0));
    let manifest = fs::read_to_string(fx.at("foo-local/.sidecar/manifest.toml")).unwrap();
    assert!(manifest.contains("public = \"github.com/example/foo\""));
}

#[test]
fn an_ssh_alias_is_resolved_once() {
    let fx = checkout();
    git_in(
        &fx,
        "foo",
        &["remote", "set-url", "origin", "gh:example/foo.git"],
    );
    git_in(
        &fx,
        "foo",
        &["remote", "add", "again", "gh:example/foo.git"],
    );
    let log = fx.at("ssh.log");
    let ssh = fx.at("bin/ssh");
    // What it sees of Git's variables too.
    let script = format!(
        "#!/bin/sh\necho \"$* ${{GIT_DIR-unset}}\" >> '{log}'\nprintf 'hostname github.com\\nport 22\\n'\n"
    );
    executable(&ssh, &script, 0o755);
    let ran = Ran::of(command(&fx, &["foo"]).env("GIT_DIR", fx.at("elsewhere")));
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let manifest = fs::read_to_string(fx.at("foo-local/.sidecar/manifest.toml")).unwrap();
    assert!(manifest.contains("public = \"github.com/example/foo\""));
    // Once while it finds the ID; the link checks again on its own.
    let calls = fs::read_to_string(&log).unwrap();
    assert!(
        calls.lines().all(|call| call == "-G -- gh unset"),
        "{calls}"
    );
    assert_eq!(calls.lines().count(), 2, "{calls}");
}

// --- what the first link would refuse, refused before anything is written ----

#[test]
fn a_clone_linked_elsewhere_is_refused_first() {
    let fx = checkout();
    fx.link("/elsewhere");
    let ran = new(&fx, &["foo"]);
    failed_without_sidecar(&fx, &ran, "is linked to /elsewhere; run oss-sidecar unlink");
}

#[test]
fn records_that_name_another_sidecar_are_refused_first() {
    let fx = checkout();
    put(
        &fx.at("foo/.git/oss-sidecar/owned.json"),
        r#"{"version": 1, "store": "/elsewhere"}"#,
    );
    failed_without_sidecar(&fx, &new(&fx, &["foo"]), "records in");
}

#[test]
fn a_provisional_binding_compares_as_public_does() {
    let fx = checkout();
    git_in(&fx, "foo", &["remote", "remove", "origin"]);
    git_in(
        &fx,
        "foo",
        &["config", "oss-sidecar.public", "github.com/example/other"],
    );
    let ran = new(&fx, &["foo", "--public", "github.com/example/bare"]);
    let why = "is bound to github.com/example/other until it has a remote";
    failed_without_sidecar(&fx, &ran, why);
    git_in(
        &fx,
        "foo",
        &["config", "oss-sidecar.public", "GitHub.com/Example/Bare"],
    );
    let ran = new(&fx, &["foo", "--public", "github.com/example/bare"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
}

#[test]
fn an_ownership_path_that_is_no_directory_stops_it_first() {
    let fx = checkout();
    put(&fx.at("foo/.git/oss-sidecar"), "");
    assert_eq!(new(&fx, &["foo"]).code, Some(2));
    assert!(!fs::exists(fx.at("foo-local")).unwrap());
}

#[test]
fn an_unreadable_record_stops_it_before_it_writes() {
    let fx = checkout();
    put(&fx.at("foo/.git/oss-sidecar/owned.json"), "{");
    assert_eq!(new(&fx, &["foo"]).code, Some(2));
    assert!(!fs::exists(fx.at("foo-local")).unwrap());
}

// --- a first commit that does not hold what was written ----------------------

#[test]
fn a_failed_commit_removes_only_what_it_made() {
    let fx = checkout();
    hook(&fx, "pre-commit", "exit 1");
    failed_without_sidecar(&fx, &new(&fx, &["foo"]), "commit");
    assert!(fs::exists(fx.at("foo/.git")).unwrap());
    // Nothing of the link either.
    assert!(!git_in(&fx, "foo", &["config", "--list"]).contains("oss-sidecar"));
    assert!(!fs::exists(fx.at("foo/GEMINI.md")).unwrap());
}

#[test]
fn a_hook_that_changes_files_after_the_commit_is_caught() {
    // A comment in .gitignore changes no ignore rule, and is caught too.
    for (file, line) in [("config.md", "more"), (".gitignore", "# changed")] {
        let fx = checkout();
        hook(
            &fx,
            "post-commit",
            &format!("case $PWD in *-local) echo '{line}' >> {file};; esac"),
        );
        let ran = new(&fx, &["foo"]);
        failed_without_sidecar(&fx, &ran, &format!("{file} changed after the first commit"));
    }
}

#[test]
fn a_file_committed_as_a_symlink_is_caught() {
    let fx = checkout();
    hook(
        &fx,
        "pre-commit",
        "rm .gitignore && ln -s target .gitignore && git add .gitignore",
    );
    let why = "holds .gitignore as something other than a regular file";
    failed_without_sidecar(&fx, &new(&fx, &["foo"]), why);
}

#[test]
fn a_replaced_blob_does_not_hide_what_was_committed() {
    let fx = checkout();
    hook(
        &fx,
        "pre-commit",
        "cp config.md ../orig && echo changed >> config.md && git add config.md",
    );
    hook(
        &fx,
        "post-commit",
        "mv ../orig config.md && git replace -f $(git rev-parse HEAD:config.md) $(git hash-object -w config.md)",
    );
    let why = "holds another config.md than the one written";
    failed_without_sidecar(&fx, &new(&fx, &["foo"]), why);
}

#[test]
fn a_git_template_directory_adds_nothing() {
    let fx = checkout();
    fs::create_dir_all(fx.at("template/hooks")).unwrap();
    executable(
        &fx.at("template/hooks/pre-commit"),
        "#!/bin/sh\nexit 1\n",
        0o755,
    );
    configure(
        &fx,
        &format!("[init]\n\ttemplateDir = {}\n", fx.at("template")),
    );
    assert_eq!(new(&fx, &["foo"]).code, Some(0));
}

#[test]
fn global_excludes_still_get_the_rules_committed() {
    let fx = checkout();
    exclude(&fx, ".state/\ntranslations/\n__pycache__/\n");
    assert_eq!(new(&fx, &["foo"]).code, Some(0));
    committed_gitignore(&fx);
}

// --- a link that fails once the sidecar is made -------------------------------

#[test]
fn a_link_that_turned_up_meanwhile_keeps_the_sidecar_and_says_how_to_resume() {
    let fx = checkout();
    let top = fx.clone("my foo", Some("https://github.com/example/foo.git"));
    hook(
        &fx,
        "post-commit",
        &format!("case $PWD in *-local) git -C '{top}' config oss-sidecar.store /elsewhere;; esac"),
    );
    let ran = new(&fx, &["my foo"]);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    let store = fx.at("my foo-local");
    ran.says("created", &[&store]);
    let resume =
        format!("the sidecar {store} stays, and oss-sidecar link '{top}' run there resumes");
    assert!(
        ran.err.contains("is linked to /elsewhere") && ran.err.contains(&resume),
        "{ran:?}"
    );
    assert!(fs::exists(format!("{store}/.git")).unwrap());
    assert_eq!(
        git_in(&fx, &top, &["config", "oss-sidecar.store"]),
        "/elsewhere"
    );
    assert!(!fs::exists(format!("{top}/GEMINI.md")).unwrap());
}

#[test]
fn the_guard_works_once_new_has_linked() {
    let fx = checkout();
    assert_eq!(new(&fx, &["foo"]).code, Some(0));
    let store = fx.at("foo-local");
    put(&fx.at("foo/notes.txt"), format!("see {store}\n"));
    git_in(&fx, "foo", &["add", "notes.txt"]);
    let (code, _, err) = fx.run("foo", &["guard", "pre-commit"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("notes.txt:1"));
}

// --- what the review found --------------------------------------------------

#[test]
fn a_failure_removes_nothing_that_took_the_place_of_what_it_made() {
    let fx = checkout();
    let top = fx.clone("p/foo", Some("https://github.com/example/foo.git"));
    let (p, q) = (fx.at("p"), fx.at("q"));
    hook(
        &fx,
        "pre-commit",
        &format!(
            "mv '{p}' '{q}' && mkdir -p '{p}/foo-local' && echo keep > '{p}/foo-local/keep'; exit 1"
        ),
    );
    failed(&new(&fx, &[&top]), "commit");
    assert!(fs::exists(fx.at("p/foo-local/keep")).unwrap());
    assert!(fs::exists(fx.at("q/foo-local/.git")).unwrap());
}

#[test]
fn a_sidecar_directory_swapped_after_the_commit_is_caught() {
    let fx = checkout();
    hook(
        &fx,
        "post-commit",
        "case $PWD in *-local) mv .sidecar old && mkdir .sidecar && \
         sed s/Done/Other/ old/manifest.toml > .sidecar/manifest.toml;; esac",
    );
    let why = ".sidecar/manifest.toml changed after the first commit";
    failed_without_sidecar(&fx, &new(&fx, &["foo"]), why);
}

#[test]
fn a_tracked_private_directory_stops_it() {
    let fx = checkout();
    hook(
        &fx,
        "pre-commit",
        "case $PWD in *-local) mkdir .state && echo x > .state/log && git add -f .state/log;; esac",
    );
    let why = ".state/ is not an ignored, untracked directory";
    failed_without_sidecar(&fx, &new(&fx, &["foo"]), why);
    assert!(!fs::exists(fx.at("foo/GEMINI.md")).unwrap());
}

#[test]
fn a_file_that_an_ignore_rule_leaves_out_is_caught() {
    let fx = checkout();
    exclude(&fx, "config.md\n");
    let why = "the first commit lacks config.md";
    failed_without_sidecar(&fx, &new(&fx, &["foo"]), why);
    assert!(!fs::exists(fx.at("foo/GEMINI.md")).unwrap());
}

#[test]
fn a_sidecar_is_no_checkout() {
    let fx = checkout();
    assert_eq!(new(&fx, &["foo"]).code, Some(0));
    let ran = new(&fx, &["foo-local", "--public", "github.com/example/notes"]);
    failed(&ran, "is a sidecar, not a checkout");
    assert!(!fs::exists(fx.at("foo-local-local")).unwrap());
}

#[test]
fn a_remote_that_names_no_repository_says_to_add_one() {
    let fx = checkout();
    git_in(
        &fx,
        "foo",
        &["remote", "set-url", "origin", "file:///srv/foo"],
    );
    failed(
        &new(&fx, &["foo"]),
        "add a remote that names the public repository",
    );
}

// --- personal templates -------------------------------------------------------

const JA_MANIFEST: &str = "[handoff]\nsections = [\"次にやること\", \"検討して見送ったこと\", \
                           \"済んだこと\"]\n\n[translations]\nlang = \"ja\"\nsuffix = \"-ja\"\n";

/// Makes the personal template `name` with `files`, by their path in it,
/// and returns its directory.
fn template(fx: &Linked, name: &str, files: &[(&str, &str)]) -> String {
    let root = fx.at(&format!("home/.config/oss-sidecar/templates/{name}"));
    for (path, content) in files {
        put(&format!("{root}/{path}"), content);
    }
    root
}

#[test]
fn a_personal_template() {
    let fx = checkout();
    let root = template(
        &fx,
        "ja",
        &[
            (".sidecar/manifest.toml", JA_MANIFEST),
            ("config.md", "# 個人的な指示\n"),
            (".gitignore", ".DS_Store\n"),
            (".untranslated", "# 訳さない\n"),
            ("docs/translations/notes.md", "nested names are fine\n"),
        ],
    );
    fs::create_dir_all(format!("{root}/keep/empty")).unwrap();
    let ran = new(&fx, &["foo", "--template", "ja"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("created", &[&fx.at("foo-local"), "from the ja template"]);
    let read = |path: &str| fs::read_to_string(fx.at(&format!("foo-local/{path}"))).unwrap();
    assert_eq!(read("config.md"), "# 個人的な指示\n");
    assert!(read(".sidecar/manifest.toml").ends_with(&format!("\n\n{JA_MANIFEST}")));
    let ignored = ".DS_Store\n/.state/\n/translations/\n__pycache__/\n";
    assert_eq!(read(".gitignore"), ignored);
    let files = ".gitignore\n.sidecar/manifest.toml\n.untranslated\nconfig.md\n\
                 docs/translations/notes.md";
    assert_eq!(
        git_in(&fx, "foo-local", &["ls-tree", "-r", "--name-only", "HEAD"]),
        files
    );
    // A clone would not have it.
    assert!(!fs::exists(fx.at("foo-local/keep")).unwrap());
    let (code, _, err) = fx.run("foo", &["link"]);
    assert_eq!(code, Some(0), "{err}");
}

#[test]
fn rules_go_last_in_the_files_line_endings() {
    let fx = checkout();
    let ignore = ".state/\r\n!.state/\r\n*.log";
    template(
        &fx,
        "crlf",
        &[
            (".sidecar/manifest.toml", ""),
            ("config.md", "x\n"),
            (".gitignore", ignore),
        ],
    );
    assert_eq!(new(&fx, &["foo", "--template", "crlf"]).code, Some(0));
    let written = fs::read(fx.at("foo-local/.gitignore")).unwrap();
    let rules = "\r\n/.state/\r\n/translations/\r\n__pycache__/\r\n";
    assert_eq!(written, format!("{ignore}{rules}").as_bytes());
    let committed = git_in(&fx, "foo-local", &["cat-file", "blob", "HEAD:.gitignore"]);
    assert_eq!(committed, format!("{ignore}{rules}").trim_end());
}

#[test]
fn rules_the_gitignore_already_gives_are_not_added() {
    let fx = checkout();
    // Only rules that clones share count.
    exclude(&fx, "__pycache__/\n");
    let ignore = ".state\ntranslations/";
    template(
        &fx,
        "given",
        &[
            (".sidecar/manifest.toml", ""),
            ("config.md", "x\n"),
            (".gitignore", ignore),
        ],
    );
    assert_eq!(new(&fx, &["foo", "--template", "given"]).code, Some(0));
    let written = fs::read_to_string(fx.at("foo-local/.gitignore")).unwrap();
    assert_eq!(written, format!("{ignore}\n__pycache__/\n"));
}

#[test]
fn an_ignored_template_file_is_reported() {
    let fx = checkout();
    template(
        &fx,
        "hidden",
        &[
            (".sidecar/manifest.toml", ""),
            ("config.md", "x\n"),
            ("notes/a.md", "a\n"),
            (".gitignore", "notes/\n"),
        ],
    );
    let ran = new(&fx, &["foo", "--template", "hidden"]);
    failed_without_sidecar(&fx, &ran, "the first commit lacks notes/a.md");
}

#[test]
fn bad_templates_are_refused_before_anything_is_written() {
    let fx = checkout();
    let good = [
        (".sidecar/manifest.toml", JA_MANIFEST),
        ("config.md", "x\n"),
    ];
    let big = "x".repeat(24_001);
    // Each with one file in place of, or beside, the good template's.
    let cases = [
        (
            "version",
            ".sidecar/manifest.toml",
            "version = 1\n",
            "sets version",
        ),
        (
            "unknown",
            ".sidecar/manifest.toml",
            "[translations]\nlang = \"ja\"\nsufix = \"-ja\"\n",
            "unknown key",
        ),
        (
            "invalid",
            ".sidecar/manifest.toml",
            "[handoff]\nsections = [\"A\", \"A\", \"B\"]\n",
            "[handoff]",
        ),
        (
            "limit",
            ".sidecar/manifest.toml",
            "[handoff]\nsections = [\"A\", \"B\", \"C\"]\nmax_section_lines = 0\n",
            "[handoff]",
        ),
        ("toml", ".sidecar/manifest.toml", "[handoff\n", "at line 1"),
        ("big", "config.md", big.as_str(), "24001 bytes"),
        ("state", ".state/x", "", "holds no .state"),
        (
            "translations",
            "translations/x.md",
            "",
            "holds no translations",
        ),
        ("git", "sub/.git/HEAD", "", "holds no .git"),
        // Taken for the sidecar's own where case is ignored.
        ("upper", ".GIT/hooks/pre-commit", "", "holds no .GIT"),
        ("upper-state", ".STATE/x", "", "holds no .STATE"),
        (
            "upper-translations",
            "Translations/x.md",
            "",
            "holds no Translations",
        ),
        (
            "upper-ignore",
            ".GitIgnore/x",
            "",
            "the sidecar's ignore rules go there",
        ),
        (
            "ignore",
            ".gitignore/x",
            "",
            "the sidecar's ignore rules go there",
        ),
    ];
    for (name, path, content, why) in cases {
        let root = template(&fx, name, &good);
        put(&format!("{root}/{path}"), content);
        let ran = new(&fx, &["foo", "--template", name]);
        failed_without_sidecar(&fx, &ran, why);
    }
    template(&fx, "missing", &good[..1]);
    let root = template(&fx, "link", &good);
    std::os::unix::fs::symlink("config.md", format!("{root}/alias.md")).unwrap();
    for (name, why) in [
        ("missing", "a template needs it"),
        ("link", "a symlink"),
        ("absent", "no such template directory"),
        ("../x", "is not a template name"),
    ] {
        failed_without_sidecar(&fx, &new(&fx, &["foo", "--template", name]), why);
    }
}

#[test]
fn a_file_named_in_nfd_is_found_in_the_commit() {
    let fx = checkout();
    // Git on macOS commits it in NFC.
    let name = "\u{30ab}\u{3099}\u{30a4}\u{30c9}.md";
    template(
        &fx,
        "nfd",
        &[
            (".sidecar/manifest.toml", ""),
            ("config.md", "x\n"),
            (name, "x\n"),
        ],
    );
    let ran = new(&fx, &["foo", "--template", "nfd"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
}

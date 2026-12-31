//! `new` on a real clone: the sidecar it makes and links, what it refuses
//! before it writes, and what it leaves when it fails.

mod support;

use std::fs;
use std::os::unix::fs::symlink;

use support::executable;
use support::fresh::Ran;
use support::linked::{IDENTITY, Linked, put};

/// The checkout `foo` of github.com/example/foo, with no sidecar beside it,
/// and a user who can commit.
fn checkout() -> Linked {
    let fx = Linked::checkout();
    fx.identify();
    fx
}

fn new(fx: &Linked, args: &[&str]) -> Ran {
    Ran::of(&mut fx.command(".", &[&["new"], args].concat()))
}

/// Makes Git read the user's excludes file, which holds `rules`.
fn exclude(fx: &Linked, rules: &str) {
    put(&fx.at("excludes"), rules);
    fx.configure(&format!("[core]\n\texcludesFile = {}\n", fx.at("excludes")));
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
    assert_eq!(ignored, "/.state/\n/translations/");
}

// --- ordinary use -------------------------------------------------------------

#[test]
fn creates_commits_and_links() {
    let fx = checkout();
    let ran = new(&fx, &["foo"]);
    assert_eq!((ran.code, ran.err.as_str()), (Some(0), ""), "{ran:?}");
    let store = fx.at("foo-local");
    let public = "for github.com/example/foo";
    ran.says(
        "created",
        &[&store, public, "built-in template", "first commit"],
    );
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
    let ran = new(&fx, &["foo"]);
    failed(&ran, "foo-local already exists; --name gives");
    assert!(fs::read_dir(fx.at("foo-local")).unwrap().next().is_none());

    // One that Ctrl-C kept from its link.
    let fx = Linked::unlinked();
    let link = format!("oss-sidecar link {} run there", fx.at("foo"));
    failed(&new(&fx, &["foo"]), &link);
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

#[test]
fn a_place_in_another_working_tree_is_refused() {
    let fx = checkout();
    // As the parent of a submodule has it.
    fx.around();
    let ran = new(&fx, &["foo"]);
    let why = format!(
        "foo-local would be in the working tree of {}, whose git add",
        fx.at("").trim_end_matches('/')
    );
    failed_without_sidecar(&fx, &ran, &why);
    let exclude = fx.at(".git/info/exclude");
    let rule = format!(
        "add /foo-local/ to {exclude}, which a .gitignore there can override, and run this again"
    );
    assert!(ran.err.contains(&rule), "{ran:?}");
    put(&exclude, "/foo-local/\n");
    let ran = new(&fx, &["foo"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    // One whose name is a pattern matches itself alone.
    let ran = new(&fx, &["foo", "--name", "a[1]"]);
    assert!(ran.err.contains(r"add /a\[1]/ to "), "{ran:?}");
    put(&exclude, "/a\\[1]/\n");
    let ran = new(&fx, &["foo", "--name", "a[1]"]);
    assert!(!ran.err.contains("working tree of"), "{ran:?}");
}

#[test]
fn a_worktree_moved_without_git_is_refused_first() {
    let fx = checkout();
    fx.worktree("wt");
    fs::rename(fx.at("wt"), fx.at("moved")).unwrap();
    let ran = new(&fx, &["moved"]);
    failed_without_sidecar(&fx, &ran, "run git worktree repair in it");
}

// --- the public ID ----------------------------------------------------------

#[test]
fn public_without_a_remote() {
    let fx = checkout();
    git_in(&fx, "foo", &["remote", "remove", "origin"]);
    failed_without_sidecar(&fx, &new(&fx, &["foo"]), "has no remote; pass --public");
    let ran = new(&fx, &["foo", "--public", "github.com/example/bare.git"]);
    failed_without_sidecar(&fx, &ran, "ends in .git");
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
    for given in [
        "https://user:token@github.com/example/foo.git",
        "user:token@github.com/example/foo",
        "token@github.com/example/foo",
    ] {
        let ran = new(&fx, &["foo", "--public", given]);
        failed_without_sidecar(&fx, &ran, "not host/owner/name");
        assert!(!ran.err.contains("token"), "{ran:?}");
    }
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
fn an_ssh_alias_gives_the_id_whatever_repository_git_dir_names() {
    let fx = checkout();
    git_in(
        &fx,
        "foo",
        &["remote", "set-url", "origin", "gh:example/foo.git"],
    );
    let log = fx.at("ssh.log");
    let ssh = fx.at("bin/ssh");
    // What it sees of Git's variables too.
    let script = format!(
        "#!/bin/sh\necho \"$* ${{GIT_DIR-unset}}\" >> '{log}'\nprintf 'hostname github.com\\nport 22\\n'\n"
    );
    executable(&ssh, &script, 0o755);
    let ran = Ran::of(
        fx.command(".", &["new", "foo"])
            .env("GIT_DIR", fx.at("elsewhere")),
    );
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let manifest = fs::read_to_string(fx.at("foo-local/.sidecar/manifest.toml")).unwrap();
    assert!(manifest.contains("public = \"github.com/example/foo\""));
    // While it finds the ID, and as the link checks again on its own.
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(calls, "-G -- gh unset\n".repeat(2));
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
        r#"{"version": 2, "store": "/elsewhere"}"#,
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

// --- the first commit --------------------------------------------------------

#[test]
fn a_failed_commit_leaves_the_sidecar_and_says_how_to_start_over() {
    let fx = checkout();
    fx.hook("pre-commit", "exit 1");
    let ran = new(&fx, &["foo"]);
    let store = fx.at("foo-local");
    failed(&ran, "commit");
    failed(
        &ran,
        &format!("; {store} stays, not finished; to start over, rm -rf {store}\n"),
    );
    assert!(fs::exists(fx.at("foo-local/config.md")).unwrap());
    assert!(fs::exists(fx.at("foo/.git")).unwrap());
    // Nothing of the link either.
    assert!(!git_in(&fx, "foo", &["config", "--local", "--list"]).contains("oss-sidecar"));
    assert!(!fs::exists(fx.at("foo/GEMINI.md")).unwrap());
}

#[test]
fn a_place_it_cannot_write_is_named() {
    let fx = checkout();
    if fx.as_root() {
        return; // Root writes there all the same.
    }
    fx.chmod(".", 0o555);
    let ran = new(&fx, &["foo"]);
    fx.chmod(".", 0o755);
    failed_without_sidecar(&fx, &ran, &format!("{}: ", fx.at("foo-local")));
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
    fx.configure(&format!("[init]\n\ttemplateDir = {}\n", fx.at("template")));
    assert_eq!(new(&fx, &["foo"]).code, Some(0));
}

#[test]
fn global_excludes_still_get_the_rules_committed() {
    let fx = checkout();
    exclude(&fx, ".state/\ntranslations/\n");
    assert_eq!(new(&fx, &["foo"]).code, Some(0));
    committed_gitignore(&fx);
}

// --- a link that fails once the sidecar is made -------------------------------

#[test]
fn a_link_that_turned_up_meanwhile_keeps_the_sidecar_and_says_how_to_resume() {
    let fx = checkout();
    let top = fx.clone("my foo", Some("https://github.com/example/foo.git"));
    fx.hook(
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
    fx.hook(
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
fn a_failure_tells_of_what_a_link_moved_there_meanwhile() {
    let fx = checkout();
    assert_eq!(new(&fx, &["foo"]).code, Some(0));
    // The link still names the place of the one that is gone.
    fs::remove_dir_all(fx.at("foo-local")).unwrap();
    put(&fx.at("foo/.codex/mine"), "mine\n");
    let link = format!(
        "case $PWD in *-local) unset GIT_DIR GIT_INDEX_FILE; '{}' link ../foo;; esac; exit 1",
        env!("CARGO_BIN_EXE_oss-sidecar")
    );
    fx.hook("pre-commit", &link);
    let ran = new(&fx, &["foo"]);
    failed(&ran, "foo-local, once you have moved your files out: ");
    let kept = ran.err.trim_end().rsplit(": ").next().unwrap();
    assert_eq!(fs::read_to_string(kept).unwrap(), "mine\n");
    assert!(fs::exists(fx.at("foo-local/.git/HEAD")).unwrap());
}

#[test]
fn what_a_link_moves_there_meanwhile_is_not_committed() {
    let fx = checkout();
    let mine = ".state/moved/1/mine";
    // As a hook of that clone keeps its state there too.
    let link = format!(
        "case \"$*\" in *' add '*) PATH=/usr/bin:/bin; mkdir -p .state/moved/1 .state/sessions; \
         echo mine | tee {mine} > .state/sessions/x;; esac"
    );
    let git = fx.git_after("wrapped", &link);
    let ran = Ran::of(fx.command(".", &["new", "foo"]).env("PATH", git));
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(fx.read(&format!("foo-local/{mine}")), "mine\n");
    let held = git_in(&fx, "foo-local", &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(
        held.contains("config.md") && !held.contains(".state"),
        "{held}"
    );
}

#[test]
fn a_repository_around_it_gets_nothing_when_its_own_goes() {
    let fx = checkout();
    fx.around();
    let top = fx.clone("p/foo", Some("https://github.com/example/foo.git"));
    put(&fx.at(".git/info/exclude"), "foo-local/\n");
    let taken = format!(
        "case \"$*\" in *' add '*) PATH=/usr/bin:/bin; mv .git '{}';; esac",
        fx.at("taken")
    );
    let git = fx.git_after("wrapped", &taken);
    // As outside of the tests, where nothing ends the search.
    let mut command = fx.command(".", &["new", &top]);
    let ran = Ran::of(
        command
            .env("PATH", git)
            .env_remove("GIT_CEILING_DIRECTORIES"),
    );
    failed(&ran, "not a git repository");
    assert_eq!(git_in(&fx, ".", &["ls-files"]), "");
}

#[test]
fn a_working_tree_past_the_ceiling_of_the_search_is_seen() {
    let fx = checkout();
    fx.around();
    // The environment of the tests keeps Git from looking up into it.
    let top = fx.clone("p/foo", Some("https://github.com/example/foo.git"));
    failed(&new(&fx, &[&top]), "whose git add would take it");
    assert!(!fs::exists(fx.at("p/foo-local")).unwrap());
}

#[test]
fn a_config_around_it_that_does_not_read_stops_it() {
    let fx = checkout();
    fx.around();
    put(&fx.at(".git/config"), "[broken\n");
    failed_without_sidecar(&fx, &new(&fx, &["foo"]), "bad config line");
}

#[test]
fn a_tracked_private_directory_stops_it() {
    let fx = checkout();
    fx.hook(
        "pre-commit",
        "case $PWD in *-local) mkdir .state && echo x > .state/log && git add -f .state/log;; esac",
    );
    let ran = new(&fx, &["foo"]);
    failed(&ran, ".state/ is not an ignored, untracked directory");
    assert!(fs::exists(fx.at("foo-local/.state/log")).unwrap());
    assert!(!fs::exists(fx.at("foo/GEMINI.md")).unwrap());
}

#[test]
fn the_users_own_ignore_rules_leave_nothing_out() {
    let fx = checkout();
    exclude(&fx, "config.md\n");
    assert_eq!(new(&fx, &["foo"]).code, Some(0));
    let files = git_in(&fx, "foo-local", &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert_eq!(files, ".gitignore\n.sidecar/manifest.toml\nconfig.md");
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

#[test]
fn a_personal_template() {
    let fx = checkout();
    let root = fx.template(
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
    let script = format!("{root}/scripts/run");
    put(&script, "");
    executable(&script, "#!/bin/sh\n", 0o700);
    // As by what manages one's dotfiles.
    fs::rename(&root, fx.at("ja")).unwrap();
    symlink(fx.at("ja"), &root).unwrap();
    let ran = new(&fx, &["foo", "--template", "ja"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("created", &[&fx.at("foo-local"), "from the ja template"]);
    let read = |path: &str| fx.read(&format!("foo-local/{path}"));
    assert_eq!(read("config.md"), "# 個人的な指示\n");
    assert!(read(".sidecar/manifest.toml").ends_with(&format!("\n\n{JA_MANIFEST}")));
    let ignored = ".DS_Store\n/.state/\n/translations/\n";
    assert_eq!(read(".gitignore"), ignored);
    let files = ".gitignore\n.sidecar/manifest.toml\n.untranslated\nconfig.md\n\
                 docs/translations/notes.md\nscripts/run";
    assert_eq!(
        git_in(&fx, "foo-local", &["ls-tree", "-r", "--name-only", "HEAD"]),
        files
    );
    let executables = git_in(&fx, "foo-local", &["ls-files", "-s"]);
    let executables: Vec<&str> = executables
        .lines()
        .filter(|line| line.starts_with("100755"))
        .collect();
    assert!(
        matches!(executables[..], [only] if only.ends_with("scripts/run")),
        "{executables:?}"
    );
    // A clone would not have it.
    assert!(!fs::exists(fx.at("foo-local/keep")).unwrap());
    let (code, _, err) = fx.run("foo", &["link"]);
    assert_eq!(code, Some(0), "{err}");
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
            "unknown",
            ".sidecar/manifest.toml",
            "[translations]\nlang = \"ja\"\nsufix = \"-ja\"\n",
            "unknown key",
        ),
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
    ];
    for (name, path, content, why) in cases {
        let root = fx.template(name, &good);
        put(&format!("{root}/{path}"), content);
        let ran = new(&fx, &["foo", "--template", name]);
        failed_without_sidecar(&fx, &ran, why);
    }
    fx.template("missing", &good[..1]);
    let root = fx.template("link", &good);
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

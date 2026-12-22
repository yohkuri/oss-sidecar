//! `adopt` on a real clone and a sidecar built by hand: what it adds, and
//! what it refuses before it writes.

mod support;

use std::fs;
use std::os::unix::fs::symlink;

use support::executable;
use support::fresh::Ran;
use support::linked::{Linked, put};

const MANIFEST: &str = "version = 1\npublic = \"github.com/example/foo\"\n";
const RULES: &str = "/.state/\n/translations/\n__pycache__/\n";
const CONFIG: (&str, &str) = ("config.md", "# mine\n");

/// The checkout `foo` and the repository `foo-local`, whose first commit
/// holds `files`.
fn built(files: &[(&str, &str)]) -> Linked {
    let fx = Linked::checkout();
    fx.identify();
    build(&fx, "foo-local", files);
    fx
}

/// Makes the repository `name`, whose first commit holds `files`.
fn build(fx: &Linked, name: &str, files: &[(&str, &str)]) {
    fx.git(&["init", "-q", "-b", "main", name]);
    for (path, content) in files {
        put(&fx.at(&format!("{name}/{path}")), content);
    }
    fx.git(&["-C", name, "add", "-A", "-f"]);
    fx.git(&["-C", name, "commit", "-qm", "built by hand"]);
}

fn adopt(fx: &Linked, args: &[&str]) -> Ran {
    Ran::of(&mut fx.command(".", &[&["adopt"], args].concat()))
}

/// What `foo-local` holds at `path`.
fn read(fx: &Linked, path: &str) -> String {
    fs::read_to_string(fx.at(&format!("foo-local/{path}"))).unwrap()
}

/// The files of the repository `name` that are not committed as they are.
fn status(fx: &Linked, name: &str) -> String {
    let args = ["status", "--porcelain", "-uall", "--ignored"];
    fx.git(&[&["-C", name], &args[..]].concat())
}

/// Asserts that `args` are refused with `why`, and that nothing was
/// written in `foo-local` or `foo`.
fn refused(fx: &Linked, args: &[&str], why: &str) {
    let before = status(fx, "foo-local");
    let ran = adopt(fx, args);
    assert_eq!((ran.code, ran.lines.len()), (Some(2), 0), "{ran:?}");
    assert!(ran.err.contains(why), "no {why:?} in {ran:?}");
    assert_eq!(status(fx, "foo-local"), before);
    assert_eq!(status(fx, "foo"), "");
    let config = fx.git(&["-C", "foo", "config", "--local", "--list"]);
    assert!(!config.contains("oss-sidecar.store"), "{config}");
}

/// Makes the personal template `name` with `files`.
fn template(fx: &Linked, name: &str, files: &[(&str, &str)]) {
    for (path, content) in files {
        let root = format!("home/.config/oss-sidecar/templates/{name}");
        put(&fx.at(&format!("{root}/{path}")), content);
    }
}

/// Gives `foo-local` the remote github.com/me/foo-local, whose visibility
/// `gh` tells.
fn published(fx: &Linked, visibility: &str) {
    let url = "https://github.com/me/foo-local";
    fx.git(&["-C", "foo-local", "remote", "add", "origin", url]);
    let answer = format!("{{\"full_name\": \"me/foo-local\", \"visibility\": \"{visibility}\"}}");
    let script = format!(
        "#!/bin/sh\n[ \"$*\" = 'api --hostname github.com repos/me/foo-local' ] || exit 9\n\
         echo '{answer}'\n"
    );
    executable(&fx.at("bin/gh"), &script, 0o755);
}

// --- what it adds -------------------------------------------------------------

#[test]
fn adds_a_manifest_and_ignore_rules_and_commits_nothing() {
    let fx = built(&[CONFIG]);
    let ran = adopt(&fx, &["foo-local", "foo"]);
    assert_eq!((ran.code, ran.err.as_str()), (Some(0), ""), "{ran:?}");
    let store = fx.at("foo-local");
    ran.says(
        "updated",
        &[&format!(
            "{store}/.gitignore: /.state/, /translations/, __pycache__/"
        )],
    );
    ran.says("created", &[&format!("{store}/.sidecar/manifest.toml")]);
    let commit = "adopt commits nothing; commit .gitignore and .sidecar/manifest.toml in";
    ran.says("note", &[commit, &store]);
    ran.says("set", &[&format!("oss-sidecar.store = {store}")]);
    assert_eq!(read(&fx, ".sidecar/manifest.toml"), MANIFEST);
    assert_eq!(read(&fx, ".gitignore"), RULES);
    assert_eq!(read(&fx, "config.md"), CONFIG.1);
    let log = fx.git(&["-C", "foo-local", "log", "--format=%s"]);
    assert_eq!(log, "built by hand");
    let gemini = fs::read_link(fx.at("foo/GEMINI.md")).unwrap();
    assert_eq!(gemini.to_str(), Some(format!("{store}/config.md").as_str()));
    // The link is one that `link` takes as it is.
    let (code, _, err) = fx.run("foo", &["link"]);
    assert_eq!(code, Some(0), "{err}");
    // Its manifest is there now.
    let ran = adopt(&fx, &["foo-local", "foo"]);
    assert_eq!(ran.code, Some(2));
    let why = "already has a .sidecar/manifest.toml; run oss-sidecar link there";
    assert!(ran.err.contains(why), "{ran:?}");
}

#[test]
fn a_template_gives_the_modules_only() {
    let modules = "[handoff]\nsections = [\"A\", \"B\", \"C\"]\n";
    let ignore = ".state/\ntranslations/\n__pycache__/\n";
    let fx = built(&[CONFIG, (".gitignore", ignore)]);
    let files = [
        (".sidecar/manifest.toml", modules),
        ("config.md", "# the template's\n"),
        ("extra.md", "x\n"),
    ];
    template(&fx, "mine", &files);
    let ran = adopt(&fx, &["foo-local", "foo", "--template", "mine"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("created", &["with the mine template's modules"]);
    ran.says("note", &["commit .sidecar/manifest.toml in"]);
    let manifest = read(&fx, ".sidecar/manifest.toml");
    assert_eq!(manifest, format!("{MANIFEST}\n{modules}"));
    assert_eq!(read(&fx, "config.md"), CONFIG.1);
    assert_eq!(read(&fx, ".gitignore"), ignore);
    assert!(!fs::exists(fx.at("foo-local/extra.md")).unwrap());
}

#[test]
fn rules_go_last_in_the_files_line_endings() {
    let ignore = ".state/\r\n!.state/\r\n*.log";
    let fx = built(&[CONFIG, (".gitignore", ignore)]);
    assert_eq!(adopt(&fx, &["foo-local", "foo"]).code, Some(0));
    let rules = RULES.replace('\n', "\r\n");
    assert_eq!(read(&fx, ".gitignore"), format!("{ignore}\r\n{rules}"));
}

#[test]
fn existing_notes_and_translations_stay() {
    let note = "branch: refs/heads/main\nhead: unborn\n";
    let fx = built(&[CONFIG, ("handoff/main.md", note)]);
    let translation = "translations/main/README-ja.md";
    put(&fx.at(&format!("foo-local/{translation}")), "# foo\n");
    assert_eq!(adopt(&fx, &["foo-local", "foo"]).code, Some(0));
    assert_eq!(read(&fx, translation), "# foo\n");
    let changed = format!("?? .gitignore\n?? .sidecar/manifest.toml\n!! {translation}");
    assert_eq!(status(&fx, "foo-local"), changed);
}

#[test]
fn without_a_remote_the_public_id_is_given_and_recorded() {
    let fx = built(&[CONFIG]);
    fx.git(&["-C", "foo", "remote", "remove", "origin"]);
    refused(&fx, &["foo-local", "foo"], "has no remote; pass --public");
    let public = ["--public", "github.com/example/bare"];
    let ran = adopt(&fx, &[&["foo-local", "foo"], &public[..]].concat());
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let bound = fx.git(&["-C", "foo", "config", "oss-sidecar.public"]);
    assert_eq!(bound, "github.com/example/bare");
}

// --- what it refuses ----------------------------------------------------------

#[test]
fn a_sidecar_it_cannot_complete_is_refused() {
    let tracked = "tracked in";
    let cases: [(&[(&str, &str)], &str); 7] = [
        (&[("README.md", "x\n")], "needs the sidecar's own config.md"),
        (&[CONFIG, (".state/log", "x\n")], tracked),
        (&[CONFIG, ("translations/a.md", "x\n")], tracked),
        (
            &[CONFIG, (".sidecar/manifest.toml", MANIFEST)],
            "already has",
        ),
        (&[CONFIG, (".sidecar", "x\n")], ".sidecar: not a directory"),
        (
            &[CONFIG, ("translations", "x\n")],
            "translations: not a directory",
        ),
        (
            &[CONFIG, (".gitignore/x", "x\n")],
            ".gitignore: not a regular file",
        ),
    ];
    for (files, why) in cases {
        refused(&built(files), &["foo-local", "foo"], why);
    }
    let fx = built(&[CONFIG, ("sub/a.md", "x\n")]);
    for (store, why) in [
        ("foo-local/sub", "is not the root of a Git working tree"),
        ("foo-local/.git", "is not the root of a Git working tree"),
        ("foo-local/config.md", "is not a directory"),
        ("absent", "is not a directory"),
    ] {
        refused(&fx, &[store, "foo"], why);
    }
}

#[test]
fn a_symlink_where_it_would_write_is_refused() {
    for (path, why) in [
        (".gitignore", ".gitignore: not a regular file"),
        (".sidecar", ".sidecar: not a directory"),
        // It leads nowhere, and would be in the way at the end.
        (".sidecar/manifest.toml", "already has"),
        (".state", ".state: not a directory"),
    ] {
        let fx = built(&[CONFIG, (".sidecar/notes.md", "x\n")]);
        let at = fx.at(&format!("foo-local/{path}"));
        if path == ".sidecar" {
            fs::remove_dir_all(&at).unwrap();
        }
        symlink("../elsewhere", &at).unwrap();
        refused(&fx, &["foo-local", "foo"], why);
    }
}

#[test]
fn what_new_or_link_would_refuse_is_refused() {
    let fx = built(&[CONFIG]);
    let itself = [
        "foo-local",
        "foo-local",
        "--public",
        "github.com/example/foo",
    ];
    refused(&fx, &itself, "contain one another");
    let public = ["--public", "github.com/example/other"];
    let other = [&["foo-local", "foo"], &public[..]].concat();
    refused(&fx, &other, "no remote of");
    let big = "x".repeat(24_001);
    let files = [(".sidecar/manifest.toml", ""), ("config.md", &big)];
    template(&fx, "big", &files);
    let args = ["foo-local", "foo", "--template", "big"];
    refused(&fx, &args, "24001 bytes");
    let up = "https://github.com/other/foo.git";
    fx.git(&["-C", "foo", "remote", "add", "up", up]);
    let why = "the remotes name 2 repositories";
    refused(&fx, &["foo-local", "foo"], why);
    fx.git(&["-C", "foo", "remote", "remove", "up"]);

    fx.link("/elsewhere");
    let ran = adopt(&fx, &["foo-local", "foo"]);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(ran.err.contains("is linked to /elsewhere"), "{ran:?}");
    assert_eq!(status(&fx, "foo-local"), "");
}

// --- visibility -----------------------------------------------------------------

#[test]
fn a_sidecar_that_is_not_private_is_refused() {
    let fx = built(&[CONFIG]);
    published(&fx, "public");
    let why = "github.com/me/foo-local is public, not private; adopt links only a private sidecar";
    refused(&fx, &["foo-local", "foo"], why);
    // The path chooses the repository, whatever the environment says.
    let mut command = fx.command(".", &["adopt", "foo-local", "foo"]);
    let ran = Ran::of(command.env("GIT_DIR", fx.at("foo/.git")));
    assert!(ran.err.contains(why), "{ran:?}");
}

#[test]
fn a_private_sidecar_is_said_to_be() {
    let fx = built(&[CONFIG]);
    published(&fx, "private");
    let ran = adopt(&fx, &["foo-local", "foo"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("ok", &["github.com/me/foo-local is private"]);
}

#[test]
fn an_unknown_visibility_is_a_note() {
    let fx = built(&[CONFIG]);
    published(&fx, "private");
    fs::remove_file(fx.at("bin/gh")).unwrap();
    let ran = adopt(&fx, &["foo-local", "foo"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let why = "whether it is private is unknown; gh is not installed";
    ran.says("note", &[why]);
    assert_eq!(read(&fx, ".sidecar/manifest.toml"), MANIFEST);
}

// --- what fails once it writes --------------------------------------------------

/// Runs `adopt` with a Git that runs the shell line `first` when it is
/// asked for the rules that the `.gitignore` lacks.
fn adopt_after(fx: &Linked, first: &str) -> Ran {
    let first = format!("case \"$*\" in *'check-ignore -v'*) {first};; esac");
    let git = fx.git_after("wrapped", &first);
    let mut command = fx.command(".", &["adopt", "foo-local", "foo"]);
    Ran::of(command.env("PATH", format!("{git}:{}", fx.at("bin"))))
}

#[test]
fn the_manifest_never_lands_through_a_symlink() {
    let fx = built(&[CONFIG]);
    let outside = fx.at("outside");
    fs::create_dir(&outside).unwrap();
    let link = format!("/bin/ln -s '{outside}' '{}'", fx.at("foo-local/.sidecar"));
    let ran = adopt_after(&fx, &link);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    // What was done before is told.
    assert_eq!(ran.states(), ["updated"], "{ran:?}");
    let why = "foo-local/.sidecar/manifest.toml: ";
    assert!(ran.err.contains(why), "{ran:?}");
    assert!(fs::read_dir(&outside).unwrap().next().is_none());
}

#[test]
fn a_link_that_turned_up_meanwhile_stays_and_it_says_how_to_resume() {
    let fx = built(&[CONFIG]);
    let link = format!(
        "\"{}\" -C foo config oss-sidecar.store /elsewhere",
        fx.at("bin/git")
    );
    let ran = adopt_after(&fx, &format!("(cd '{}' && {link})", fx.at(".")));
    assert_eq!(ran.code, Some(2), "{ran:?}");
    ran.says("created", &["manifest.toml"]);
    let store = fx.at("foo-local");
    let resume = format!(
        "the sidecar {store} stays, and oss-sidecar link {} run there",
        fx.at("foo")
    );
    assert!(ran.err.contains("is linked to /elsewhere"), "{ran:?}");
    assert!(ran.err.contains(&resume), "{ran:?}");
}

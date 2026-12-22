//! `new --remote` with a fake `gh` and a fake HTTPS transport: what it
//! creates and pushes, what stops it, and what it says is left to do.

mod support;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use support::fresh::Ran;
use support::linked::{Linked, put};
use support::{executable, gone, written};

const URL: &str = "https://github.com/me/foo-local.git";
const NAME: &str = "github.com/me/foo-local";
/// The arguments of the calls of `gh`.
const USER: &str = "api --hostname github.com user";
const PROTOCOL: &str = "config get git_protocol --host github.com";
const CREATE: &str = "api --hostname github.com --method POST user/repos -f name=foo-local \
                      -F private=true -F auto_init=false";
const READ: &str = "api --hostname github.com repos/me/foo-local";
/// What GitHub says of the new repository.
const REPO: &str = r#"{"id": 7, "full_name": "me/foo-local", "private": true,
"visibility": "private", "clone_url": "https://github.com/me/foo-local.git",
"ssh_url": "git@github.com:me/foo-local.git"}"#;

/// The checkout `foo`, and a server that a fake `gh` and a fake HTTPS
/// transport stand for.
struct Remote {
    fx: Linked,
    /// What `gh` answers before what it does by itself, as cases of a shell
    /// `case` on its arguments.
    cases: Vec<String>,
}

impl std::ops::Deref for Remote {
    type Target = Linked;
    fn deref(&self) -> &Linked {
        &self.fx
    }
}

/// A shell command that prints `text`.
fn say(text: &str) -> String {
    format!("printf '%s\\n' '{text}'")
}

/// One that fails with `stderr` and, on stdout, `body`.
fn refuse(stderr: &str, body: &str) -> String {
    format!("{} >&2; {}; exit 1", say(stderr), say(body))
}

impl Remote {
    fn new() -> Remote {
        let fx = Linked::checkout();
        fx.identify();
        fx.configure("[init]\n\tdefaultBranch = main\n");
        fx.git(&["init", "-q", "--bare", "server.git"]);
        let remote = Remote {
            fx,
            cases: Vec::new(),
        };
        remote.transport("");
        // `new` takes GIT_EXEC_PATH from the push, so Git itself is given
        // the directory with the transport.
        let exec = remote.at("exec");
        remote.git_after(
            "wrapped",
            &format!("case \" $* \" in *' push '*) export GIT_EXEC_PATH='{exec}';; esac"),
        );
        remote
    }

    /// Has the transport run the shell script `first` before it reaches the
    /// server. It logs what it is given and which credentials it gets.
    fn transport(&self, first: &str) {
        let (log, server) = (self.at("transport.log"), self.at("server.git"));
        let script = format!(
            "#!/bin/sh\nPATH=$PATH:/bin:/usr/bin\n\
             {{ echo \"remote $1\"; echo \"url $2\"\n\
             git config --list --show-scope | grep -v '^local'\n\
             env | grep -E '^(GIT_ASKPASS|SSH_ASKPASS|GIT_TRACE|GIT_CURL|GH_|DEBUG)' | \
             sed 's/^/env /; s/=.*//'\n\
             for host in github.com ghe.example github.com:8443; do\n\
             printf 'protocol=https\\nhost=%s\\n\\n' $host | git credential fill 2>&1 | \
             sed -n \"s/^password=/password for $host: /p\"\n\
             done; }} >> '{log}'\n{first}\n\
             while read -r line; do\n\
             case \"$line\" in\n\
             capabilities) printf 'connect\\n\\n';;\n\
             'connect git-receive-pack') printf '\\n'; exec git receive-pack '{server}';;\n\
             *) exit 0;;\nesac\ndone\n"
        );
        put(&self.at("exec/.keep"), "");
        executable(&self.at("exec/git-remote-https"), &script, 0o755);
    }

    /// Has `gh` run the shell command `body` for the arguments `args`.
    fn answer(&mut self, args: &str, body: &str) {
        self.cases.insert(0, format!("'{args}') {body};;"));
    }

    fn command(&self, args: &[&str]) -> Command {
        let log = self.at("gh.log");
        let script = format!(
            "#!/bin/sh\n\
             echo \"$*|${{GH_TOKEN+token}}${{GH_DEBUG+debug}}${{DEBUG+debug}}\" >> '{log}'\n\
             case \"$*\" in\n{}\n\
             '{USER}') echo '{{\"login\": \"me\"}}';;\n\
             '{PROTOCOL}') echo https;;\n\
             '{CREATE}' | '{READ}') {};;\n\
             'auth git-credential get') printf 'username=me\\npassword=secret\\n';;\n\
             *) echo \"gh: unexpected $*\" >&2; exit 64;;\nesac\n",
            self.cases.join("\n"),
            say(REPO)
        );
        executable(&self.at("bin/gh"), &script, 0o755);
        let mut command = self
            .fx
            .command(".", &[&["new", "foo", "--remote"], args].concat());
        for name in [
            "GH_HOST",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
            "GH_DEBUG",
            "DEBUG",
        ] {
            command.env_remove(name);
        }
        let path = format!("{}:{}", self.at("wrapped"), self.at("bin"));
        command.env("PATH", path);
        command
    }

    /// Runs `new --remote`, answering yes.
    fn run(&self) -> Ran {
        run(self.command(&[]), "y\n")
    }

    /// The arguments of each call of `gh`.
    fn asked(&self) -> Vec<String> {
        let log = fs::read_to_string(self.at("gh.log")).unwrap_or_default();
        let args = |line: &str| line.split('|').next().unwrap().to_owned();
        log.lines().map(args).collect()
    }

    /// The branches of the server.
    fn pushed(&self) -> String {
        let format = "--format=%(refname) %(objectname)";
        self.git(&["-C", "server.git", "for-each-ref", format])
    }

    fn head(&self) -> String {
        self.git(&["-C", "foo-local", "rev-parse", "HEAD"])
    }

    /// The names of the keys that the sidecar's config has besides those of
    /// `git init`.
    fn added(&self) -> Vec<String> {
        let args = ["-C", "foo-local", "config", "--local", "--name-only"];
        let keys = self.git(&[&args[..], &["--list"]].concat());
        let added = keys.lines().filter(|key| !key.starts_with("core."));
        added.map(str::to_owned).collect()
    }

    /// Asserts that nothing was published, for `why`, and that the sidecar
    /// is linked.
    fn not_published(&self, ran: &Ran, why: &[&str]) {
        assert_eq!(ran.code, Some(1), "{ran:?}");
        ran.says("not-published", why);
        assert_eq!(self.pushed(), "");
        assert_eq!(self.added(), Vec::<String>::new());
        self.is_linked();
    }

    fn is_linked(&self) {
        let store = self.git(&["-C", "foo", "config", "oss-sidecar.store"]);
        assert_eq!(store, self.at("foo-local"));
    }

    /// Asserts that `ran` failed for `why` before anything was written or
    /// created.
    fn refused(&self, ran: &Ran, why: &str) {
        assert_eq!(ran.code, Some(2), "{ran:?}");
        assert!(ran.err.contains(why), "no {why:?} in {ran:?}");
        assert!(!fs::exists(self.at("foo-local")).unwrap());
        assert!(!self.asked().iter().any(|args| args.contains("POST")));
    }
}

/// The two ends of a new terminal: ours and the command's.
fn terminal() -> (File, OwnedFd) {
    let (mut ours, mut its) = (0, 0);
    let null = std::ptr::null_mut();
    // SAFETY: both numbers are written before they are read.
    let opened = unsafe { libc::openpty(&mut ours, &mut its, null, null.cast(), null.cast()) };
    assert_eq!(opened, 0);
    // SAFETY: openpty returned them, and nothing else owns them.
    let (ours, its) = unsafe { (OwnedFd::from_raw_fd(ours), OwnedFd::from_raw_fd(its)) };
    for fd in [&ours, &its] {
        rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC).unwrap();
    }
    (File::from(ours), its)
}

/// What is said on a terminal, as it comes, and that it ended.
struct Said {
    text: Arc<Mutex<Vec<u8>>>,
    reader: JoinHandle<()>,
}

impl Said {
    fn on(mut terminal: File) -> Said {
        let text = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&text);
        let reader = std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            // Linux ends it with an error once the command has gone.
            while let Ok(read @ 1..) = terminal.read(&mut buffer) {
                kept.lock().unwrap().extend(&buffer[..read]);
            }
        });
        Said { text, reader }
    }

    fn so_far(&self) -> String {
        let text = self.text.lock().unwrap().clone();
        String::from_utf8(text).unwrap().replace("\r\n", "\n")
    }

    fn at_the_end(self) -> String {
        while !self.reader.is_finished() {
            std::thread::sleep(PAUSE);
        }
        self.so_far()
    }
}

const PAUSE: Duration = Duration::from_millis(10);

/// Waits for `done`, which must come well before the time a test has.
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(PAUSE);
    }
}

/// Starts `command` in a process group of its own at a terminal, on which
/// `typed` was typed. What it says on stderr is read there, with what was
/// typed.
fn start(command: &mut Command, typed: &str) -> (Child, File, Said) {
    let (mut ours, its) = terminal();
    ours.write_all(typed.as_bytes()).unwrap();
    let child = command
        .process_group(0)
        .stdin(its.try_clone().unwrap())
        .stdout(Stdio::piped())
        .stderr(its)
        .spawn()
        .unwrap();
    // It holds the ends of the terminal that the child has.
    command.stdin(Stdio::null()).stderr(Stdio::null());
    let said = Said::on(ours.try_clone().unwrap());
    (child, ours, said)
}

/// Runs `command` at a terminal on which `typed` was typed.
fn run(mut command: Command, typed: &str) -> Ran {
    let (child, _terminal, said) = start(&mut command, typed);
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    Ran::read(out.status.code(), &text, said.at_the_end())
}

// --- ordinary use -------------------------------------------------------------

#[test]
fn creates_pushes_and_links() {
    let fx = Remote::new();
    let ran = fx.run();
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let store = fx.at("foo-local");
    assert_eq!(fx.pushed(), format!("refs/heads/main {}", fx.head()));
    ran.says("created", &[&format!("{NAME}, private, on GitHub")]);
    ran.says("pushed", &[&format!("main to {NAME}")]);
    ran.says("set", &[&format!("origin of {store}"), "main, to", URL]);
    fx.is_linked();

    // The question, and how far it is.
    let question = format!("Create the private repository {NAME} and push the first commit to it?");
    assert!(ran.err.contains(&question), "{ran:?}");
    let told = format!(
        "oss-sidecar new: {store} is made; creating {NAME}\n\
         oss-sidecar new: {NAME} is created; checking it\n\
         oss-sidecar new: {NAME} is private; pushing main to it\n\
         oss-sidecar new: main is pushed to {NAME}\n"
    );
    assert!(ran.err.ends_with(&told), "{ran:?}");

    let asked = [USER, PROTOCOL, CREATE, READ, "auth git-credential get"];
    assert_eq!(fx.asked(), asked);
    let of = |args: &[&str]| fx.git(&[&["-C", "foo-local"], args].concat());
    assert_eq!(of(&["rev-parse", "origin/main"]), fx.head());
    assert_eq!(of(&["rev-parse", "--abbrev-ref", "@{u}"]), "origin/main");
    let added = [
        "remote.origin.url",
        "remote.origin.fetch",
        "branch.main.remote",
        "branch.main.merge",
    ];
    assert_eq!(fx.added(), added);

    // The transport had the checked URL itself, not the name origin, and
    // the credentials of the one host.
    let log = fs::read_to_string(fx.at("transport.log")).unwrap();
    assert!(
        log.starts_with(&format!("remote {URL}\nurl {URL}\n")),
        "{log}"
    );
    assert!(log.contains("http.followredirects=false"), "{log}");
    let passwords = log.lines().filter(|line| line.starts_with("password"));
    let passwords: Vec<&str> = passwords.collect();
    assert_eq!(passwords, ["password for github.com: secret"]);
}

#[test]
fn neither_the_users_config_nor_the_environment_reaches_the_push() {
    let fx = Remote::new();
    fx.git(&["init", "-q", "--bare", "elsewhere.git"]);
    let elsewhere = fx.at("elsewhere.git");
    fx.configure(&format!(
        "[url \"{elsewhere}\"]\n\tinsteadOf = https://github.com/me/\n\
         \tpushInsteadOf = https://github.com/me/\n\
         [remote \"origin\"]\n\tpushurl = {elsewhere}\n\
         [http]\n\tfollowRedirects = true\n"
    ));
    let mut command = fx.command(&[]);
    for (name, value) in [
        ("GIT_ASKPASS", "/bin/false"),
        ("SSH_ASKPASS", "/bin/false"),
        ("GIT_TRACE_PACKET", &fx.at("trace")),
        ("GIT_CURL_VERBOSE", "1"),
        ("GH_TOKEN", "t"),
        ("GH_DEBUG", "api"),
        ("DEBUG", "1"),
    ] {
        command.env(name, value);
    }
    let ran = run(command, "yes\n");
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(fx.pushed().starts_with("refs/heads/main "));
    assert_eq!(fx.git(&["-C", "elsewhere.git", "for-each-ref"]), "");
    let origin = ["-C", "foo-local", "config", "--local", "remote.origin.url"];
    assert_eq!(fx.git(&origin), URL);
    let log = fs::read_to_string(fx.at("transport.log")).unwrap();
    assert!(!log.contains("global"), "{log}");
    let env = log.lines().filter(|line| line.starts_with("env "));
    let env: Vec<&str> = env.filter(|line| !line.starts_with("env GH_")).collect();
    assert_eq!(env, Vec::<&str>::new());
    // github.com keeps the token, and no call logs its requests.
    let calls = fs::read_to_string(fx.at("gh.log")).unwrap();
    assert_eq!(calls.lines().count(), 5);
    assert!(
        calls.lines().all(|call| call.ends_with("|token")),
        "{calls}"
    );
}

#[test]
fn ssh_is_set_for_origin_after_the_push() {
    let mut fx = Remote::new();
    fx.answer(PROTOCOL, "echo ssh");
    let ran = fx.run();
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(fx.pushed().starts_with("refs/heads/main "));
    let origin = ["-C", "foo-local", "remote", "get-url", "origin"];
    assert_eq!(fx.git(&origin), "git@github.com:me/foo-local.git");

    let mut fx = Remote::new();
    fx.answer(PROTOCOL, "echo ssh");
    fx.answer(READ, &say(&REPO.replace("git@github.com", "git@h.example")));
    let ran = fx.run();
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("note", &["origin uses HTTPS"]);
    assert_eq!(fx.git(&origin), URL);
}

#[test]
fn another_host_gets_its_own_token_alone() {
    let mut fx = Remote::new();
    for (args, body) in [
        (USER, say(r#"{"login": "me_co"}"#)),
        (PROTOCOL, say("ssh")),
        (CREATE, say(REPO)),
        ("api --hostname github.com repos/me_co/foo-local", say(REPO)),
    ] {
        let body = body.replace("me/foo-local", "me_co/foo-local");
        fx.answer(
            &args.replace("github.com", "ghe.example"),
            &body.replace("github.com", "ghe.example"),
        );
    }
    let mut command = fx.command(&[]);
    command.env("GH_HOST", "GHE.example").env("GH_TOKEN", "t");
    let ran = run(command, "Y\n");
    assert_eq!(ran.code, Some(0), "{ran:?}");
    ran.says("created", &["ghe.example/me_co/foo-local, private"]);
    let origin = ["-C", "foo-local", "remote", "get-url", "origin"];
    assert_eq!(fx.git(&origin), "git@ghe.example:me_co/foo-local.git");
    let calls = fs::read_to_string(fx.at("gh.log")).unwrap();
    assert!(!calls.contains("token"), "{calls}");
    let log = fs::read_to_string(fx.at("transport.log")).unwrap();
    assert!(log.contains("password for ghe.example: secret"), "{log}");
    assert!(!log.contains("password for github.com"), "{log}");
}

#[test]
fn a_branch_name_is_kept_exactly() {
    let fx = Remote::new();
    fx.configure("[init]\n\tdefaultBranch = \"main\u{a0}\"\n");
    let ran = fx.run();
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let head = fx.head();
    assert_eq!(fx.pushed(), format!("refs/heads/main\u{a0} {head}"));
    let merge = ["-C", "foo-local", "config", "-z", "branch.main\u{a0}.merge"];
    assert_eq!(fx.git(&merge), "refs/heads/main\u{a0}\0");
}

// --- before anything is written -----------------------------------------------

#[test]
fn only_a_yes_at_a_terminal_starts_it() {
    let fx = Remote::new();
    for typed in ["n\n", "\n", "yep\n", "\u{4}"] {
        let ran = run(fx.command(&[]), typed);
        fx.refused(&ran, "was not confirmed; nothing was written");
    }
    // The question must be seen as well as answered.
    let asked = fx.asked().len();
    for (typed, seen) in [(false, false), (true, false), (false, true)] {
        let (ours, its) = terminal();
        let end = |here| match here {
            true => Stdio::from(its.try_clone().unwrap()),
            false => Stdio::null(),
        };
        let mut command = fx.command(&[]);
        let ran = command.stdin(end(typed)).stderr(end(seen)).output();
        assert_eq!(ran.unwrap().status.code(), Some(2), "{typed} {seen}");
        assert!(!fs::exists(fx.at("foo-local")).unwrap());
        drop(ours);
    }
    assert_eq!(fx.asked().len(), asked);
}

#[test]
fn what_is_unsettled_stops_it_before_the_question() {
    let mut fx = Remote::new();
    for (args, name, value, why) in [
        (&["--name", "foo.git"][..], "X", "", "pass --name"),
        (&[], "GIT_SSL_NO_VERIFY", "1", "GIT_SSL_NO_VERIFY is set"),
        (&[], "GH_HOST", "bad host", "GH_HOST is not a host name"),
        (&[], "PATH", &fx.at("wrapped"), "gh is not installed"),
    ] {
        let mut command = fx.command(args);
        command.env(name, value);
        let ran = run(command, "y\n");
        fx.refused(&ran, why);
        assert!(!ran.err.contains("Create the"), "{ran:?}");
    }
    let hint = "gh: This API operation needs the \"x\" scope. To request it, run: gh auth";
    for (args, body, why) in [
        (PROTOCOL, "echo git", "neither https nor ssh"),
        (USER, "echo '{}'", "gave no login"),
        (USER, "echo no", "could not be read"),
        (
            USER,
            &refuse(&format!("gh: Not Found (HTTP 404)\n{hint}"), ""),
            &format!("github.com is not known: gh failed: gh: Not Found (HTTP 404); {hint}"),
        ),
    ] {
        fx.answer(args, body);
        let ran = fx.run();
        fx.refused(&ran, why);
        assert!(!ran.err.contains("Create the"), "{ran:?}");
    }
}

// --- the creation ---------------------------------------------------------------

#[test]
fn a_refused_creation() {
    let hint = "gh: This API operation needs the \"repo\" scope. To request it, run: \
                gh auth refresh -h github.com -s repo";
    for (stderr, body, says) in [
        // What gh 2.106.1 wrote for a name already taken on github.com.
        (
            "gh: Repository creation failed. (HTTP 422)",
            r#"{"message": "Repository creation failed.", "errors": [{"code": "custom",
            "message": "name already exists on this account"}], "status": "422"}"#,
            "name already exists on this account; gh: Repository creation failed. (HTTP 422);",
        ),
        (
            &format!("gh: Not Found (HTTP 404)\n{hint}"),
            r#"{"message": "Not Found"}"#,
            &format!("gh: Not Found (HTTP 404); {hint};"),
        ),
        ("gh: HTTP 422", "<html>", "gh: HTTP 422;"),
        (
            "gh: Failed, see https://u:secret@x.example/ (HTTP 422)",
            "",
            "gh: Failed, see https://x.example/ (HTTP 422);",
        ),
    ] {
        let mut fx = Remote::new();
        fx.answer(CREATE, &refuse(stderr, body));
        let ran = fx.run();
        let refused = format!("GitHub refused to create {NAME}: {says}");
        let by_hand = format!(
            "run git -C {0} remote add origin <its URL>, then oss-sidecar doctor there to see \
             that it is private, then git -C {0} push -u origin main",
            fx.at("foo-local")
        );
        fx.not_published(&ran, &[&refused, "create a private repository", &by_hand]);
        assert!(!ran.err.contains("is created"), "{ran:?}");
        assert!(!fx.asked().contains(&READ.to_owned()));
    }
}

#[test]
fn a_creation_that_may_have_happened() {
    let errors = r#"{"errors": [{"message": "name already exists on this account"}]}"#;
    for (body, why) in [
        (
            refuse(
                "gh: upstream said (HTTP 422) earlier; Server Error (HTTP 502)",
                errors,
            ),
            "Server Error (HTTP 502)",
        ),
        // A list of errors comes without the status when the body has no
        // message (gh 2.106.1), and only the first line counts.
        (refuse("gh: x\ngh: y (HTTP 422)", errors), "gh: x; gh: y"),
        ("kill -9 $$".to_owned(), "exit -9"),
        (say("no"), "does not name it"),
        (say(&REPO.replace("7,", "7.0,")), "does not name it"),
        (
            say(&REPO.replace("me/foo-local\"", "me/foo-local-1\"")),
            "does not name it",
        ),
    ] {
        let mut fx = Remote::new();
        fx.answer(CREATE, &body);
        let ran = fx.run();
        let by_hand = format!("remote add origin {URL}, then oss-sidecar doctor");
        let unknown = format!("whether {NAME} was created is unknown: ");
        fx.not_published(&ran, &[&unknown, why, "once it is there", &by_hand]);
        assert!(!format!("{ran:?}").contains("already exists"), "{ran:?}");
        assert!(!fx.asked().contains(&READ.to_owned()));
    }
}

#[test]
fn a_config_that_a_hook_changed_stops_it_before_the_creation() {
    let fx = Remote::new();
    fx.hook(
        "post-commit",
        "git config url.https://u:secret@h.example/.insteadOf https://github.com/",
    );
    let ran = fx.run();
    assert_eq!(ran.code, Some(1), "{ran:?}");
    let why = "holds url.https://h.example/.insteadof, as a Git hook";
    ran.says("not-published", &[why, &format!("{NAME} was not created")]);
    assert_eq!(fx.asked(), [USER, PROTOCOL]);
    fx.is_linked();
}

// --- between the creation and the push --------------------------------------------

#[test]
fn a_repository_that_is_not_the_one_expected_gets_no_push() {
    for (from, to, why) in [
        ("7,", "8,", "another repository"),
        ("7,", "7.0,", "another repository"),
        ("7,", "true,", "another repository"),
        ("\"me/foo-local\"", "\"ME/foo-local\"", "another repository"),
        ("\"private\": true", "\"private\": false", "it is private"),
        ("\"private\",", "\"public\",", "it is private"),
        ("\"private\",", "null,", "it is private"),
        ("m/me/foo-local.git", "m/ME/foo-local.git", "another URL"),
        ("https://github.com", "https://h.example", "another URL"),
    ] {
        let mut fx = Remote::new();
        let answer = REPO.replacen(from, to, 1);
        assert_ne!(answer, REPO);
        fx.answer(READ, &say(&answer));
        let ran = fx.run();
        let created = format!("{NAME} was created, but GitHub ");
        fx.not_published(&ran, &[&created, why, "nothing was pushed to it"]);
        // Nothing more, such as a DELETE.
        assert_eq!(fx.asked(), [USER, PROTOCOL, CREATE, READ]);
    }
}

#[test]
fn a_repository_that_cannot_be_read_again_gets_no_push() {
    for (body, why) in [
        (refuse("gh: HTTP 502", ""), "gh failed: gh: HTTP 502"),
        (say(&"[".repeat(100_000)), "could not be read"),
    ] {
        let mut fx = Remote::new();
        fx.answer(READ, &body);
        fx.not_published(&fx.run(), &[&format!("{NAME} was created, but gh"), why]);
    }
}

#[test]
fn a_config_that_changed_meanwhile_stops_the_push() {
    let mut fx = Remote::new();
    let git = fx.at("bin/git");
    let store = fx.at("foo-local");
    let set = format!("'{git}' -C '{store}' config remote.origin.pushurl /elsewhere");
    fx.answer(READ, &format!("{set}; {}", say(REPO)));
    let ran = fx.run();
    assert_eq!(ran.code, Some(1), "{ran:?}");
    let why = ["was created, but", "holds remote.origin.pushurl", "nothing"];
    ran.says("not-published", &why);
    assert_eq!(fx.pushed(), "");
    assert_eq!(fx.added(), ["remote.origin.pushurl"]);
}

// --- the push and after it ----------------------------------------------------------

#[test]
fn a_failed_push_leaves_no_origin() {
    let fx = Remote::new();
    fx.transport("echo \"fatal: unable to access 'https://u:secret@h.example/': no\" >&2; exit 1");
    let ran = fx.run();
    let failed = format!("the push to {NAME} failed: ");
    let why = "unable to access 'https://h.example/': no";
    let by_hand = format!("remote add origin {URL}, then oss-sidecar doctor");
    fx.not_published(&ran, &[&failed, why, "is unknown", &by_hand]);
    ran.says("created", &[NAME, "private"]);
    assert!(!ran.err.contains("is pushed"), "{ran:?}");

    // To go on over SSH, which `gh` is set to use.
    let mut fx = Remote::new();
    fx.answer(PROTOCOL, "echo ssh");
    fx.transport("exit 1");
    let ssh = "remote add origin git@github.com:me/foo-local.git,";
    fx.not_published(&fx.run(), &[&failed, ssh]);
}

#[test]
fn what_could_not_be_set_after_the_push_is_said() {
    let doctor = "oss-sidecar doctor";
    for (failing, added) in [
        ("remote add", 0),
        ("update-ref refs/r", 2),
        ("branch --q", 2),
    ] {
        let fx = Remote::new();
        let mut command = fx.command(&[]);
        let first = format!("case \"$*\" in *'{failing}'*) echo no >&2; exit 128;; esac");
        let broken = fx.git_after("broken", &first);
        // The one that stops comes first, the one for the transport next.
        let script = fs::read_to_string(format!("{broken}/git")).unwrap();
        let script = script.replace(&fx.at("bin/git"), &fx.at("wrapped/git"));
        executable(&format!("{broken}/git"), &script, 0o755);
        command.env("PATH", format!("{broken}:{}", fx.at("bin")));
        let ran = run(command, "y\n");
        assert_eq!(ran.code, Some(1), "{ran:?}");
        ran.says("pushed", &[NAME]);
        ran.says(
            "not-set",
            &["upstream of main", ": no;", "push -u origin main"],
        );
        // `origin` is to be added only where it is missing.
        let mut lines = ran.lines.iter().filter(|(state, _)| state == "not-set");
        assert_eq!(lines.next().unwrap().1.contains(doctor), added == 0);
        assert!(!ran.states().contains(&"not-published"), "{ran:?}");
        assert!(fx.pushed().starts_with("refs/heads/main "));
        assert_eq!(fx.added().len(), added);
        fx.is_linked();
    }
}

#[test]
fn a_failed_link_exits_2_and_keeps_what_was_found() {
    let mut fx = Remote::new();
    // It turns up after the checks that come before the sidecar.
    let link = format!(
        "'{}' -C '{}' config oss-sidecar.store /elsewhere",
        fx.at("bin/git"),
        fx.at("foo")
    );
    fx.answer(CREATE, &format!("{link}; {}", refuse("gh: HTTP 403", "")));
    let ran = fx.run();
    assert_eq!(ran.code, Some(2), "{ran:?}");
    ran.says("not-published", &["refused to create"]);
    assert!(ran.err.contains("run there resumes"), "{ran:?}");
}

// --- Ctrl-C ---------------------------------------------------------------------------

/// Sends SIGINT as a terminal does, and returns the status and what was
/// said by then.
fn interrupt(mut child: Child, said: Said) -> (Option<i32>, String) {
    // SAFETY: a plain system call on the group of a child not yet reaped.
    let signal = |signal| unsafe { libc::killpg(child.id() as i32, signal) };
    assert_eq!(signal(libc::SIGINT), 0);
    let end = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > end {
            // SAFETY: as above.
            unsafe { libc::killpg(child.id() as i32, libc::SIGKILL) };
            child.wait().unwrap();
            panic!("still running after SIGINT");
        }
        std::thread::sleep(PAUSE);
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.stdout.is_empty(), "{out:?}");
    (out.status.code(), said.at_the_end())
}

#[test]
fn an_interrupted_push_tells_how_far_it_came() {
    let fx = Remote::new();
    let pid = fx.at("pid");
    fx.transport(&format!("echo $$ > '{pid}'; exec sleep 30"));
    let (child, _terminal, said) = start(&mut fx.command(&[]), "y\n");
    let transport = written(&pid);
    let (code, said) = interrupt(child, said);
    assert_eq!(code, Some(130), "{said}");
    let last = format!("{NAME} is private; pushing main to it\n");
    assert!(said.ends_with(&last), "{said}");
    assert!(gone(transport));
    assert_eq!(fx.added(), Vec::<String>::new());
}

#[test]
fn an_interrupted_question_writes_nothing() {
    let fx = Remote::new();
    let (child, _terminal, said) = start(&mut fx.command(&[]), "");
    wait_until("no question", || said.so_far().contains("[y/N] "));
    let (code, said) = interrupt(child, said);
    assert_eq!(code, Some(130), "{said}");
    assert!(!fs::exists(fx.at("foo-local")).unwrap());
}

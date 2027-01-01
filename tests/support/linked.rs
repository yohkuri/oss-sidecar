//! A checkout linked to its sidecar, for the tests that run the command
//! with the real Git.

use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use oss_sidecar::base::json::{self, Value};
use oss_sidecar::base::shlex::quote;

use super::{TestDir, executable, kill_left};

/// A checkout of github.com/example/foo in `foo`, linked to the sidecar
/// `foo-local` beside it, for commands with the real Git. Only `bin` is on
/// their PATH, which holds Git and what a test puts there.
pub struct Linked {
    _dir: TestDir,
    root: String,
}

/// Where Claude Code's settings are in a worktree.
pub const SETTINGS: &str = ".claude/settings.local.json";

/// The user's Git config, which only [`Linked::configure`] makes.
const GLOBAL_CONFIG: &str = "home/.gitconfig";

impl Linked {
    pub fn new() -> Linked {
        let fx = Linked::unlinked();
        fx.link(&fx.at("foo-local"));
        fx
    }

    /// The checkout and its sidecar, with no link yet.
    pub fn unlinked() -> Linked {
        let fx = Linked::checkout();
        fx.git(&["init", "-q", "foo-local"]);
        std::fs::create_dir(fx.at("foo-local/.sidecar")).unwrap();
        fx.manifest(1, "");
        fx
    }

    /// Makes the directory that the checkout is in a repository too.
    pub fn around(&self) {
        std::fs::remove_file(self.at(".gitignore")).unwrap();
        self.git(&["init", "-q", "."]);
    }

    /// The checkout alone, with no sidecar beside it.
    pub fn checkout() -> Linked {
        let dir = TestDir::new();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let root = root.to_str().unwrap().to_owned();
        let fx = Linked { _dir: dir, root };
        // For a repository around the temporary directory, if there is one.
        put(&fx.at(".gitignore"), "*\n");
        std::fs::create_dir(fx.at("home")).unwrap();
        std::fs::create_dir(fx.at("bin")).unwrap();
        // The Git itself, as macOS's /usr/bin/git looks for it at every start.
        // No symlink: Apple's Git takes the directory above a `bin` that it is
        // started from for its own, and finds none of its programs there.
        let mut git = fx.isolated(Command::new("git"));
        git.env("PATH", std::env::var_os("PATH").unwrap());
        let (code, path, err) = told(git.arg("--exec-path"));
        assert_eq!(code, Some(0), "{err}");
        let git = format!("{}/git", path.trim_end());
        let git = format!("#!/bin/sh\nexec {} \"$@\"\n", quote(&git));
        executable(&fx.at("bin/git"), &git, 0o755);
        fx.git(&["init", "-q", "-b", "main", "foo"]);
        let origin = "https://github.com/example/foo.git";
        fx.git(&["-C", "foo", "remote", "add", "origin", origin]);
        fx
    }

    /// Adds `lines` to the user's Git config, which is empty at first.
    pub fn configure(&self, lines: &str) {
        let mut options = std::fs::OpenOptions::new();
        let config = options
            .create(true)
            .append(true)
            .open(self.at(GLOBAL_CONFIG));
        config.unwrap().write_all(lines.as_bytes()).unwrap();
    }

    /// Lets Git commit in every repository.
    pub fn identify(&self) {
        self.configure("[user]\n\tname = a\n\temail = a@example.com\n");
    }

    /// The Git config that registers the guard, as `setup git` prints it.
    pub fn guard_config(&self) -> String {
        let args = ["setup", "git", "--exe", env!("CARGO_BIN_EXE_oss-sidecar")];
        let (code, out, err) = self.run("home", &args);
        assert_eq!(code, Some(0), "{err}");
        out
    }

    /// Makes every repository run the shell script `body` as its Git hook
    /// `hook`.
    pub fn hook(&self, hook: &str, body: &str) {
        let hooks = self.at("hooks");
        if !std::fs::exists(&hooks).unwrap() {
            std::fs::create_dir(&hooks).unwrap();
            self.configure(&format!("[core]\n\thooksPath = {hooks}\n"));
        }
        // Only `bin` is on the PATH of the tests.
        let script = format!("#!/bin/sh\nPATH=$PATH:/bin:/usr/bin\n{body}\n");
        executable(&format!("{hooks}/{hook}"), &script, 0o755);
    }

    pub fn at(&self, name: &str) -> String {
        format!("{}/{name}", self.root)
    }

    /// Where the file at `path` in the translation set `set` is.
    pub fn in_set(&self, set: &str, path: &str) -> String {
        self.at(&format!("foo-local/translations/{set}/{path}"))
    }

    /// Whether the tests run as root, whom permissions do not stop.
    pub fn as_root(&self) -> bool {
        std::fs::metadata(self.at("foo")).unwrap().uid() == 0
    }

    pub fn chmod(&self, path: &str, mode: u32) {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(self.at(path), mode).unwrap();
    }

    pub fn link(&self, store: &str) {
        self.git(&["-C", "foo", "config", "oss-sidecar.store", store]);
    }

    /// Writes the sidecar's manifest, with `rest` after what it must hold.
    pub fn manifest(&self, version: u32, rest: &str) {
        let text = format!("version = {version}\npublic = \"github.com/example/foo\"\n{rest}");
        std::fs::write(self.at("foo-local/.sidecar/manifest.toml"), text).unwrap();
    }

    /// Makes the sidecar `<name>-local` of `github.com/example/<name>`.
    pub fn sidecar_of(&self, name: &str) {
        let store = format!("{name}-local");
        self.git(&["init", "-q", &store]);
        let manifest = format!("version = 1\npublic = \"github.com/example/{name}\"\n");
        put(
            &self.at(&format!("{store}/.sidecar/manifest.toml")),
            manifest,
        );
        put(&self.at(&format!("{store}/.gitignore")), "/.state/\n");
    }

    /// Commits all that is in the sidecar.
    pub fn commit_sidecar(&self, message: &str) {
        self.git(&["-C", "foo-local", "add", "-A"]);
        let commit = ["-C", "foo-local", "commit", "-q", "-m", message];
        self.git(&[&IDENTITY[..], &commit].concat());
    }

    /// Writes the file `path` of the checkout and stages it, ignored or not.
    pub fn stage(&self, path: &str, text: impl AsRef<[u8]>) {
        put(&self.at(&format!("foo/{path}")), text);
        self.git(&["-C", "foo", "add", "-f", "--", path]);
    }

    /// Commits what is staged in the checkout, whatever the guard says.
    pub fn commit(&self, message: &str) {
        let args = ["-C", "foo", "commit", "-q", "--no-verify", "--allow-empty"];
        self.git(&[&IDENTITY[..], &args, &["-m", message]].concat());
    }

    /// Adds the worktree `name` beside the checkout, on a branch of that name
    /// without a commit.
    pub fn worktree(&self, name: &str) {
        let path = format!("../{name}");
        let args = ["-C", "foo", "worktree", "add", "-q", "--orphan", &path];
        self.git(&args);
    }

    pub fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.at(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    pub fn json(&self, path: &str) -> Value {
        json::loads_bytes(self.read(path).as_bytes()).unwrap()
    }

    /// The ownership record of the checkout.
    pub fn record(&self) -> Value {
        self.json("foo/.git/oss-sidecar/owned.json")
    }

    pub fn set_record(&self, record: &Value) {
        put(
            &self.at("foo/.git/oss-sidecar/owned.json"),
            record.to_string(),
        );
    }

    /// Claude Code's settings in the checkout.
    pub fn settings(&self) -> Value {
        self.json(&format!("foo/{SETTINGS}"))
    }

    /// Gives `foo-local` the remote github.com/me/foo-local.
    pub fn publish(&self) {
        let url = "https://github.com/me/foo-local";
        self.git(&["-C", "foo-local", "remote", "add", "origin", url]);
    }

    /// Has `gh` tell the visibility of github.com/me/foo-local.
    pub fn visibility(&self, visibility: &str) {
        let answer =
            format!("{{\"full_name\": \"me/foo-local\", \"visibility\": \"{visibility}\"}}");
        let script = format!(
            "#!/bin/sh\n[ \"$*\" = 'api --hostname github.com repos/me/foo-local' ] || exit 9\n\
             echo '{answer}'\n"
        );
        executable(&self.at("bin/gh"), &script, 0o755);
    }

    pub fn isolated(&self, mut command: Command) -> Command {
        for (key, _) in std::env::vars_os() {
            if key.to_str().is_some_and(|key| key.starts_with("GIT_")) {
                command.env_remove(key);
            }
        }
        command
            // Where the user's own ignore file and the agents' configs are.
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .stdin(Stdio::null())
            .current_dir(&self.root)
            .envs(self.env(&self.at("bin")));
        command
    }

    /// What the commands of the tests set in their environment, with Git
    /// from the directory `path`.
    pub fn env(&self, path: &str) -> [(&'static str, String); 6] {
        [
            ("PATH", path.to_owned()),
            ("HOME", self.at("home")),
            ("GIT_CONFIG_GLOBAL", self.at(GLOBAL_CONFIG)),
            ("GIT_CONFIG_NOSYSTEM", "1".to_owned()),
            ("GIT_CEILING_DIRECTORIES", self.root.clone()),
            // Some tests look for what Git says.
            ("LC_ALL", "C".to_owned()),
        ]
    }

    /// Makes the personal template `name` with `files`, by their path in it,
    /// and returns its directory.
    pub fn template(&self, name: &str, files: &[(&str, &str)]) -> String {
        let root = self.at(&format!("home/.config/oss-sidecar/templates/{name}"));
        for (path, content) in files {
            put(&format!("{root}/{path}"), content);
        }
        root
    }

    /// What Git prints, without the line feed at its end.
    pub fn git(&self, args: &[&str]) -> String {
        let mut git = self.isolated(Command::new("git"));
        let (code, out, err) = told(git.args(args));
        assert_eq!(code, Some(0), "{args:?}: {err}");
        out.trim_end().to_owned()
    }

    /// A clone of `url`, or a repository without a remote, at `path`.
    pub fn clone(&self, path: &str, url: Option<&str>) -> String {
        self.git(&["init", "-q", path]);
        if let Some(url) = url {
            self.git(&["-C", path, "remote", "add", "origin", url]);
        }
        self.at(path)
    }

    /// Puts a Git first on the PATH of `command` that fails with `no` when
    /// its arguments hold `failing`.
    pub fn break_git(&self, command: &mut Command, failing: &str) {
        let first = format!("case \"$*\" in *'{failing}'*) echo no >&2; exit 128;; esac");
        let broken = self.git_after("broken", &first);
        command.env("PATH", format!("{broken}:{}", self.at("bin")));
    }

    /// A new directory `name` with a Git that runs the shell line `first`
    /// before the real one.
    pub fn git_after(&self, name: &str, first: &str) -> String {
        let dir = self.at(name);
        std::fs::create_dir(&dir).unwrap();
        let script = format!("#!/bin/sh\n{first}\nexec '{}' \"$@\"\n", self.at("bin/git"));
        executable(&format!("{dir}/git"), &script, 0o755);
        dir
    }

    /// Runs `command` with a Git that writes the shell word `shown` a line a
    /// call, and returns those lines.
    pub fn git_calls(&self, command: &mut Command, shown: &str) -> String {
        let log = self.at("spy/log");
        let spy = self.git_after("spy", &format!("echo \"{shown}\" >> '{log}'"));
        let (code, _, err) = told(command.env("PATH", &spy));
        assert_eq!(code, Some(0), "{err}");
        let calls = std::fs::read_to_string(&log).unwrap();
        std::fs::remove_dir_all(&spy).unwrap();
        calls
    }

    /// The command line `args` to run in `cwd`.
    pub fn command(&self, cwd: &str, args: &[&str]) -> Command {
        let mut command = self.isolated(oss_sidecar());
        command.args(args).current_dir(self.at(cwd));
        command
    }

    /// The exit status, stdout and stderr of the shell command line `line`,
    /// run in `cwd` as an agent runs what the tool tells it: with
    /// `oss-sidecar` on the PATH, beside Git.
    pub fn shell(&self, cwd: &str, line: &str) -> (Option<i32>, String, String) {
        let exe = self.at("bin/oss-sidecar");
        if std::fs::symlink_metadata(&exe).is_err() {
            std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_oss-sidecar"), &exe).unwrap();
        }
        let mut shell = self.isolated(Command::new("/bin/sh"));
        told(shell.args(["-c", line]).current_dir(self.at(cwd)))
    }

    /// The exit status, stdout and stderr of `args` run in `cwd`.
    pub fn run(&self, cwd: &str, args: &[&str]) -> (Option<i32>, String, String) {
        told(&mut self.command(cwd, args))
    }
}

/// The options that let Git commit.
pub const IDENTITY: [&str; 4] = ["-c", "user.name=a", "-c", "user.email=a@example.com"];

/// The exit status, stdout and stderr of `command`. One that waits for
/// something that never comes fails the test instead.
pub fn told(command: &mut Command) -> (Option<i32>, String, String) {
    let limit = Duration::from_secs(100);
    let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = command.spawn().unwrap();
    let pid = child.id();
    let (send, ended) = mpsc::channel();
    std::thread::spawn(move || send.send(child.wait_with_output()));
    let Ok(out) = ended.recv_timeout(limit) else {
        kill_left(pid as i32);
        panic!("still running after {limit:?}: {command:?}");
    };
    let out = out.unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

pub fn oss_sidecar() -> Command {
    Command::new(env!("CARGO_BIN_EXE_oss-sidecar"))
}

/// What Codex's `config.toml` says of the project at `path`, whose trust level
/// is `level`.
pub fn project(path: &str, level: &str) -> String {
    format!("[projects.\"{path}\"]\ntrust_level = \"{level}\"\n")
}

/// Writes the file, with the directories it needs.
pub fn put(path: &str, text: impl AsRef<[u8]>) {
    std::fs::create_dir_all(std::path::Path::new(path).parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

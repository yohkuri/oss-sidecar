//! A checkout and its sidecar, for the tests of `link` and `unlink`.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::process::Command;

use oss_sidecar::base::json::Value;

pub use super::linked::SETTINGS;
use super::linked::{Linked, put, told};
use super::names;

pub const DENY: &str = "Edit(/.codex/**)";

/// The checkout `foo`, not linked yet, beside its sidecar `foo-local`.
pub struct Fresh(Linked);

impl std::ops::Deref for Fresh {
    type Target = Linked;
    fn deref(&self) -> &Linked {
        &self.0
    }
}

/// What a run of `link` came to.
#[derive(Debug)]
pub struct Ran {
    pub code: Option<i32>,
    /// The state and message of each finding, without Codex's trust.
    pub lines: Vec<(String, String)>,
    pub err: String,
}

impl Ran {
    pub fn of(command: &mut Command) -> Ran {
        let (code, out, err) = told(command);
        Ran::read(code, &out, err)
    }

    /// One that exited with `code` after it printed `out` and `err`.
    pub fn read(code: Option<i32>, out: &str, err: String) -> Ran {
        let lines = out.lines().map(|line| {
            let (state, message) = line.split_once(' ').unwrap();
            (state.to_owned(), message.trim_start().to_owned())
        });
        let lines = lines.filter(|(_, message)| !message.starts_with("codex: "));
        Ran {
            code,
            lines: lines.collect(),
            err,
        }
    }

    pub fn states(&self) -> Vec<&str> {
        self.lines.iter().map(|(state, _)| state.as_str()).collect()
    }

    /// Asserts that a finding of `state` has each of `parts` in its message.
    pub fn says(&self, state: &str, parts: &[&str]) {
        let holds = |(s, message): &(String, String)| {
            s == state && parts.iter().all(|part| message.contains(part))
        };
        assert!(
            self.lines.iter().any(holds),
            "no {state} {parts:?} in {self:?}"
        );
    }
}

impl Fresh {
    pub fn new() -> Fresh {
        let fx = Linked::unlinked();
        put(&fx.at("foo-local/config.md"), "rules\n");
        put(&fx.at("foo-local/.gitignore"), "/.state/\n");
        Fresh(fx)
    }

    pub fn linked() -> Fresh {
        let fx = Fresh::new();
        assert_eq!(fx.link("foo-local", &[]).code, Some(0));
        fx
    }

    /// Linked, and then the sidecar moved to `elsewhere`.
    pub fn moved() -> Fresh {
        let fx = Fresh::linked();
        fx.move_sidecar("elsewhere");
        fx
    }

    /// The command line of `link` with `args` in `cwd`.
    pub fn link_command(&self, cwd: &str, args: &[&str]) -> Command {
        self.command(cwd, &[&["link"], args].concat())
    }

    /// Runs `link` with `args` in `cwd`.
    pub fn link(&self, cwd: &str, args: &[&str]) -> Ran {
        Ran::of(&mut self.link_command(cwd, args))
    }

    /// Whether the tests run as root, whom permissions do not stop.
    pub fn as_root(&self) -> bool {
        fs::metadata(self.at("foo")).unwrap().uid() == 0
    }

    /// Asserts that nothing the tool makes is in `worktree`.
    pub fn clean(&self, worktree: &str) {
        for name in ["GEMINI.md", ".codex", ".claude"] {
            let path = format!("{worktree}/{name}");
            assert!(!self.exists(&path), "{path} is left");
        }
    }

    /// Has the project of the linked `worktree` track a `GEMINI.md` and a
    /// `.codex/config.toml` of its own, as a pull does: Git puts them where
    /// the ignored ones are, without asking.
    pub fn take_over(&self, worktree: &str) {
        let items = ["GEMINI.md", ".codex/config.toml"];
        for item in items {
            let path = self.at(&format!("{worktree}/{item}"));
            fs::remove_file(&path).unwrap();
            fs::write(&path, "# theirs\n").unwrap();
        }
        self.git(&[&["-C", worktree, "add", "-f"], &items[..]].concat());
    }

    pub fn chmod(&self, path: &str, mode: u32) {
        fs::set_permissions(self.at(path), fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Runs `link` in `cwd` with a Git that first runs the shell line `first`.
    pub fn link_with(&self, cwd: &str, args: &[&str], first: &str) -> Ran {
        self.run_with(&mut self.link_command(cwd, args), first)
    }

    /// Runs `unlink` with `args` in `cwd`.
    pub fn unlink(&self, cwd: &str, args: &[&str]) -> Ran {
        Ran::of(&mut self.command(cwd, &[&["unlink"], args].concat()))
    }

    /// Runs `unlink` in `cwd` with a Git that first runs the shell line
    /// `first`.
    pub fn unlink_with(&self, cwd: &str, first: &str) -> Ran {
        self.run_with(&mut self.command(cwd, &["unlink"]), first)
    }

    fn run_with(&self, command: &mut Command, first: &str) -> Ran {
        let git = self.git_after("wrapped", first);
        let ran = Ran::of(command.env("PATH", &git));
        fs::remove_dir_all(git).unwrap();
        ran
    }

    /// Moves the sidecar to `name`, and returns its new path.
    pub fn move_sidecar(&self, name: &str) -> String {
        fs::rename(self.at("foo-local"), self.at(name)).unwrap();
        self.at(name)
    }

    pub fn exists(&self, path: &str) -> bool {
        fs::symlink_metadata(self.at(path)).is_ok()
    }

    /// The paths of the items in the main worktree's record.
    pub fn recorded(&self) -> Vec<String> {
        let record = self.record();
        let paths = record["items"].as_array().unwrap().iter();
        let mut paths: Vec<_> = paths
            .map(|item| item["path"].as_str().unwrap().to_owned())
            .collect();
        paths.sort();
        paths
    }

    /// The tool's own keys in the clone's config.
    pub fn config(&self) -> String {
        let args = ["-C", "foo", "config", "--local", "--list"];
        let all = self.git(&args);
        let ours = all.lines().filter(|line| line.starts_with("oss-sidecar."));
        ours.collect::<Vec<_>>().join("\n")
    }

    pub fn excluded(&self) -> Vec<String> {
        let text = self.read("foo/.git/info/exclude");
        let lines = text.lines().skip_while(|line| !line.starts_with("# >>>"));
        let patterns = lines.filter(|line| line.starts_with('/'));
        patterns.map(str::to_owned).collect()
    }

    /// The new files in `worktree` that Git shows.
    pub fn untracked(&self, worktree: &str) -> String {
        let args = ["ls-files", "--others", "--exclude-standard"];
        self.git(&[&["-C", worktree], &args[..]].concat())
    }

    /// The content of the tool's `config.toml` for the sidecar at `store`.
    pub fn codex(&self, store: &str) -> String {
        format!("[sandbox_workspace_write]\nwritable_roots = [\"{store}\"]\n")
    }

    /// Asserts that the items in `worktree` are the tool's, for `sidecar`,
    /// and that Git shows nothing.
    pub fn connected(&self, worktree: &str, sidecar: &str) {
        let store = self.at(sidecar);
        let target = fs::read_link(self.at(&format!("{worktree}/GEMINI.md"))).unwrap();
        assert_eq!(target.to_str(), Some(format!("{store}/config.md").as_str()));
        let files = names(&self.at(&format!("{worktree}/.codex")));
        assert_eq!(files, ["config.toml"]);
        let config = self.read(&format!("{worktree}/.codex/config.toml"));
        assert_eq!(config, self.codex(&store));
        let status = self.git(&["-C", worktree, "status", "--porcelain"]);
        assert_eq!(status, "");
    }
}

/// The item at `path` in the record `record`.
pub fn item<'r>(record: &'r Value, path: &str) -> &'r Value {
    let items = record["items"].as_array().unwrap();
    items.iter().find(|item| item["path"] == path).unwrap()
}

/// The entry of the record `record` for the settings of the worktree with
/// the Git directory `git_dir`.
pub fn shared<'r>(record: &'r Value, git_dir: &str) -> &'r Value {
    let id = format!("settings:{git_dir}");
    let entries = record["shared"].as_array().unwrap();
    let entry = entries.iter().find(|entry| entry["id"] == id.as_str());
    entry.unwrap_or_else(|| panic!("no {id} in {record}"))
}

/// A shell line that runs `script` once, when Git is asked for the last time
/// about `path` alone, right before the tool writes there.
pub fn before_writing(path: &str, script: &str) -> String {
    format!(
        "case \"$*\" in *'check-ignore -- {path}') [ -e \"$0.done\" ] || \
         {{ : > \"$0.done\"; PATH=/usr/bin:/bin; {script}; }};; esac"
    )
}

impl Fresh {
    /// The checkout made again with its Git directory apart, in `meta`.
    pub fn separate_git_dir() -> Fresh {
        let fx = Fresh::new();
        fs::remove_dir_all(fx.at("foo")).unwrap();
        fx.git(&["init", "-q", "--separate-git-dir", "meta", "foo"]);
        let url = "https://github.com/example/foo.git";
        fx.git(&["-C", "foo", "remote", "add", "origin", url]);
        fx
    }

    /// With a worktree `wt`, linked where Claude Code keeps the settings
    /// with each worktree.
    pub fn linked_per_worktree() -> Fresh {
        let fx = Fresh::new();
        fx.worktree("wt");
        let ran = fx.per_worktree("foo-local", &["link", "../foo"]);
        assert_eq!(ran.code, Some(0), "{ran:?}");
        fx
    }

    /// Runs `args` in `cwd` where Claude Code keeps the settings with each
    /// worktree, as it does for a checkout that is the home directory.
    pub fn per_worktree(&self, cwd: &str, args: &[&str]) -> Ran {
        Ran::of(self.command(cwd, args).env("HOME", self.at("foo")))
    }

    /// Runs `link` with `args` in `cwd`, cut off right before it writes the
    /// settings.
    pub fn link_cut_before_settings(&self, cwd: &str, args: &[&str]) {
        let cut = before_writing(SETTINGS, "kill -9 $PPID; exit");
        assert_eq!(self.link_with(cwd, args, &cut).code, None);
    }
}

/// A shell line that kills what runs Git at its `at`-th call.
pub fn cut_at(at: usize) -> String {
    format!(
        "n=0; [ -f \"$0.calls\" ] && read -r n < \"$0.calls\"; n=$((n + 1)); \
         echo $n > \"$0.calls\"; [ $n = {at} ] && kill -9 $PPID && exit"
    )
}

/// Runs `cut_off(first, step)` in each of six threads, from the next call to
/// Git and then at every sixth, and asserts that each went on past `calls`
/// calls.
pub fn cut_off_everywhere(cut_off: fn(usize, usize) -> usize, calls: usize) {
    const THREADS: usize = 6;
    std::thread::scope(|scope| {
        let runs: [_; THREADS] =
            std::array::from_fn(|i| scope.spawn(move || cut_off(i + 1, THREADS)));
        for run in runs {
            assert!(run.join().unwrap() > calls);
        }
    });
}

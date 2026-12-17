//! The guard that Git's hooks start: Python's `modules.guard`. It stops a
//! commit or a push that would carry the sidecar's path, its directory name
//! or a forbidden word into the public repository. What the hooks of a commit
//! missed or never saw, the one of a push finds in the saved commits.
//!
//! It reads Git's environment as the hook got it: `GIT_INDEX_FILE` names the
//! index being committed, a temporary one under `git commit -a`. Every match
//! stops the command, and so does whatever keeps the guard from looking. See
//! "guard" under Modules in docs/design.md.
//!
//! Words are looked for as the bytes of their UTF-8, in text of any encoding
//! and in binary files too, so a short word can match a binary by chance.
//! Nothing is decoded. An ASCII word reads the same in nearly every encoding
//! Git takes a message in; for other words, see [`message`].

mod diff;
mod message;
mod policy;
mod published;
mod push;

use std::env;
use std::ffi::OsString;
use std::fmt;
use std::fs;

use policy::Policy;
use published::Published;

use crate::base::posix_path::join;
use crate::git::{self, Call, Git, is_object_id};

/// The hooks the guard registers, in the order `setup git` prints them.
pub const EVENTS: [&str; 4] = ["pre-commit", "pre-merge-commit", "commit-msg", "pre-push"];

/// The start of the name of each config-based hook the guard registers.
pub const HOOK_PREFIX: &str = "oss-sidecar-";

/// The first Git that runs hooks named in its config.
pub const CONFIG_HOOKS: (u32, u32) = (2, 54);

/// Whether a Git of `version` runs hooks named in its config.
pub fn supports_config_hooks((major, minor, _): (u32, u32, u32)) -> bool {
    (major, minor) >= CONFIG_HOOKS
}

/// Why the guard cannot check a command, which stops it.
#[derive(Debug)]
pub struct Stop(String);

impl Stop {
    fn new(why: impl Into<String>) -> Stop {
        Stop(why.into())
    }
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Stop {}

impl From<git::Error> for Stop {
    fn from(e: git::Error) -> Stop {
        Stop(e.to_string())
    }
}

/// What a command would carry into the public repository.
pub struct Problem {
    /// Where it is and what it holds.
    pub text: String,
    /// Whether `link --allow-name` can let it pass.
    pub can_be_allowed: bool,
}

type Result<T> = std::result::Result<T, Stop>;

/// The worktree the hook runs in.
struct Repo {
    top: String,
    git_dir: String,
    common_dir: String,
}

impl Repo {
    /// None in a bare repository, where nothing is committed.
    fn find(git: &Git, cwd: &str) -> Result<Option<Repo>> {
        let args = [
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
        ];
        let paths = match git.out(&args, cwd, Call::CHECKED) {
            Ok(paths) => paths,
            Err(e) => {
                let args = ["rev-parse", "--is-bare-repository"];
                return match git.out(&args, cwd, Call::CHECKED) {
                    Ok(bare) if bare == "true" => Ok(None),
                    _ => Err(e.into()),
                };
            }
        };
        let paths: Vec<&str> = paths.split('\n').collect();
        let [top, git_dir, common_dir] = paths[..] else {
            let why = "cannot read the repository's paths; does one hold a line break?";
            return Err(Stop::new(why));
        };
        Ok(Some(Repo {
            top: top.to_owned(),
            git_dir: git_dir.to_owned(),
            common_dir: common_dir.to_owned(),
        }))
    }
}

/// Runs the guard for the Git hook `hook` with the arguments Git gave it:
/// its problems, none when the command may go on. `input` is what Git wrote
/// to a pre-push hook's standard input, and `home` the user's home directory.
pub fn run(
    git: &Git,
    home: &str,
    hook: &str,
    args: &[OsString],
    input: &[u8],
    cwd: &str,
) -> Result<Vec<Problem>> {
    let updates = push::updates(input)?;
    if hook == "pre-push" && updates.iter().all(push::Update::deletes) {
        // Nothing is published, whatever the state of the link.
        return Ok(Vec::new());
    }
    let Some(repo) = Repo::find(git, cwd)? else {
        return Ok(Vec::new());
    };
    let Some(policy) = Policy::read(git, home, &repo)? else {
        return Ok(Vec::new());
    };
    match hook {
        "pre-push" => push::check(git, &repo, &policy, args, &updates),
        // A pre-commit hook that runs after the guard's may have staged
        // more, so commit-msg checks the index again.
        "commit-msg" => {
            let file = args
                .first()
                .ok_or_else(|| Stop::new("Git named no message file"))?;
            let mut problems = message::check_file(git, &repo.top, file, &policy.words)?;
            problems.extend(check_index(git, &repo, &policy, hook)?);
            Ok(problems)
        }
        _ => check_index(git, &repo, &policy, hook),
    }
}

/// What the index that Git is about to commit adds. A merge answers only
/// for what is new against the published commits it merges too: what those
/// added is out already.
///
/// Git settles what it commits before `pre-merge-commit` and before
/// `prepare-commit-msg`, so a hook that takes a trace out of the index there,
/// ahead of the guard, hides it. `pre-push` finds it in the commit.
fn check_index(git: &Git, repo: &Repo, policy: &Policy, hook: &str) -> Result<Vec<Problem>> {
    let top = &repo.top;
    let added = diff::of_index(git, top, None)?;
    let mut matches = diff::Matches::find(&added, &policy.words)?;
    let heads = merge_heads(repo, hook);
    if let Some(public) = &policy.public
        && !matches.is_empty()
        && !heads.is_empty()
    {
        let published = Published::new(git, top, Some(public))?;
        keep_unpublished(git, top, &mut matches, &published, &heads, |head| {
            diff::of_index(git, top, Some(head))
        })?;
    }
    Ok(matches.problems())
}

/// Leaves of a merge's `matches` only what is new against those of the
/// merged commits `heads` that are published too. `compare` gives the
/// comparison with one of them.
fn keep_unpublished(
    git: &Git,
    top: &str,
    matches: &mut diff::Matches,
    published: &Published,
    heads: &[String],
    compare: impl Fn(&str) -> Result<Vec<u8>>,
) -> Result<()> {
    for head in heads {
        // Ask no more than needed: in a partial clone, another comparison
        // can fetch.
        if matches.is_empty() {
            break;
        }
        if published.holds(git, top, head)? {
            matches.keep_added(&compare(head)?)?;
        }
    }
    Ok(())
}

/// The commits being merged, or the annotated tags that name them.
///
/// An automatic merge has written no MERGE_HEAD by `pre-merge-commit`, but
/// Git names each commit in the environment; later, and when `git commit`
/// concludes a merge, MERGE_HEAD holds them. Nothing else counts, so that
/// an inherited environment exempts no commit that merges nothing.
fn merge_heads(repo: &Repo, hook: &str) -> Vec<String> {
    let mut heads: Vec<String> = if hook == "pre-merge-commit" {
        env::vars_os()
            .filter_map(|(key, _)| Some(key.to_str()?.strip_prefix("GITHEAD_")?.to_owned()))
            .collect()
    } else {
        // Without the heads, the guard only checks more.
        let heads = fs::read_to_string(join(&repo.git_dir, "MERGE_HEAD")).unwrap_or_default();
        heads.lines().map(str::to_owned).collect()
    };
    heads.retain(|head| is_object_id(head));
    heads
}

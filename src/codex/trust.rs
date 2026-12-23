//! Whether Codex trusts a checkout, as the user's `config.toml` says, which
//! the tool only reads. See "Trust is a permission of its own" in
//! docs/design.md.
//!
//! Codex decides for the `.codex/` of a worktree by the first decision it
//! finds saved: for the worktree, then for the main checkout, each in its
//! canonical spelling before the one given (measured, codex-cli 0.173.0).
//! Here the worktree is its project root, as it is unless
//! `project_root_markers` says otherwise ([`Error::Markers`]).

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::path::Path;

use toml::{Table, Value};

use crate::base::env::var;
use crate::base::posix_path::{abspath, basename, dirname, join, normpath, user_home};
use crate::base::{self, text};
use crate::fsx::{FileType, Found, path_kind, read_regular};

/// The key that makes Codex look for the project root in another way.
pub const MARKERS: &str = "project_root_markers";

/// Why it is not known what Codex trusts.
#[derive(Debug)]
pub enum Error {
    /// Codex finds no home directory, or not the one CODEX_HOME names, and
    /// does not start.
    NoHome(String),
    /// Its `config.toml` does not read, or not as Codex takes it.
    Config(String),
    /// The file at this path sets [`MARKERS`]: then the project root may be
    /// another directory, whose decision counts.
    Markers(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoHome(why) | Error::Config(why) => f.write_str(why),
            Error::Markers(path) => write!(f, "{path} sets {MARKERS}"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Trusted,
    Untrusted,
}

/// What the user's `config.toml` says of trust and of the sandbox.
#[derive(Debug)]
pub struct Config {
    pub path: String,
    /// Whether it lists `writable_roots` for the sandbox.
    pub lists_roots: bool,
    /// Whether it sets `default_permissions`, with which no `writable_roots`
    /// count (measured, codex-cli 0.179.0).
    pub sets_permissions: bool,
    /// The saved decisions, by the path as it is written there.
    projects: BTreeMap<String, Level>,
}

/// A saved decision, and the path it was saved for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub level: Level,
    pub key: String,
}

/// Reads the configuration of the user whose environment is `env`; without
/// a file, Codex's defaults. None when Codex has no home directory yet, so
/// that it has never run.
pub fn load(env: &[(OsString, OsString)]) -> Result<Option<Config>, Error> {
    let home = home(env)?;
    if !Path::new(&home).is_dir() {
        return Ok(None);
    }
    let path = join(&home, "config.toml");
    let data = read(&path)?;
    let projects = projects(&data).map_err(|why| Error::Config(format!("{path}: {why}")))?;
    if data.contains_key(MARKERS) {
        return Err(Error::Markers(path));
    }
    let sandbox = data.get("sandbox_workspace_write");
    let roots = sandbox.and_then(|sandbox| sandbox.get("writable_roots")?.as_array());
    Ok(Some(Config {
        path,
        lists_roots: roots.is_some_and(|roots| !roots.is_empty()),
        sets_permissions: data.contains_key("default_permissions"),
        projects,
    }))
}

/// The TOML file at `path`, empty when there is none.
pub fn read(path: &str) -> Result<Table, Error> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(Error::Config(format!("{path}: {e}"))),
    };
    base::toml::parse(&text).map_err(|why| Error::Config(format!("{path}: {why}")))
}

/// Fails with [`Error::Markers`] when the user's `config.toml`, or the file
/// of one of `profiles`, sets them: Codex adds the profile's before it looks
/// for the project root (measured, codex-cli 0.173.0). It uses one of them,
/// refuses a name that is not plain, and passes over a file that is missing.
pub fn check_markers(env: &[(OsString, OsString)], profiles: &[String]) -> Result<(), Error> {
    let home = home(env)?;
    let plain = |name: &&String| {
        let word = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
        !name.is_empty() && name.bytes().all(word)
    };
    let profiles = profiles.iter().filter(plain);
    let files = profiles.map(|name| format!("{name}.config.toml"));
    for file in std::iter::once("config.toml".to_owned()).chain(files) {
        let path = join(&home, &file);
        if read(&path)?.contains_key(MARKERS) {
            return Err(Error::Markers(path));
        }
    }
    Ok(())
}

/// Codex's home directory. An empty CODEX_HOME, or one that is not UTF-8,
/// counts as unset (source, codex-cli 0.173.0).
pub fn home(env: &[(OsString, OsString)]) -> Result<String, Error> {
    let explicit = var(env, "CODEX_HOME").and_then(OsStr::to_str);
    if let Some(home) = explicit.filter(|home| !home.is_empty()) {
        if !Path::new(home).is_dir() {
            let why = format!("CODEX_HOME={home} is not a directory");
            return Err(Error::NoHome(why));
        }
        return Ok(home.to_owned());
    }
    let home = user_home(var(env, "HOME")).and_then(|home| home.map(|h| abspath(&h)).transpose());
    match home {
        Ok(Some(home)) => Ok(join(&home, ".codex")),
        Ok(None) => Err(Error::NoHome(
            "Codex finds no home directory: HOME is empty or unset, and the account has none"
                .to_owned(),
        )),
        Err(e) => Err(Error::NoHome(format!("the home directory: {e}"))),
    }
}

/// The decisions in `[projects]`, or why Codex refuses the table.
fn projects(data: &Table) -> Result<BTreeMap<String, Level>, String> {
    let mut projects = BTreeMap::new();
    let Some(table) = data.get("projects") else {
        return Ok(projects);
    };
    let table = table
        .as_table()
        .ok_or("projects is not a table, which Codex refuses")?;
    for (key, project) in table {
        let level = project.as_table().map(|project| project.get("trust_level"));
        let level = match level {
            Some(None) => continue,
            Some(Some(Value::String(level))) if level == "trusted" => Level::Trusted,
            Some(Some(Value::String(level))) if level == "untrusted" => Level::Untrusted,
            _ => {
                let key = text::repr(key);
                return Err(format!(
                    "projects.{key} is not a project with a trust_level Codex reads"
                ));
            }
        };
        projects.insert(key.clone(), level);
    }
    Ok(projects)
}

impl Config {
    /// Codex's decision for the `.codex/` at the root of the worktree at
    /// `worktree`; None when none is saved.
    pub fn decide(&self, worktree: &str) -> Option<Decision> {
        if self.projects.is_empty() {
            return None;
        }
        let saved = self.saved(worktree);
        saved.or_else(|| self.saved(&main_root(worktree)?))
    }

    /// Whether Codex loads the `.codex/` in the directory `dir` of the
    /// worktree at `worktree`: a decision saved for the directory itself
    /// comes before the worktree's.
    pub fn trusts(&self, dir: &str, worktree: &str) -> bool {
        let decision = self.saved(dir).or_else(|| self.decide(worktree));
        decision.is_some_and(|decision| decision.level == Level::Trusted)
    }

    /// Whether Codex trusts the worktrees at `tops`, and what comes of it:
    /// one note for all with the same decision.
    pub fn notes(&self, tops: &[String]) -> Vec<String> {
        let mut found: Vec<(Option<Decision>, Vec<&str>)> = Vec::new();
        for top in tops {
            let decision = self.decide(top);
            match found.iter_mut().find(|(other, _)| *other == decision) {
                Some((_, tops)) => tops.push(top),
                None => found.push((decision, vec![top])),
            }
        }
        let notes = found.iter();
        notes
            .map(|(decision, tops)| note(&tops.join(", "), decision.as_ref()))
            .collect()
    }

    fn saved(&self, path: &str) -> Option<Decision> {
        [canonical(path), path.to_owned()]
            .into_iter()
            .find_map(|key| {
                let level = *self.projects.get(&key)?;
                Some(Decision { level, key })
            })
    }
}

/// What `decision` means in the worktrees that `tops` names.
fn note(tops: &str, decision: Option<&Decision>) -> String {
    let (means, sandbox) = match decision {
        Some(Decision {
            level: Level::Trusted,
            key,
        }) => {
            return format!(
                "codex: {tops}: trusted ({key}), so on every branch Codex loads what .codex/ \
                 holds, which may set the sandbox, approvals, MCP servers, hooks and exec policy \
                 rules"
            );
        }
        Some(Decision {
            level: Level::Untrusted,
            key,
        }) => (format!("marked untrusted ({key})"), ""),
        // Codex's default there (measured, codex-cli 0.179.0).
        None => ("not trusted".to_owned(), ", as it is there by default"),
    };
    format!(
        "codex: {tops}: {means}, so Codex does not load .codex/ there; {} codex starts Codex \
         with the sidecar added (--add-dir), which it can write unless its sandbox is \
         read-only{sandbox}",
        crate::NAME
    )
}

/// `path` with its symlinks resolved and, on macOS, spelled as the file
/// system has it, as Codex canonicalizes it. What does not resolve stays as
/// it is, and so matches only a key written so.
fn canonical(path: &str) -> String {
    let real = std::fs::canonicalize(path).ok();
    real.and_then(|real| real.into_os_string().into_string().ok())
        .unwrap_or_else(|| path.to_owned())
}

/// The main checkout's root as Codex finds it from the linked worktree at
/// `worktree`, which takes its trust: where the worktree's Git metadata
/// leads to and back from. None for a worktree that is not linked, and where
/// Codex finds none, as after the worktree was moved. Git answers otherwise
/// there, so it is not asked.
pub(super) fn main_root(worktree: &str) -> Option<String> {
    let git_dir = marked(worktree)?;
    if path_kind(&git_dir).ok()? != Some(FileType::Directory) {
        return None;
    }
    let real = canonical(&git_dir);
    let worktrees = dirname(&real);
    let common = dirname(worktrees);
    if basename(worktrees) != "worktrees" {
        return None;
    }
    let back = join(&real, &line(&real, "gitdir")?);
    let common_dir = join(&real, &line(&real, "commondir")?);
    if basename(&back) != ".git"
        || canonical(dirname(&back)) != canonical(worktree)
        || canonical(&common_dir) != common
    {
        return None;
    }
    let root = dirname(dirname(dirname(&git_dir)));
    let dot = join(root, ".git");
    let main = if Path::new(&dot).is_dir() {
        dot
    } else {
        marked(root)?
    };
    (canonical(&main) == common).then(|| root.to_owned())
}

/// The Git directory that a `.git` file in `directory` names.
fn marked(directory: &str) -> Option<String> {
    let text = line(directory, ".git")?;
    let target = text.strip_prefix("gitdir: ")?;
    Some(normpath(&join(directory, target)))
}

/// What the regular file `name` in `directory` holds, without the space
/// around it.
fn line(directory: &str, name: &str) -> Option<String> {
    let Ok(Found::File(data)) = read_regular(directory, name) else {
        return None;
    };
    let text = text::strip(str::from_utf8(&data).ok()?);
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::base::testdir::TestDir;
    use crate::git::fixture::Fixture;

    fn env(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        let pairs = pairs.iter();
        pairs.map(|(k, v)| (k.into(), v.into())).collect()
    }

    /// What is loaded from `text` as the `config.toml` of a Codex home.
    fn loaded(text: &str) -> Result<Config, Error> {
        let dir = TestDir::new();
        fs::write(dir.at("config.toml"), text).unwrap();
        load(&env(&[("CODEX_HOME", dir.path())])).map(Option::unwrap)
    }

    /// A configuration with these decisions saved.
    fn saved(decisions: &[(&str, &str)]) -> Config {
        let project = |(path, level): &(&str, &str)| {
            format!("[projects.\"{path}\"]\ntrust_level = \"{level}\"\n")
        };
        loaded(&decisions.iter().map(project).collect::<String>()).unwrap()
    }

    fn decision(config: &Config, worktree: &str) -> Option<(Level, String)> {
        config.decide(worktree).map(|d| (d.level, d.key))
    }

    /// A repository in `foo` with a linked worktree in `wt`.
    fn worktrees() -> (Fixture, String, String) {
        let fx = Fixture::new();
        let root = canonical(fx.path());
        fx.setup(&["init", "-q", "foo"]);
        fx.setup(&[
            "-C", "foo", "worktree", "add", "-q", "--orphan", "-b", "wt", "../wt",
        ]);
        let [foo, wt] = ["foo", "wt"].map(|name| format!("{root}/{name}"));
        (fx, foo, wt)
    }

    #[test]
    fn the_home_is_the_one_codex_takes() {
        let dir = TestDir::new();
        let (user, explicit) = (dir.at("user"), dir.at("explicit"));
        fs::create_dir_all(format!("{user}/.codex")).unwrap();
        fs::create_dir(&explicit).unwrap();
        let path = |pairs: &[(&str, &str)]| load(&env(pairs)).unwrap().map(|config| config.path);
        let of_user = Some(format!("{user}/.codex/config.toml"));
        assert_eq!(path(&[("HOME", &user)]), of_user);
        assert_eq!(path(&[("HOME", &user), ("CODEX_HOME", "")]), of_user);
        let both = [("HOME", user.as_str()), ("CODEX_HOME", &explicit)];
        assert_eq!(path(&both), Some(format!("{explicit}/config.toml")));
        // Codex has not run yet.
        assert_eq!(path(&[("HOME", &explicit)]), None);
        let relative = home(&env(&[("HOME", "rel/../me")])).unwrap();
        assert_eq!(relative, abspath("me/.codex").unwrap());
        let not_utf8 = OsStr::from_bytes(b"/\xff").to_owned();
        let mut env_ = env(&[("HOME", &user)]);
        env_.push(("CODEX_HOME".into(), not_utf8));
        assert_eq!(load(&env_).unwrap().map(|config| config.path), of_user);
        let missing = load(&env(&[("CODEX_HOME", &dir.at("missing"))]));
        assert!(matches!(missing, Err(Error::NoHome(_))), "{missing:?}");
    }

    #[test]
    fn a_config_codex_refuses_is_an_error_that_names_the_file() {
        for (text, why) in [
            ("projects = [\n", "at line"),
            ("projects = []\n", "projects is not a table"),
            ("[projects]\n\"/a\" = 1\n", "projects.'/a' is not a project"),
            (
                "[projects.\"/a\"]\ntrust_level = \"maybe\"\n",
                "projects.'/a' is not a project",
            ),
        ] {
            let error = loaded(text).unwrap_err();
            assert!(matches!(error, Error::Config(_)));
            let error = error.to_string();
            assert!(
                error.contains("/config.toml: ") && error.contains(why),
                "{error}"
            );
        }
        let deep = format!("x = {}{}\n", "[".repeat(100_000), "]".repeat(100_000));
        assert!(matches!(loaded(&deep), Err(Error::Config(_))));
        assert!(loaded("[projects.\"/a\"]\n").is_ok());
    }

    #[test]
    fn with_markers_set_it_is_not_known_what_is_trusted() {
        let text = "project_root_markers = []\n[projects.\"/a\"]\ntrust_level = \"trusted\"\n";
        let error = loaded(text).unwrap_err();
        assert!(matches!(error, Error::Markers(_)));
        let error = error.to_string();
        assert!(
            error.ends_with("/config.toml sets project_root_markers"),
            "{error}"
        );
    }

    #[test]
    fn the_decision_is_the_one_saved_for_the_checkout_itself() {
        let (fx, foo, _) = worktrees();
        let parent = dirname(&foo);
        assert_eq!(decision(&saved(&[]), &foo), None);
        // Trust in a directory does not cover what is below it.
        assert_eq!(decision(&saved(&[(parent, "trusted")]), &foo), None);
        let config = saved(&[(&foo, "untrusted")]);
        assert_eq!(
            decision(&config, &foo),
            Some((Level::Untrusted, foo.clone()))
        );

        // The canonical spelling comes first, and keys are taken as written.
        let alias = format!("{parent}/alias");
        symlink(&foo, &alias).unwrap();
        let config = saved(&[(&foo, "untrusted"), (&alias, "trusted")]);
        assert_eq!(
            decision(&config, &alias),
            Some((Level::Untrusted, foo.clone()))
        );
        let config = saved(&[(&alias, "trusted")]);
        assert_eq!(
            decision(&config, &alias),
            Some((Level::Trusted, alias.clone()))
        );
        assert_eq!(decision(&config, &foo), None);
        drop(fx);
    }

    #[test]
    fn the_canonical_spelling_is_the_file_systems() {
        let (_fx, foo, _) = worktrees();
        let upper = format!("{}/FOO", dirname(&foo));
        if Path::new(&upper).exists() {
            assert_eq!(canonical(&upper), foo);
        }
    }

    #[test]
    fn a_linked_worktree_takes_the_main_checkouts_decision_after_its_own() {
        let (_fx, foo, wt) = worktrees();
        let config = saved(&[(&foo, "trusted")]);
        assert_eq!(decision(&config, &wt), Some((Level::Trusted, foo.clone())));
        let config = saved(&[(&foo, "trusted"), (&wt, "untrusted")]);
        assert_eq!(decision(&config, &wt), Some((Level::Untrusted, wt)));
    }

    #[test]
    fn a_worktree_whose_metadata_does_not_lead_back_takes_nothing() {
        let (fx, foo, wt) = worktrees();
        let trusted = saved(&[(&foo, "trusted")]);
        let commondir = format!("{foo}/.git/worktrees/wt/commondir");
        fs::rename(&commondir, fx.dir.at("commondir")).unwrap();
        symlink(fx.dir.at("commondir"), &commondir).unwrap();
        assert_eq!(decision(&trusted, &wt), None);
        fs::remove_file(&commondir).unwrap();
        fs::rename(fx.dir.at("commondir"), &commondir).unwrap();
        assert!(trusted.decide(&wt).is_some());

        let moved = format!("{wt}-moved");
        fs::rename(&wt, &moved).unwrap();
        assert_eq!(decision(&trusted, &moved), None);
    }

    #[test]
    fn a_separate_git_directory_has_no_main_checkout() {
        let fx = Fixture::new();
        fx.setup(&["init", "-q", "--separate-git-dir=sep.git", "separate"]);
        assert_eq!(main_root(&fx.dir.at("separate")), None);
    }

    #[test]
    fn a_directorys_own_decision_comes_before_the_worktrees() {
        let (_fx, foo, wt) = worktrees();
        let of = |top: &str| format!("{top}/pkg");
        let config = saved(&[(&foo, "untrusted"), (&of(&foo), "trusted")]);
        assert!(config.trusts(&of(&foo), &foo));
        assert!(!config.trusts(&foo, &foo) && !config.trusts(&of(&wt), &wt));
        let config = saved(&[(&foo, "trusted"), (&of(&foo), "untrusted")]);
        assert!(!config.trusts(&of(&foo), &foo));
        assert!(config.trusts(&foo, &foo) && config.trusts(&of(&wt), &wt));
        assert!(!saved(&[]).trusts(&foo, &foo));
    }

    #[test]
    fn worktrees_with_one_decision_share_a_note() {
        let (_fx, foo, wt) = worktrees();
        let tops = [foo.clone(), wt.clone()];
        let notes = |decisions: &[(&str, &str)]| saved(decisions).notes(&tops);
        let start = "oss-sidecar codex starts Codex with the sidecar added (--add-dir), \
                     which it can write unless its sandbox is read-only";
        assert_eq!(
            notes(&[]),
            [format!(
                "codex: {foo}, {wt}: not trusted, so Codex does not load .codex/ there; {start}, as it \
                 is there by default"
            )]
        );
        let trusted = notes(&[(&foo, "trusted")]);
        let want = format!("codex: {foo}, {wt}: trusted ({foo}), so on every branch Codex loads");
        assert!(
            trusted.len() == 1 && trusted[0].starts_with(&want),
            "{trusted:?}"
        );
        let apart = notes(&[(&foo, "trusted"), (&wt, "untrusted")]);
        assert_eq!(apart.len(), 2, "{apart:?}");
        assert!(apart[0].starts_with(&format!("codex: {foo}: trusted ({foo}), ")));
        let want = format!("codex: {wt}: marked untrusted ({wt}), so Codex does not load");
        assert!(
            apart[1].starts_with(&want) && apart[1].ends_with(start),
            "{apart:?}"
        );
    }
}

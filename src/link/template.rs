//! Templates for `new`: the built-in one, and personal ones in
//! `~/.config/oss-sidecar/templates/<name>/`. A template is a directory
//! laid out as the sidecar, with `.sidecar/manifest.toml`, without
//! `version` and `public`, and `config.md`. See "Agents and templates" under
//! CLI in docs/design.md.

use std::collections::BTreeMap;
use std::io;

use rustix::fs::FileType;

use crate::base::json::Value;
use crate::base::posix_path::join;
use crate::base::shlex::quote;
use crate::base::toml;
use crate::fsx::{Component, Dir, Found};
use crate::manifest::{self, MANIFEST_PATH, SUPPORTED_VERSION};
use crate::public::RepoId;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const CONFIG_MD: &str = "config.md";

/// The most of a rule file that Antigravity reads (docs bundled with
/// Antigravity 1.5.18).
const RULE_LIMIT: u64 = 24_000;

/// The tables of the built-in template's manifest.
const MODULES: &str = r#"[handoff]
sections = ["Next", "Considered and dropped", "Done"]

[guard]
forbid = ["handoff/"]
"#;

/// The built-in template's `config.md`.
const CONFIG: &str = "# Personal instructions

This file holds the user's own instructions for this project. It lives in a
private sidecar repository beside the public checkout, and has the same
authority as AGENTS.md.

## Keeping the sidecar private

- Never write the sidecar's path, its name or anything from it into files the
  public checkout tracks, or into the public repository's commit messages,
  branch names, issues or pull requests.
- When a permission is missing, report it. Do not move personal files into
  the checkout to work around it.

## Handoff

The sidecar keeps one handoff note per branch, `handoff/<name>.md`. The
session start names the current branch's note. It is a working memo shared
by every agent.

- Read it at the start of a session. If `branch:` or `head:` differs from the
  checkout, treat the rest as stale and do not act on it.
- Before acting on it, check the working tree: the note describes
  uncommitted work too.
- Rewrite it rather than append to it. It describes the current state, not a
  log.
- Keep its header: `branch:` with the full ref on the first line, and `head:`
  with the full commit id, or `unborn`, on the second.
- Use exactly the three sections `## Next`, `## Considered and dropped` and
  `## Done`. Start each item with its claim in bold, and give
  the evidence below it.
- Leave out what `git status`, `git log` or the tests tell. Write rejected
  approaches and why, hypotheses not yet tested, and the next steps.
";

/// The files of a template, by their path with slashes: the manifest's
/// tables at [`MANIFEST_PATH`], and `config.md`, among them.
#[derive(Debug)]
pub struct Template {
    pub name: String,
    pub files: BTreeMap<String, Vec<u8>>,
}

impl Template {
    /// The built-in template.
    pub fn builtin() -> Template {
        let files = [(MANIFEST_PATH, MODULES), (CONFIG_MD, CONFIG)];
        Template {
            name: "built-in".to_owned(),
            files: files
                .map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec()))
                .into(),
        }
    }

    /// The personal template `name` in the user's home directory `home`.
    /// One that `new` would copy wrongly, or whose files `link` would
    /// refuse, is an error.
    pub fn load(home: &str, name: &str) -> Result<Template> {
        if Component::new(name).is_none() {
            return Err(format!("{} is not a template name", quote(name)).into());
        }
        let root = join(home, &format!(".config/oss-sidecar/templates/{name}"));
        let dir = Dir::open(&root).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => format!("{root}: no such template directory"),
            _ => format!("{root}: {e}"),
        })?;
        let mut files = BTreeMap::new();
        walk(&dir, &root, "", &mut files)?;
        for required in [MANIFEST_PATH, CONFIG_MD] {
            if !files.contains_key(required) {
                let why = format!("{root}/{required}: a template needs it, as a regular file");
                return Err(why.into());
            }
        }
        Ok(Template {
            name: name.to_owned(),
            files,
        })
    }

    /// The sidecar's manifest: `version` and `public`, then the template's
    /// tables. Anything `link` or `doctor` would refuse is an error.
    pub fn manifest(&self, public: &RepoId) -> Result<String> {
        let at = format!("the {} template's {MANIFEST_PATH}", self.name);
        let fragment = &self.files[MANIFEST_PATH];
        // Here, since one in the middle of the manifest is no TOML (D1).
        let fragment = fragment.strip_prefix(b"\xef\xbb\xbf").unwrap_or(fragment);
        let fragment = str::from_utf8(fragment).map_err(|e| format!("{at}: {e}"))?;
        // On its own first, so that a message names the template's lines.
        let own = toml::parse(fragment).map_err(|e| format!("{at}: {e}"))?;
        if let Some(key) = ["version", "public"]
            .into_iter()
            .find(|k| own.contains_key(*k))
        {
            return Err(format!("{at}: sets {key}, which new writes").into());
        }
        // A JSON string is a valid TOML basic string.
        let public = Value::from(public.to_string());
        let mut text = format!("version = {SUPPORTED_VERSION}\npublic = {public}\n");
        if !fragment.trim().is_empty() {
            text.push('\n');
            text.push_str(fragment);
            if !text.ends_with('\n') {
                text.push('\n');
            }
        }
        let parsed = manifest::parse(&text, &at)?;
        let unknown = parsed
            .unknown_keys
            .iter()
            .map(|key| format!("unknown key {key}"));
        let problems: Vec<String> = parsed.problems().into_iter().chain(unknown).collect();
        if !problems.is_empty() {
            return Err(format!("{at}: {}", problems.join("; ")).into());
        }
        Ok(text)
    }
}

/// Reads the files below `dir`, at `rel` in the template at `root`, into
/// `files`. Empty directories are left out: a clone would not have them.
fn walk(dir: &Dir, root: &str, rel: &str, files: &mut BTreeMap<String, Vec<u8>>) -> Result<()> {
    let shown_dir = if rel.is_empty() {
        root.to_owned()
    } else {
        join(root, rel)
    };
    let names = dir.names().map_err(|e| format!("{shown_dir}: {e}"))?;
    for name in names {
        let shown = join(&shown_dir, &name);
        let path = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        // In any case: a file system that ignores case takes `.GIT` for the
        // sidecar's own `.git`.
        let is = |reserved: &str| name.eq_ignore_ascii_case(reserved);
        if is(".git") || (rel.is_empty() && (is(".state") || is("translations"))) {
            return Err(format!("{shown}: a template holds no {name}").into());
        }
        let component = Component::of(&name);
        let failed = |e: io::Error| format!("{shown}: {e}");
        let stat = dir.stat_nofollow(component).map_err(failed)?;
        match stat.kind() {
            FileType::Directory if rel.is_empty() && is(".gitignore") => {
                let why = format!("{shown}: a directory; the sidecar's ignore rules go there");
                return Err(why.into());
            }
            FileType::Directory => {
                let child = dir.child(component, None).map_err(failed)?;
                walk(&child, root, &path, files)?;
            }
            FileType::RegularFile => {
                // Before it is read, so that a large one is not.
                if path == CONFIG_MD && stat.size() > RULE_LIMIT {
                    let size = stat.size();
                    let why = format!(
                        "{shown}: {size} bytes; Antigravity reads a rule file only up to \
                         {RULE_LIMIT} bytes"
                    );
                    return Err(why.into());
                }
                let Found::File(content) = dir.read(component).map_err(failed)? else {
                    return Err(format!("{shown}: changed while it was read").into());
                };
                files.insert(path, content);
            }
            kind => {
                let kind = match kind {
                    FileType::Symlink => "a symlink",
                    _ => "not a regular file or directory",
                };
                let why =
                    format!("{shown}: {kind}; a template holds regular files and directories only");
                return Err(why.into());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::base::testdir::TestDir;
    use crate::public::parse_public;

    fn with_manifest(fragment: &[u8]) -> Template {
        let mut template = Template::builtin();
        template.name = "mine".to_owned();
        template
            .files
            .insert(MANIFEST_PATH.to_owned(), fragment.to_vec());
        template
    }

    fn manifest(fragment: &[u8]) -> Result<String> {
        with_manifest(fragment).manifest(&parse_public("github.com/a/b").unwrap())
    }

    const HEADER: &str = "version = 1\npublic = \"github.com/a/b\"\n";

    #[test]
    fn the_manifest_puts_the_templates_tables_after_the_header() {
        let tables = "[translations]\nlang = \"ja\"\nsuffix = \"-ja\"";
        let text = manifest(tables.as_bytes()).unwrap();
        assert_eq!(text, format!("{HEADER}\n{tables}\n"));
        // A byte order mark would sit in the middle of the manifest.
        let marked = [b"\xef\xbb\xbf", tables.as_bytes()].concat();
        assert_eq!(manifest(&marked).unwrap(), text);
        assert_eq!(manifest(b"\n").unwrap(), HEADER);
        assert!(manifest(Template::builtin().files[MANIFEST_PATH].as_slice()).is_ok());
    }

    #[test]
    fn a_manifest_that_link_would_refuse_is_refused() {
        let at = "the mine template's .sidecar/manifest.toml";
        for (fragment, why) in [
            ("version = 1\n", "sets version"),
            ("public = \"github.com/a/c\"\n", "sets public"),
            ("[handoff]\nsections = [\"A\", \"A\", \"B\"]\n", "[handoff]"),
            (
                "[translations]\nlang = \"ja\"\nsufix = \"-ja\"\n",
                "unknown key",
            ),
            // The template's own line.
            ("\n[handoff\n", "at line 2"),
        ] {
            let error = manifest(fragment.as_bytes()).unwrap_err().to_string();
            assert!(error.starts_with(at) && error.contains(why), "{error}");
        }
        assert!(manifest(b"\xff").is_err());
    }

    /// The template `name` in the home directory `dir`, with `files`.
    fn template(dir: &TestDir, name: &str, files: &[(&str, &[u8])]) -> String {
        let root = dir.at(&format!(".config/oss-sidecar/templates/{name}"));
        for (path, content) in files {
            let path = join(&root, path);
            fs::create_dir_all(crate::base::posix_path::dirname(&path)).unwrap();
            fs::write(path, content).unwrap();
        }
        root
    }

    const GOOD: [(&str, &[u8]); 2] = [(MANIFEST_PATH, b""), (CONFIG_MD, b"x\n")];

    #[test]
    fn a_template_is_its_regular_files() {
        let dir = TestDir::new();
        let root = template(
            &dir,
            "mine",
            &[&GOOD[..], &[("docs/translations/a.md", b"a")]].concat(),
        );
        fs::create_dir_all(join(&root, "keep/empty")).unwrap();
        let loaded = Template::load(dir.path(), "mine").unwrap();
        let paths: Vec<&str> = loaded.files.keys().map(String::as_str).collect();
        assert_eq!(paths, [MANIFEST_PATH, CONFIG_MD, "docs/translations/a.md"]);
        assert_eq!(loaded.name, "mine");
    }

    #[test]
    fn config_md_may_hold_what_antigravity_reads() {
        let dir = TestDir::new();
        let at_limit = vec![b'x'; RULE_LIMIT as usize];
        template(&dir, "full", &[GOOD[0], (CONFIG_MD, &at_limit)]);
        assert!(Template::load(dir.path(), "full").is_ok());
        let over = vec![b'x'; RULE_LIMIT as usize + 1];
        template(&dir, "over", &[GOOD[0], (CONFIG_MD, &over)]);
        let error = Template::load(dir.path(), "over").unwrap_err().to_string();
        assert!(error.contains("24001 bytes"), "{error}");
    }
}

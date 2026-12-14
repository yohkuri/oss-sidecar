//! Reading and validating `.sidecar/manifest.toml`, from Python's
//! `manifest`.
//!
//! See "Manifest" in docs/design.md. The file is TOML 1.0 as the `toml`
//! crate reads it: a leading byte order mark and CRLF line ends are read,
//! and an integer outside the 64-bit range is an error.

use std::fmt;
use std::io;
use std::sync::LazyLock;

use regex::Regex;
use toml::{Table, Value};

use crate::base::{posix_path, text};
use crate::public::{RepoId, parse_public};

/// Where the manifest is, below the sidecar's root.
pub const MANIFEST_PATH: &str = ".sidecar/manifest.toml";
/// The newest manifest version this tool reads in full.
pub const SUPPORTED_VERSION: i64 = 1;
/// The modules a manifest can configure, each in a table of its name.
pub const MODULES: [&str; 3] = ["handoff", "translations", "guard"];

/// Why there is no manifest to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The file is missing or cannot be read.
    Unreadable(String),
    /// The file holds something that is not a valid manifest.
    Invalid(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unreadable(message) | Error::Invalid(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

/// What `[handoff]` says, and so how hooks show the branch's note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handoff {
    /// No `[handoff]` this tool can use: none, or an invalid one.
    Off,
    /// A newer manifest's `[handoff]`: its settings are not read, but the
    /// note it names keeps its place across versions, so hooks show the
    /// note's path without its freshness.
    PathOnly,
    /// A valid `[handoff]`: hooks show the note with its freshness.
    On(HandoffSettings),
}

/// A valid `[handoff]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffSettings {
    /// The three section names, in order.
    pub sections: [String; 3],
    /// The most lines a section may hold, if limited.
    pub max_section_lines: Option<i64>,
}

/// A valid `[translations]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Translations {
    /// The language of the translations, a BCP 47 tag.
    pub lang: String,
    /// What a translation's name adds before the source's extension.
    pub suffix: String,
}

/// A manifest with a supported shape: its required keys are valid, while a
/// module's table may not be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// The file, as messages name it.
    pub path: String,
    pub version: i64,
    pub public: RepoId,
    pub handoff: Handoff,
    pub translations: Option<Translations>,
    pub guard_forbid: Vec<String>,
    /// Each invalid module with the reason, in the order the modules are
    /// checked. An invalid module is off in hooks and makes `link` fail.
    pub invalid: Vec<(&'static str, &'static str)>,
    /// The keys no version of this tool knows, as `table.key`.
    pub unknown_keys: Vec<String>,
}

impl Manifest {
    /// Whether the manifest is newer than this tool, which then reads only
    /// what stays fixed across versions.
    pub fn newer(&self) -> bool {
        self.version > SUPPORTED_VERSION
    }

    fn version_problem(&self) -> Option<String> {
        self.newer().then(|| {
            format!(
                "version {} is newer than this tool supports; upgrade oss-sidecar",
                self.version
            )
        })
    }

    /// Requires a manifest this command can act on.
    pub fn require_supported(&self) -> Result<(), Error> {
        match self.version_problem() {
            Some(problem) => Err(Error::Invalid(format!("{}: {problem}", self.path))),
            None => Ok(()),
        }
    }

    /// Why the module is invalid, if it is.
    pub fn invalid_reason(&self, module: &str) -> Option<&'static str> {
        self.invalid
            .iter()
            .find(|(name, _)| *name == module)
            .map(|(_, reason)| *reason)
    }

    /// Everything that makes `link` refuse.
    pub fn problems(&self) -> Vec<String> {
        let version = self.version_problem().map(|p| format!("manifest {p}"));
        version
            .into_iter()
            .chain(
                self.invalid
                    .iter()
                    .map(|(name, reason)| format!("[{name}] {reason}")),
            )
            .collect()
    }
}

/// Reads the manifest of the sidecar at `store`.
pub fn load(store: &str) -> Result<Manifest, Error> {
    let path = posix_path::join(store, MANIFEST_PATH);
    let data = std::fs::read(&path).map_err(|e| {
        Error::Unreadable(if e.kind() == io::ErrorKind::NotFound {
            format!("{path}: no manifest")
        } else {
            format!("{path}: {e}")
        })
    })?;
    let text = String::from_utf8(data).map_err(|e| Error::Invalid(format!("{path}: {e}")))?;
    parse(&text, &path)
}

/// Reads a manifest's text; `path` names it in messages.
pub fn parse(text: &str, path: &str) -> Result<Manifest, Error> {
    let data: Table = text
        .parse()
        .map_err(|e| Error::Invalid(format!("{path}: {}", toml_error(text, &e))))?;
    validate(&data, path)
}

/// The parser's message on one line, with where it stopped as a line and a
/// column. The parser's own display quotes the line, which hook output and
/// later readers of other files should not repeat.
fn toml_error(text: &str, error: &toml::de::Error) -> String {
    let lines: Vec<&str> = error.message().lines().map(str::trim).collect();
    let span = error.span();
    let message = match (lines.is_empty(), &span) {
        (false, _) => lines.join("; "),
        // The parser gives no message when the text ends where it wants a value.
        (true, Some(span)) if span.start >= text.len() => "unexpected end of the file".to_owned(),
        (true, _) => "invalid TOML".to_owned(),
    };
    let Some(span) = span else {
        return message;
    };
    let before = text.get(..span.start).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    // The parser skips a leading byte order mark; an editor shows none.
    let before = before.strip_prefix('\u{feff}').unwrap_or(before);
    let last = before.rsplit('\n').next().unwrap_or("");
    let column = last.chars().count() + 1;
    format!("{message} (at line {line}, column {column})")
}

/// Validates already decoded TOML data; `path` names it in messages.
pub fn validate(data: &Table, path: &str) -> Result<Manifest, Error> {
    let invalid = |reason: &str| Error::Invalid(format!("{path}: {reason}"));
    let version = data
        .get("version")
        .and_then(positive_integer)
        .ok_or_else(|| invalid("version must be a positive integer"))?;
    let public = data
        .get("public")
        .and_then(Value::as_str)
        .and_then(parse_public)
        .ok_or_else(|| invalid("public must look like host/owner/name"))?;

    let mut invalid = Vec::new();
    // `[guard] forbid` stays fixed across versions, so it is read even from a
    // newer manifest.
    let guard_forbid = module(data, "guard", check_guard, &mut invalid).unwrap_or_default();
    let (handoff, translations) = if version > SUPPORTED_VERSION {
        let shown = data.get("handoff").is_some_and(Value::is_table);
        (
            if shown {
                Handoff::PathOnly
            } else {
                Handoff::Off
            },
            None,
        )
    } else {
        let handoff = module(data, "handoff", check_handoff, &mut invalid);
        let translations = module(data, "translations", check_translations, &mut invalid);
        (handoff.map_or(Handoff::Off, Handoff::On), translations)
    };
    Ok(Manifest {
        path: path.to_owned(),
        version,
        public,
        handoff,
        translations,
        guard_forbid,
        invalid,
        unknown_keys: unknown_keys(data),
    })
}

/// The settings of the module's table, if the manifest has a valid one. An
/// invalid one is recorded in `invalid` with the reason.
fn module<T>(
    data: &Table,
    name: &'static str,
    check: fn(&Value) -> Result<T, &'static str>,
    invalid: &mut Vec<(&'static str, &'static str)>,
) -> Option<T> {
    check(data.get(name)?)
        .inspect_err(|reason| invalid.push((name, reason)))
        .ok()
}

/// The keys that no version of this tool knows: those of the top level,
/// then of `[handoff]`, `[translations]` and `[guard]`, each table's in the
/// file's order.
fn unknown_keys(data: &Table) -> Vec<String> {
    let top = data
        .keys()
        .filter(|key| !["version", "public"].contains(&key.as_str()))
        .filter(|key| !MODULES.contains(&key.as_str()))
        .cloned();
    let modules = MODULES.into_iter().flat_map(|name| {
        let known = module_keys(name);
        data.get(name)
            .and_then(Value::as_table)
            .into_iter()
            .flat_map(Table::keys)
            .filter(move |key| !known.contains(&key.as_str()))
            .map(move |key| format!("{name}.{key}"))
    });
    top.chain(modules).collect()
}

/// The keys a module's table can hold.
fn module_keys(module: &str) -> &'static [&'static str] {
    match module {
        "handoff" => &["sections", "max_section_lines"],
        "translations" => &["lang", "suffix"],
        "guard" => &["forbid"],
        _ => &[],
    }
}

fn positive_integer(value: &Value) -> Option<i64> {
    value.as_integer().filter(|&n| n > 0)
}

/// A string that is one whole line: not empty, without a line break.
fn one_line(value: &Value) -> Option<&str> {
    let s = value.as_str()?;
    (!s.is_empty() && !s.contains(text::is_line_break)).then_some(s)
}

/// The title a `## ` heading with this text gives: without surrounding
/// spaces and tabs, and without a closing run of `#`.
pub fn heading_title(text: &str) -> &str {
    let space_or_tab = [' ', '\t'];
    let title = text.trim_matches(space_or_tab);
    let before = title.trim_end_matches('#');
    // The title starts with neither, so only a title of `#`s leaves nothing.
    if before.is_empty() {
        return "";
    }
    if before.ends_with(space_or_tab) {
        before.trim_end_matches(space_or_tab)
    } else {
        title
    }
}

fn check_handoff(table: &Value) -> Result<HandoffSettings, &'static str> {
    let table = table.as_table().ok_or("must be a table")?;
    const SECTIONS: &str = "sections must be three non-empty, one-line strings";
    let Some([a, b, c]) = table
        .get("sections")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    else {
        return Err(SECTIONS);
    };
    let section = |s| {
        one_line(s)
            .filter(|s| !text::strip(s).is_empty())
            .ok_or(SECTIONS)
    };
    let sections = [section(a)?, section(b)?, section(c)?];
    let [a, b, c] = sections;
    if a == b || b == c || a == c {
        return Err("sections must be distinct");
    }
    if sections.iter().any(|&s| heading_title(s) != s) {
        return Err(
            "sections must read the same as `## ` headings: no surrounding space or tab, and no closing #s",
        );
    }
    let max_section_lines = table
        .get("max_section_lines")
        .map(|limit| positive_integer(limit).ok_or("max_section_lines must be a positive integer"))
        .transpose()?;
    Ok(HandoffSettings {
        sections: sections.map(str::to_owned),
        max_section_lines,
    })
}

/// A translation suffix: not empty, with no path separator or control
/// character.
pub fn valid_suffix(value: &str) -> bool {
    !value.is_empty()
        && !value
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_control())
}

/// Well-formed tags under RFC 5646, section 2.1, in any ASCII case: no other
/// letter folds into an ASCII one.
static BCP47: LazyLock<Regex> = LazyLock::new(|| {
    let langtag = concat!(
        // language, with up to three extlang
        r"(?:[a-z]{2,3}(?:-[a-z]{3}){0,3}|[a-z]{4}|[a-z]{5,8})",
        r"(?:-[a-z]{4})?",                           // script
        r"(?:-(?:[a-z]{2}|[0-9]{3}))?",              // region
        r"(?:-(?:[a-z0-9]{5,8}|[0-9][a-z0-9]{3}))*", // variants
        r"(?:-[0-9a-wyz](?:-[a-z0-9]{2,8})+)*",      // extensions
        r"(?:-x(?:-[a-z0-9]{1,8})+)?",               // private use
    );
    let private_use = r"x(?:-[a-z0-9]{1,8})+";
    let irregular = concat!(
        "en-gb-oed|i-ami|i-bnn|i-default|i-enochian|i-hak|i-klingon|i-lux|i-mingo",
        "|i-navajo|i-pwn|i-tao|i-tay|i-tsu|sgn-be-fr|sgn-be-nl|sgn-ch-de",
    );
    Regex::new(&format!(r"\A(?i-u:{langtag}|{private_use}|{irregular})\z"))
        .expect("a valid pattern")
});

/// Whether `tag` is a well-formed BCP 47 language tag, in any ASCII case.
pub fn valid_language_tag(tag: &str) -> bool {
    BCP47.is_match(tag)
}

fn check_translations(table: &Value) -> Result<Translations, &'static str> {
    let table = table.as_table().ok_or("must be a table")?;
    let lang = table
        .get("lang")
        .and_then(Value::as_str)
        .filter(|lang| valid_language_tag(lang))
        .ok_or("lang must be a BCP 47 language tag")?;
    let suffix = table
        .get("suffix")
        .and_then(Value::as_str)
        .filter(|suffix| valid_suffix(suffix))
        .ok_or("suffix must be non-empty, with no path separator or control character")?;
    Ok(Translations {
        lang: lang.to_owned(),
        suffix: suffix.to_owned(),
    })
}

fn check_guard(table: &Value) -> Result<Vec<String>, &'static str> {
    let table = table.as_table().ok_or("must be a table")?;
    let Some(forbid) = table.get("forbid") else {
        return Ok(Vec::new());
    };
    forbid
        .as_array()
        .and_then(|words| {
            words
                .iter()
                .map(|w| one_line(w).map(str::to_owned))
                .collect()
        })
        .ok_or("forbid must be a list of non-empty, one-line strings")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::testdir::TestDir;

    const MANIFEST: &str = "version = 1\npublic = \"github.com/example/foo\"\n";
    const FULL: &str = r#"version = 1
public = "github.com/example/foo"

[handoff]
sections = ["Next", "Considered and dropped", "Done"]

[translations]
lang = "ja"
suffix = "-ja"

[guard]
forbid = ["notes/"]
"#;

    fn read(text: &str) -> Manifest {
        parse(text, MANIFEST_PATH).unwrap_or_else(|e| panic!("{text:?}: {e}"))
    }

    #[test]
    fn full() {
        let m = read(FULL);
        assert_eq!(m.public.to_string(), "github.com/example/foo");
        assert_eq!(
            m.handoff,
            Handoff::On(HandoffSettings {
                sections: ["Next", "Considered and dropped", "Done"].map(String::from),
                max_section_lines: None,
            })
        );
        assert_eq!(
            m.translations,
            Some(Translations {
                lang: "ja".into(),
                suffix: "-ja".into(),
            })
        );
        assert_eq!(m.guard_forbid, ["notes/"]);
        assert!(m.problems().is_empty());
        assert!(m.require_supported().is_ok());
    }

    #[test]
    fn modules_are_optional() {
        let m = read(MANIFEST);
        assert_eq!(m.handoff, Handoff::Off);
        assert_eq!(m.translations, None);
        assert!(m.guard_forbid.is_empty());
    }

    #[test]
    fn required_keys() {
        for text in [
            "public = \"github.com/example/foo\"",
            "version = 1",
            "version = 0\npublic = \"github.com/a/b\"",
            "version = -1\npublic = \"github.com/a/b\"",
            "version = true\npublic = \"github.com/a/b\"",
            "version = \"1\"\npublic = \"github.com/a/b\"",
            "version = 1\npublic = \"foo\"",
            "version = 1\npublic = 3",
            "version = [",
            "",
        ] {
            let error = parse(text, MANIFEST_PATH).unwrap_err();
            assert!(matches!(error, Error::Invalid(_)), "{text:?}: {error:?}");
            assert!(error.to_string().starts_with(".sidecar/manifest.toml: "));
        }
    }

    #[test]
    fn the_version_is_checked_before_public() {
        let error = parse("version = 0\npublic = \"foo\"", "m.toml").unwrap_err();
        assert_eq!(
            error,
            Error::Invalid("m.toml: version must be a positive integer".into())
        );
    }

    #[test]
    fn section_names_read_as_headings() {
        let base = format!("{MANIFEST}[handoff]\nsections = ");
        for (name, valid) in [
            ("Next ", false),
            (" Next", false),
            ("Issue #", false),
            ("Issue\\t##", false),
            ("###", false),
            ("C#", true),
            ("Issue#1", true),
            ("次にやること", true),
        ] {
            let m = read(&format!("{base}[\"{name}\", \"b\", \"c\"]\n"));
            assert_eq!(m.invalid_reason("handoff").is_none(), valid, "{name:?}");
        }
    }

    #[test]
    fn a_heading_title_drops_spaces_tabs_and_a_closing_run_of_hashes() {
        for (text, title) in [
            ("Next", "Next"),
            (" \tNext\t ", "Next"),
            ("Issue #", "Issue"),
            ("Issue\t##", "Issue"),
            ("C#", "C#"),
            ("Issue#1", "Issue#1"),
            ("###", ""),
            ("### ###", "###"),
            (" # ", ""),
            ("", ""),
        ] {
            assert_eq!(heading_title(text), title, "{text:?}");
        }
    }

    #[test]
    fn max_section_lines() {
        let base = format!("{MANIFEST}[handoff]\nsections = [\"a\", \"b\", \"c\"]\n");
        let m = read(&format!("{base}max_section_lines = 1\n"));
        let Handoff::On(settings) = m.handoff else {
            panic!("no [handoff]: {:?}", m.invalid);
        };
        assert_eq!(settings.max_section_lines, Some(1));
        assert!(m.unknown_keys.is_empty());
        for bad in ["0", "-1", "true", "1.5", "\"40\"", "[40]"] {
            let m = read(&format!("{base}max_section_lines = {bad}\n"));
            assert_eq!(m.handoff, Handoff::Off, "{bad}");
            assert_eq!(
                m.invalid_reason("handoff"),
                Some("max_section_lines must be a positive integer"),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_manifest_number_too_long() {
        // Python reads integers of any size up to 4,300 digits; this port
        // reads 64-bit ones, and refuses the rest with the place.
        let public = "public = \"github.com/example/foo\"\n";
        for version in ["1".repeat(5000), "9223372036854775808".into()] {
            let error = parse(&format!("version = {version}\n{public}"), MANIFEST_PATH);
            let Err(Error::Invalid(message)) = error else {
                panic!("{error:?}");
            };
            assert!(message.ends_with("(at line 1, column 11)"), "{message}");
        }
        let m = read(&format!("version = 9223372036854775807\n{public}"));
        assert!(m.newer());
    }

    #[test]
    fn invalid_modules() {
        let cases: [(&str, &[&str]); 3] = [
            (
                "handoff",
                &[
                    "[handoff]\nsections = [\"a\", \"b\"]",
                    "[handoff]\nsections = [\"a\", \"a\", \"b\"]",
                    "[handoff]\nsections = [\"a\", \"b\", \"c\\nd\"]",
                    "[handoff]\nsections = [\"a\", \"b\", \" \"]",
                    "[handoff]\nsections = [\"a\", \"b\", \"\u{3000}\"]",
                    "[handoff]\nsections = [\"a\", \"b\", \"\"]",
                    "[handoff]\nsections = [\"a\", \"b\", 3]",
                    "handoff = 1",
                ],
            ),
            (
                "translations",
                &[
                    "[translations]\nlang = \"ja\"\nsuffix = \"\"",
                    "[translations]\nlang = \"ja\"\nsuffix = \"a/b\"",
                    "[translations]\nlang = \"ja\"\nsuffix = \"a\\\\b\"",
                    "[translations]\nlang = \"j\"\nsuffix = \"-ja\"",
                    "[translations]\nlang = \"ja\"\nsuffix = \"\\t\"",
                    "[translations]\nlang = \"en-u\"\nsuffix = \"-en\"",
                    "[translations]\nlang = \"ja\\n\"\nsuffix = \"-ja\"",
                    "[translations]\nlang = \"ja\"\nsuffix = \"-\\u0085\"",
                    "[translations]\nsuffix = \"-ja\"",
                ],
            ),
            (
                "guard",
                &[
                    "[guard]\nforbid = [\"\"]",
                    "[guard]\nforbid = \"x\"",
                    "[guard]\nforbid = [\"a\\nb\"]",
                    "[guard]\nforbid = [\"a\\u2028\"]",
                    "guard = []",
                ],
            ),
        ];
        for (module, texts) in cases {
            for text in texts {
                let m = read(&format!("{MANIFEST}{text}\n"));
                assert!(m.invalid_reason(module).is_some(), "{text:?}");
                assert!(!m.problems().is_empty(), "{text:?}");
            }
        }
    }

    #[test]
    fn invalid_modules_are_named_in_the_order_they_are_checked() {
        let m = read(&format!(
            "{MANIFEST}[translations]\nlang = 1\n[handoff]\nsections = 1\n[guard]\nforbid = 1\n"
        ));
        let names: Vec<_> = m.invalid.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["guard", "handoff", "translations"]);
        assert_eq!(
            m.problems()[0],
            "[guard] forbid must be a list of non-empty, one-line strings"
        );
    }

    #[test]
    fn a_whitespace_word_is_forbidden_as_written() {
        let m = read(&format!("{MANIFEST}[guard]\nforbid = [\" \", \"a b\"]\n"));
        assert_eq!(m.guard_forbid, [" ", "a b"]);
        assert_eq!(m.invalid, []);
    }

    #[test]
    fn unknown_keys_are_named_not_fatal() {
        let m = read(&format!(
            "{MANIFEST}z-extra = 1\na-extra = 2\n[guard]\nforbid = []\nother = 2\n[other]\nx = 1\n"
        ));
        assert_eq!(
            m.unknown_keys,
            ["z-extra", "a-extra", "other", "guard.other"]
        );
        assert!(m.problems().is_empty());
        // Table by table in a fixed order, whatever the file's.
        let m = read(&format!(
            "{MANIFEST}[guard]\nz = 1\n[handoff]\nsections = [\"a\", \"b\", \"c\"]\ny = 2\n"
        ));
        assert_eq!(m.unknown_keys, ["handoff.y", "guard.z"]);
    }

    #[test]
    fn valid_language_tags() {
        // Python's verdicts for the same tags.
        for tag in [
            "ja",
            "JA",
            "zh-Hant-TW",
            "sr-Latn-RS",
            "de-CH-1996",
            "x-demo",
            "x-a",
            "en-x-a",
            "en-a-bbb-x-a-ccc",
            "i-klingon",
            "I-KLINGON",
            "es-419",
            "en-GB-oed",
        ] {
            let m = read(&format!(
                "{MANIFEST}[translations]\nsuffix = \"-x\"\nlang = \"{tag}\"\n"
            ));
            let want = Translations {
                lang: tag.into(),
                suffix: "-x".into(),
            };
            assert_eq!(m.translations, Some(want), "{tag:?}: {:?}", m.invalid);
        }
        for tag in [
            "j",
            "en-u",
            "ja\n",
            "ja-JP-JP",
            "abcdefghi",
            "ja_JP",
            "\u{212a}a",
            "ja-",
            "-ja",
            "x",
            "en--us",
            "",
        ] {
            assert!(!valid_language_tag(tag), "{tag:?}");
        }
    }

    #[test]
    fn newer_version() {
        let m = read(
            r#"version = 2
public = "github.com/example/foo"
[handoff]
sections = 3
max_section_lines = 0
[translations]
lang = 1
[guard]
forbid = ["notes/"]
"#,
        );
        assert!(m.newer());
        // The other modules are not read.
        assert_eq!(m.invalid, []);
        assert_eq!(m.handoff, Handoff::PathOnly);
        assert_eq!(m.translations, None);
        // forbid stays fixed across versions.
        assert_eq!(m.guard_forbid, ["notes/"]);
        assert!(m.problems()[0].contains("upgrade"));
        let Err(Error::Invalid(message)) = m.require_supported() else {
            panic!("a newer manifest is supported");
        };
        assert_eq!(
            message,
            ".sidecar/manifest.toml: version 2 is newer than this tool supports; upgrade oss-sidecar"
        );
    }

    #[test]
    fn a_newer_manifest_still_checks_its_guard() {
        let m =
            read("version = 2\npublic = \"github.com/a/b\"\nhandoff = 1\n[guard]\nforbid = 1\n");
        assert_eq!(m.handoff, Handoff::Off);
        assert_eq!(
            m.problems(),
            [
                "manifest version 2 is newer than this tool supports; upgrade oss-sidecar",
                "[guard] forbid must be a list of non-empty, one-line strings",
            ]
        );
    }

    #[test]
    fn a_byte_order_mark_and_crlf_line_ends_are_read() {
        let text = format!("\u{feff}{}", FULL.replace('\n', "\r\n"));
        assert_eq!(read(&text), read(FULL));
    }

    #[test]
    fn a_parse_error_is_one_line_with_its_place() {
        for (text, place) in [
            ("version = [", "(at line 1, column 12)"),
            ("version = 1\npublic = \"a\nb\"", "(at line 2, column 12)"),
            (
                "version = 1\rpublic = \"github.com/a/b\"\r",
                "(at line 1, column 12)",
            ),
            ("version = 1\n[guard\n", "(at line 2, column 7)"),
            ("version = 1\nversion = 2\n", "(at line 2, column 1)"),
            ("\u{feff}version = [", "(at line 1, column 12)"),
            ("x = \"日本\" y", "(at line 1, column 10)"),
            (
                "version =",
                "unexpected end of the file (at line 1, column 10)",
            ),
        ] {
            let Err(Error::Invalid(message)) = parse(text, "m.toml") else {
                panic!("{text:?} was read");
            };
            assert!(message.starts_with("m.toml: "), "{message}");
            assert!(message.ends_with(place), "{text:?}: {message}");
            assert!(!message.contains('\n'), "{message}");
            assert!(
                !message.starts_with("m.toml:  "),
                "no explanation: {message}"
            );
        }
    }

    #[test]
    fn a_manifest_that_cannot_be_read_is_unreadable() {
        let dir = TestDir::new();
        let store = dir.path();
        let path = format!("{store}/{MANIFEST_PATH}");
        assert_eq!(
            load(store),
            Err(Error::Unreadable(format!("{path}: no manifest")))
        );
        std::fs::create_dir_all(&path).unwrap();
        let error = load(store).unwrap_err();
        assert!(matches!(error, Error::Unreadable(_)), "{error:?}");
        assert!(error.to_string().starts_with(&format!("{path}: ")));
    }

    #[test]
    fn a_manifest_that_is_not_utf8_is_invalid() {
        let dir = TestDir::new();
        let store = dir.path();
        let path = format!("{store}/{MANIFEST_PATH}");
        std::fs::create_dir(posix_path::dirname(&path)).unwrap();
        std::fs::write(
            &path,
            b"version = 1\npublic = \"github.com/a/\xed\xa0\x80b\"\n",
        )
        .unwrap();
        let error = load(store).unwrap_err();
        assert!(matches!(error, Error::Invalid(_)), "{error:?}");
        assert!(error.to_string().starts_with(&format!("{path}: ")));
        std::fs::write(&path, FULL).unwrap();
        let m = load(store).unwrap();
        assert_eq!(m.path, path);
        assert_eq!(m.guard_forbid, ["notes/"]);
    }
}

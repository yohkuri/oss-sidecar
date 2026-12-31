//! A checkout whose sidecar keeps translations, for the tests of `tr`.

use oss_sidecar::base::digest::sha256;

use super::linked::{IDENTITY, Linked, put};

pub const GUIDE: &str = "# Guide\n";
pub const GUIDE_JA: &str = "# 手引き\n";

/// A checkout on `main` with `docs/guide.md`, linked to a sidecar that keeps
/// translations.
pub struct Translated(pub Linked);

impl Translated {
    pub fn new() -> Translated {
        let fx = Translated(Linked::new());
        fx.manifest(TRANSLATIONS);
        // Where `tr record` may write.
        put(&fx.0.at("foo-local/.gitignore"), ".state/\ntranslations/\n");
        fx.write("docs/guide.md", GUIDE);
        fx
    }

    pub fn manifest(&self, rest: &str) {
        self.0.manifest(1, rest);
    }

    pub fn git(&self, args: &[&str]) {
        self.0.git(&[&["-C", "foo"], args].concat());
    }

    /// Commits everything in the checkout.
    pub fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&[&IDENTITY[..], &["commit", "-q", "-m", "a"]].concat());
    }

    pub fn write(&self, path: &str, text: &str) {
        put(&self.0.at(&format!("foo/{path}")), text);
    }

    /// Where the file at `path` in the set is.
    pub fn set(&self, set: &str, path: &str) -> String {
        self.0.in_set(set, path)
    }

    /// Writes a translation of the guide, `text` for `source`, into the set
    /// of the branch of that name, and records it. Returns its path.
    pub fn record(&self, set: &str, source: &str, text: &str) -> String {
        let path = self.set(set, "docs/guide-ja.md");
        put(&path, text);
        self.write_record(set, &entry("docs/guide.md", source, text));
        path
    }

    /// Writes the record of the set of the branch `set`, which holds `entry`.
    pub fn write_record(&self, set: &str, entry: &str) {
        let record =
            format!(r#"{{"version":1,"ref":"refs/heads/{set}","translations":{{{entry}}}}}"#);
        put(&self.set(set, ".record.json"), &record);
    }

    /// The exit status and the lines of `tr status` in the checkout.
    pub fn status(&self, paths: &[&str]) -> (Option<i32>, Vec<String>) {
        let (code, out, err) = self.0.run("foo", &[&["tr", "status"], paths].concat());
        assert_eq!(err, "");
        (code, lines(&out))
    }

    /// Asserts the exit status and the lines of `tr status`.
    pub fn says(&self, code: i32, want: &[&str]) {
        let (got, lines) = self.status(&[]);
        assert_eq!(
            (got, lines),
            (Some(code), want.iter().map(|l| l.to_string()).collect())
        );
    }

    /// Asserts the exit status of `tr status` of `paths`, and how each of its
    /// lines starts.
    pub fn starts(&self, paths: &[&str], code: i32, want: &[&str]) {
        let (got, lines) = self.status(paths);
        assert_eq!((got, lines.len()), (Some(code), want.len()), "{lines:?}");
        for (line, want) in lines.iter().zip(want) {
            assert!(line.starts_with(want), "{line}");
        }
    }

    /// Asserts that the one line of `tr status` is of this state.
    pub fn guide_is(&self, state: &str) {
        let (_, lines) = self.status(&[]);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with(&format!("{state} docs/guide.md: ")),
            "{lines:?}"
        );
    }
}

pub const TRANSLATIONS: &str = "[translations]\nlang = \"ja\"\nsuffix = \"-ja\"\n";

/// The lines of a report, with one space after the state.
pub fn lines(out: &str) -> Vec<String> {
    let one = |line: &str| {
        let (state, rest) = line.split_once(' ').unwrap();
        format!("{state} {}", rest.trim_start())
    };
    out.lines().map(one).collect()
}

/// The entry, as JSON, that records `text` as a translation of `source`, what
/// the document at `path` holds.
pub fn entry(path: &str, source: &str, text: &str) -> String {
    let (source, text) = (sha256(source.as_bytes()), sha256(text.as_bytes()));
    format!(
        r#""{path}":{{"source_sha256":"{source}","translation_sha256":"{text}","lang":"ja","suffix":"-ja"}}"#
    )
}

/// The command that records a translation of `text`.
pub fn to_record(text: &str, path: &str) -> String {
    let digest = sha256(text.as_bytes());
    format!("oss-sidecar tr record --source-sha {digest} -- {path}")
}

//! The tool's block in `.git/info/exclude`, which hides the files it puts
//! in the worktrees: the patterns between two marks. Everything outside the
//! block, and every line in it that the tool is not asked to remove, stays
//! byte for byte.
//!
//! A clone that the Python version linked has the same block.

use std::io;

use crate::base::posix_path::{dirname, join};
use crate::fsx::{self, Edit};
use crate::ownership::Entry;

const BEGIN: &str = "# >>> oss-sidecar: connection files >>>";
const END: &str = "# <<< oss-sidecar <<<";

/// Where the file is, in the common Git directory.
pub fn path(common_dir: &str) -> String {
    join(common_dir, "info/exclude")
}

/// What [`remove`] does with the marks when lines of others stay between
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marks {
    Keep,
    /// Takes them off, so that those lines are the user's alone.
    Drop,
}

/// The lines in the block, none when there is no block. One that is not
/// UTF-8 is no pattern of the tool's, and left out.
pub fn read(common_dir: &str) -> io::Result<Vec<String>> {
    let path = path(common_dir);
    let data = fsx::read_file(&path).map_err(|e| named(&path, e))?;
    let data = data.unwrap_or_default();
    let patterns = File::parse(&data).block.into_iter().map(bare);
    Ok(patterns
        .filter_map(|line| Some(std::str::from_utf8(line).ok()?.to_owned()))
        .collect())
}

/// Puts `patterns` in the block, made at the end of the file when there is
/// none, and returns those that were not there yet.
pub fn add<'p>(common_dir: &str, patterns: &[&'p str]) -> io::Result<Vec<&'p str>> {
    let path = path(common_dir);
    fsx::make_dir(dirname(&path)).map_err(|e| named(&path, e))?;
    edit(&path, |file| {
        let mut added = patterns.to_vec();
        added.retain(|pattern| !file.holds(pattern));
        (file.with(&added), added)
    })
}

/// What [`remove`] takes out of the block, and the lines it leaves there,
/// which are the user's once the marks are gone.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Removed<'p> {
    pub patterns: Vec<&'p str>,
    /// One that is not UTF-8 is left out.
    pub left: Vec<String>,
    /// Whether the marks stay.
    pub marked: bool,
}

/// Takes `patterns` out of the block. A block left without a line goes,
/// marks and all.
pub fn remove<'p>(common_dir: &str, patterns: &[&'p str], marks: Marks) -> io::Result<Removed<'p>> {
    removal(common_dir, patterns, marks, true)
}

/// What [`remove`] would do, with nothing written.
pub fn preview_remove<'p>(
    common_dir: &str,
    patterns: &[&'p str],
    marks: Marks,
) -> io::Result<Removed<'p>> {
    removal(common_dir, patterns, marks, false)
}

fn removal<'p>(
    common_dir: &str,
    patterns: &[&'p str],
    marks: Marks,
    write: bool,
) -> io::Result<Removed<'p>> {
    let path = path(common_dir);
    let info = fsx::path_kind(dirname(&path)).map_err(|e| named(&path, e))?;
    if info.is_none() {
        return Ok(Removed::default());
    }
    let change = |file: File| {
        let mut removed = patterns.to_vec();
        removed.retain(|pattern| file.holds(pattern));
        let (content, left, marked) = file.without(&removed, marks);
        (
            content,
            Removed {
                patterns: removed,
                left,
                marked,
            },
        )
    };
    if write {
        return edit(&path, change);
    }
    let data = fsx::read_file(&path).map_err(|e| named(&path, e))?;
    Ok(change(File::parse(&data.unwrap_or_default())).1)
}

/// The patterns that the common record's exclude entry `entry` lists.
pub fn recorded(entry: &Entry) -> impl Iterator<Item = &str> {
    let patterns = entry
        .get("patterns")
        .and_then(|patterns| patterns.as_array());
    patterns
        .into_iter()
        .flatten()
        .filter_map(|pattern| pattern.as_str())
}

/// Edits the file at `path`, to hold the content that `change` gives. A
/// symlink there stays.
fn edit<T>(path: &str, change: impl Fn(File) -> (Vec<u8>, T)) -> io::Result<T> {
    let edit = |data: Option<&[u8]>| {
        let data = data.unwrap_or_default();
        let (content, result) = change(File::parse(data));
        let edit = if content == data {
            Edit::Keep
        } else {
            Edit::Write(content)
        };
        (edit, result)
    };
    fsx::edit_file(path, edit).map_err(|e| named(path, e))
}

fn named(path: &str, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{path}: {e}"))
}

/// The file in its lines, each with its own line end.
#[derive(Default)]
struct File<'a> {
    before: Vec<&'a [u8]>,
    /// The mark that begins the block, None when there is no block.
    begin: Option<&'a [u8]>,
    block: Vec<&'a [u8]>,
    /// The mark that ends it. Without one, the block is the rest of the
    /// file.
    end: Option<&'a [u8]>,
    after: Vec<&'a [u8]>,
}

impl<'a> File<'a> {
    fn parse(data: &'a [u8]) -> File<'a> {
        let mut file = File::default();
        for line in data.split_inclusive(|byte| *byte == b'\n') {
            if file.end.is_some() {
                file.after.push(line);
            } else if file.begin.is_some() {
                if bare(line) == END.as_bytes() {
                    file.end = Some(line);
                } else {
                    file.block.push(line);
                }
            } else if bare(line) == BEGIN.as_bytes() {
                file.begin = Some(line);
            } else {
                file.before.push(line);
            }
        }
        file
    }

    fn holds(&self, pattern: &str) -> bool {
        self.block
            .iter()
            .any(|line| bare(line) == pattern.as_bytes())
    }

    /// The content with `patterns` added to the block.
    fn with(&self, patterns: &[&str]) -> Vec<u8> {
        if patterns.is_empty() {
            return self.content(&[]);
        }
        let mut lines = self.before.iter().chain(&self.begin).chain(&self.block);
        let mut added = String::new();
        if lines.next_back().is_some_and(|last| !last.ends_with(b"\n")) {
            added += "\n";
        }
        let begin = self.begin.is_none().then_some(BEGIN);
        let end = self.end.is_none().then_some(END);
        for line in begin.iter().chain(patterns).chain(&end) {
            added += line;
            added += "\n";
        }
        self.content(added.as_bytes())
    }

    /// The content without `patterns` in the block, the lines left in it,
    /// and whether the marks stay.
    fn without(mut self, patterns: &[&str], marks: Marks) -> (Vec<u8>, Vec<String>, bool) {
        self.block
            .retain(|line| !patterns.iter().any(|ours| bare(line) == ours.as_bytes()));
        if marks == Marks::Drop || self.block.is_empty() {
            (self.begin, self.end) = (None, None);
        }
        let left = self.block.iter().map(|line| bare(line));
        let left = left.filter_map(|line| Some(std::str::from_utf8(line).ok()?.to_owned()));
        (self.content(&[]), left.collect(), self.begin.is_some())
    }

    /// All the lines, and `added` at the end of the block.
    fn content(&self, added: &[u8]) -> Vec<u8> {
        let lines = self.before.iter().chain(&self.begin).chain(&self.block);
        let rest = self.end.iter().chain(&self.after);
        lines
            .chain([&added])
            .chain(rest)
            .copied()
            .flatten()
            .copied()
            .collect()
    }
}

/// A line without its line end, which earlier versions made CRLF in a file
/// that had one.
fn bare(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, symlink};

    use super::*;
    use crate::base::testdir::TestDir;

    const OURS: [&str; 2] = ["/GEMINI.md", "/.codex/"];

    fn git_dir(exclude: &[u8]) -> TestDir {
        let dir = TestDir::new();
        fs::create_dir(dir.at("info")).unwrap();
        fs::write(dir.at("info/exclude"), exclude).unwrap();
        dir
    }

    fn content(dir: &TestDir) -> Vec<u8> {
        fs::read(dir.at("info/exclude")).unwrap()
    }

    /// `text`, with `[` and `]` for the marks.
    fn marked(text: &str) -> Vec<u8> {
        text.replace('[', BEGIN).replace(']', END).into_bytes()
    }

    #[test]
    fn lines_of_others_stay_outside_and_inside_the_block() {
        let dir = git_dir(&marked("*.log\n[\nmine\n]\n/tail\n"));
        assert_eq!(add(dir.path(), &OURS).unwrap(), OURS);
        let both = marked("*.log\n[\nmine\n/GEMINI.md\n/.codex/\n]\n/tail\n");
        assert_eq!(content(&dir), both);
        assert_eq!(
            read(dir.path()).unwrap(),
            ["mine", "/GEMINI.md", "/.codex/"]
        );
        // What is there already is not added, so not the tool's to remove.
        assert_eq!(add(dir.path(), &["mine", "/x"]).unwrap(), ["/x"]);
        let ours = ["/GEMINI.md", "/.codex/", "/x", "/gone"];
        // A preview tells the same, and writes nothing.
        let before = content(&dir);
        let previewed = preview_remove(dir.path(), &ours, Marks::Keep).unwrap();
        assert_eq!(content(&dir), before);
        let removed = remove(dir.path(), &ours, Marks::Keep).unwrap();
        assert_eq!(removed, previewed);
        assert!(removed.marked);
        assert_eq!(
            (removed.patterns, removed.left),
            (ours[..3].to_vec(), vec!["mine".to_owned()])
        );
        assert_eq!(content(&dir), marked("*.log\n[\nmine\n]\n/tail\n"));
        // A pattern outside the block is the user's.
        assert!(
            remove(dir.path(), &["*.log"], Marks::Keep)
                .unwrap()
                .patterns
                .is_empty()
        );
        assert_eq!(
            remove(dir.path(), &["mine"], Marks::Keep).unwrap().patterns,
            ["mine"]
        );
        assert_eq!(content(&dir), b"*.log\n/tail\n");
    }

    #[test]
    fn without_the_marks_the_lines_left_are_the_users() {
        let dir = git_dir(&marked("*.log\n[\n/GEMINI.md\n/.codex/\n]\n/tail\n"));
        assert_eq!(
            remove(dir.path(), &["/.codex/"], Marks::Drop)
                .unwrap()
                .patterns,
            ["/.codex/"]
        );
        assert_eq!(content(&dir), b"*.log\n/GEMINI.md\n/tail\n");
        assert!(read(dir.path()).unwrap().is_empty());
        // Again, there is no block to take them off.
        assert!(
            remove(dir.path(), &OURS, Marks::Drop)
                .unwrap()
                .patterns
                .is_empty()
        );
        assert_eq!(content(&dir), b"*.log\n/GEMINI.md\n/tail\n");
    }

    #[test]
    fn line_ends_and_other_bytes_stay() {
        let originals: [&[u8]; 4] = [
            b"*.log\r\n\xff-not-utf8\r\nform\x0cfeed\r\n",
            b"*.log\nmixed\r\n\n",
            b"# no pattern\n",
            b"",
        ];
        for original in originals {
            let dir = git_dir(original);
            add(dir.path(), &OURS).unwrap();
            assert!(content(&dir).starts_with(original));
            assert_eq!(read(dir.path()).unwrap(), OURS);
            remove(dir.path(), &OURS, Marks::Keep).unwrap();
            assert_eq!(content(&dir), original);
        }
        // The marks of an earlier version, in a file with CRLF line ends.
        let earlier = marked("*.log\r\n[\r\n/x\r\n]\r\n");
        let dir = git_dir(&earlier);
        add(dir.path(), &["/x"]).unwrap();
        assert_eq!(content(&dir), earlier);
        remove(dir.path(), &["/x"], Marks::Keep).unwrap();
        assert_eq!(content(&dir), b"*.log\r\n");
        // Bytes between the marks, and a tail without a line end.
        let odd = [&marked("[\n/x\n")[..], b"\xff\r\n", &marked("]\ntail")].concat();
        let dir = git_dir(&odd);
        add(dir.path(), &["/y"]).unwrap();
        assert_eq!(read(dir.path()).unwrap(), ["/x", "/y"]);
        remove(dir.path(), &["/y"], Marks::Keep).unwrap();
        assert_eq!(content(&dir), odd);
        remove(dir.path(), &["/x"], Marks::Drop).unwrap();
        assert_eq!(content(&dir), b"\xff\r\ntail");
    }

    #[test]
    fn a_last_line_without_an_end_gets_one_before_the_block() {
        let dir = git_dir(b"*.log");
        add(dir.path(), &["/x"]).unwrap();
        assert_eq!(content(&dir), marked("*.log\n[\n/x\n]\n"));
    }

    #[test]
    fn a_block_without_its_end_loses_only_what_the_tool_added() {
        let unended = marked("*.log\n[\n/GEMINI.md\ntheirs");
        let dir = git_dir(&unended);
        remove(dir.path(), &OURS, Marks::Keep).unwrap();
        assert_eq!(content(&dir), marked("*.log\n[\ntheirs"));
        let dir = git_dir(&unended);
        assert_eq!(add(dir.path(), &OURS).unwrap(), ["/.codex/"]);
        assert_eq!(
            content(&dir),
            marked("*.log\n[\n/GEMINI.md\ntheirs\n/.codex/\n]\n")
        );
        remove(dir.path(), &OURS, Marks::Drop).unwrap();
        assert_eq!(content(&dir), b"*.log\ntheirs\n");
    }

    #[test]
    fn nothing_to_do_writes_nothing() {
        let dir = TestDir::new();
        assert!(read(dir.path()).unwrap().is_empty());
        assert!(
            remove(dir.path(), &OURS, Marks::Drop)
                .unwrap()
                .patterns
                .is_empty()
        );
        assert!(!fs::exists(dir.at("info")).unwrap());
        // Git makes no info/ from an empty template.
        assert_eq!(add(dir.path(), &OURS).unwrap(), OURS);
        let before = fs::metadata(dir.at("info/exclude")).unwrap();
        assert!(add(dir.path(), &OURS).unwrap().is_empty());
        assert!(
            remove(dir.path(), &["/x"], Marks::Keep)
                .unwrap()
                .patterns
                .is_empty()
        );
        let after = fs::metadata(dir.at("info/exclude")).unwrap();
        assert_eq!(before.ino(), after.ino());
    }

    #[test]
    fn a_symlink_stays_and_one_that_leads_nowhere_is_an_error() {
        let dir = git_dir(b"");
        fs::rename(dir.at("info/exclude"), dir.at("shared")).unwrap();
        symlink("../shared", dir.at("info/exclude")).unwrap();
        add(dir.path(), &["/x"]).unwrap();
        assert_eq!(fs::read(dir.at("shared")).unwrap(), marked("[\n/x\n]\n"));
        assert!(
            fs::symlink_metadata(dir.at("info/exclude"))
                .unwrap()
                .is_symlink()
        );
        fs::remove_file(dir.at("shared")).unwrap();
        let errors = [
            read(dir.path()).unwrap_err(),
            add(dir.path(), &["/x"]).unwrap_err(),
            remove(dir.path(), &["/x"], Marks::Keep).unwrap_err(),
        ];
        for error in errors {
            let error = error.to_string();
            assert!(error.contains("/info/exclude: a symlink to"), "{error}");
        }
        assert!(!fs::exists(dir.at("shared")).unwrap());
    }
}

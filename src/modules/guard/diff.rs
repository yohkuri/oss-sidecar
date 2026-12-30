//! What a comparison adds: the paths of new files and the added lines.

use std::collections::HashSet;
use std::str;

use super::policy::{Policy, Word, first_in};
use super::{Problem, Result, Stop};
use crate::git::{Call, Git};

/// The entries and the patch of a comparison in one output, as stored and
/// whatever the user's config and the repository's attributes say.
///
/// `--text` reads every file as text, so no attribute and no size passes
/// one off as binary. A renamed file counts as a new path but adds no line;
/// a copy's lines count as added.
const OPTIONS: [&str; 16] = [
    "--raw",
    "--patch",
    "-z",
    "--no-abbrev",
    "--text",
    "--find-renames",
    "--unified=0",
    "--no-color",
    "--no-ext-diff",
    // Else diff.algorithm decides which lines count as added, and a commit
    // could pass what the push of it stops.
    "--diff-algorithm=myers",
    "--no-textconv",
    "--ignore-submodules=none",
    "--submodule=short",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    // Else Git fails when diff.orderFile names a file that is gone.
    "-O/dev/null",
];

/// The numbers of the hunk header `line`: how many old lines, and where the
/// new ones begin and how many they are.
fn hunk(line: &[u8]) -> Option<(usize, usize, usize)> {
    let ranges = line.strip_prefix(b"@@ -")?;
    // After them comes the line around the hunk, in any encoding.
    let end = ranges.windows(3).position(|bytes| bytes == b" @@")?;
    let ranges = str::from_utf8(&ranges[..end]).ok()?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |range: &str| {
        let (at, count) = range.split_once(',').unwrap_or((range, "1"));
        Some((at.parse().ok()?, count.parse().ok()?))
    };
    let (_, old): (usize, usize) = range(old)?;
    let (at, new) = range(new)?;
    Some((old, at, new))
}

/// The comparison of the index with `base`, or with HEAD, if there is one.
pub fn of_index(git: &Git, top: &str, base: Option<&str>) -> Result<Vec<u8>> {
    let mut args = vec!["-c", "core.quotePath=false", "diff", "--cached"];
    args.extend(OPTIONS);
    args.extend(base);
    Ok(git.run(&args, top, Call::CHECKED)?.stdout)
}

/// The comparison of the commit `id` with `base`, or with its first parent,
/// or with nothing for a root commit.
pub fn of_commit(git: &Git, top: &str, base: Option<&str>, id: &str) -> Result<Vec<u8>> {
    let mut args = vec!["-c", "core.quotePath=false", "diff-tree"];
    args.extend(["--root", "--diff-merges=first-parent", "--no-commit-id"]);
    args.extend(OPTIONS);
    args.extend(base);
    args.extend([id, "--"]);
    let output = git.run(&args, top, Call::CHECKED).map_err(|e| {
        Stop::new(format!(
            "cannot read what the commit {id} adds; if an object of it is missing here, as git \
             fsck tells, get it with git fetch --refetch, or from a copy of this clone if no \
             remote has it: {e}"
        ))
    })?;
    Ok(output.stdout)
}

/// Where a comparison adds something.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Place<'d> {
    Path(&'d [u8]),
    /// A file's whole content, by its object ID.
    Content(&'d [u8]),
    /// A file, as the patch writes its name, and a line of the new version.
    Line(&'d [u8], usize),
}

/// Each place that the comparison `output` adds and what is there, or None
/// when the output is not what Git writes.
fn read(output: &[u8]) -> Option<Vec<(Place<'_>, &[u8])>> {
    let mut added = Vec::new();
    let mut rest = output;
    // `:<mode> <mode> <id> <id> <status>`, then a path or, for a rename, two
    while let Some(entry) = rest.strip_prefix(b":") {
        let (about, after) = cut(entry, 0)?;
        let about: Vec<&[u8]> = about.split(|&b| b == b' ').collect();
        let [_, _, old, new, status] = about[..] else {
            return None;
        };
        let status = status.first()?;
        let (mut path, mut after) = cut(after, 0)?;
        if matches!(status, b'R' | b'C') {
            (path, after) = cut(after, 0)?;
        }
        let new_path = matches!(status, b'A' | b'R' | b'C');
        if new_path {
            added.push((Place::Path(path), path));
        }
        // Not where only the mode is new.
        if new_path || old != new {
            added.push((Place::Content(path), new));
        }
        rest = after;
    }
    if rest.is_empty() {
        return Some(added);
    }

    // An empty entry, then the patch. Its hunks are read by their counts, so
    // that no added line passes for a header.
    let mut lines = rest.strip_prefix(b"\0")?.split(|&b| b == b'\n');
    let mut file: &[u8] = b"";
    let mut submodule = false;
    while let Some(line) = lines.next() {
        if line.starts_with(b"diff --git ") {
            submodule = false;
        } else if line.starts_with(b"index ") || line.starts_with(b"new ") {
            // `index <id>..<id> 160000`, `new file mode 160000` or `new mode 160000`
            submodule |= line.ends_with(b" 160000");
        }
        if let Some(name) = line.strip_prefix(b"+++ ") {
            // Git ends a name that holds a space with a tab.
            let name = name.strip_suffix(b"\t").unwrap_or(name);
            file = name.strip_prefix(b"b/").unwrap_or(name);
        }
        if !line.starts_with(b"@@ -") {
            continue;
        }
        let (mut old, mut at, mut new) = hunk(line)?;
        while old > 0 || new > 0 {
            let line = lines.next()?;
            match line.first() {
                Some(b'+') => {
                    // Git makes up the line for a submodule's commit.
                    if !submodule {
                        added.push((Place::Line(file, at), &line[1..]));
                    }
                    at += 1;
                    new = new.checked_sub(1)?;
                }
                Some(b'-') => old = old.checked_sub(1)?,
                Some(b'\\') => {} // No newline at end of file
                // Context, which the user's settings can add.
                Some(b' ') | None => {
                    at += 1;
                    old = old.checked_sub(1)?;
                    new = new.checked_sub(1)?;
                }
                Some(_) => return None,
            }
        }
    }
    Some(added)
}

/// What is before and after the first `end`.
pub fn cut(data: &[u8], end: u8) -> Option<(&[u8], &[u8])> {
    let at = data.iter().position(|&b| b == end)?;
    Some((&data[..at], &data[at + 1..]))
}

fn unreadable() -> Stop {
    Stop::new("cannot read the output of git diff")
}

/// The words a comparison adds, in its order.
pub struct Matches<'d, 'w>(Vec<(Place<'d>, &'w Word)>);

impl<'d, 'w> Matches<'d, 'w> {
    /// Of a file that is a copy, what its lines hold is left out: to allow a
    /// word would not let it pass.
    pub fn find(output: &'d [u8], policy: &'w Policy) -> Result<Matches<'d, 'w>> {
        let mut copies = HashSet::new();
        let mut found = Vec::new();
        // The contents come before the lines.
        for (place, text) in read(output).ok_or_else(unreadable)? {
            let word = match place {
                Place::Path(_) => first_in(&policy.words, text),
                Place::Content(file) => {
                    let copy = policy.copies.iter().find(|copy| copy.is_object(text));
                    copy.inspect(|_| _ = copies.insert(file))
                }
                Place::Line(file, _) if copies.contains(file) => None,
                Place::Line(..) => first_in(&policy.words, text),
            };
            found.extend(word.map(|word| (place, word)));
        }
        Ok(Matches(found))
    }

    /// Leaves only what another comparison, to the same new version, adds as
    /// well.
    pub fn keep_added(&mut self, output: &[u8]) -> Result<()> {
        let added = read(output).ok_or_else(unreadable)?.into_iter();
        let added: HashSet<Place> = added.map(|(place, _)| place).collect();
        self.0.retain(|(place, _)| added.contains(place));
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The problems, with `of` before each place.
    pub fn problems(&self, of: &str) -> Vec<Problem> {
        let problem = |(place, word): &(Place, &Word)| {
            word.found(&match place {
                Place::Path(path) => format!("{of}{} (path)", String::from_utf8_lossy(path)),
                Place::Content(path) => format!("{of}{}", String::from_utf8_lossy(path)),
                Place::Line(file, at) => format!("{of}{}:{at}", String::from_utf8_lossy(file)),
            })
        };
        self.0.iter().map(problem).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn added(output: &str) -> Option<Vec<String>> {
        let show = |(place, text)| {
            let text = String::from_utf8_lossy(text);
            match place {
                Place::Path(_) => format!("path {text}"),
                Place::Content(path) => format!("{} is {text}", String::from_utf8_lossy(path)),
                Place::Line(file, at) => format!("{}:{at} {text}", String::from_utf8_lossy(file)),
            }
        };
        Some(read(output.as_bytes())?.into_iter().map(show).collect())
    }

    #[test]
    fn hunks_are_read_by_their_counts() {
        let output = ":100644 100644 a b M\0a b.txt\0:100644 100755 a a M\0run\0\
            :100644 100644 a b R090\0old\0new\0\
            :000000 100644 0 b A\0c\0\0diff --git a/a b.txt b/a b.txt\n\
            --- a/a b.txt\t\n+++ b/a b.txt\t\n\
            @@ -1,2 +1 @@ x\n--- one\n-two\n+++ b/fake\n\
            @@ -9 +8,3 @@\n-y\n+@@ -1 +1 @@\n+\0z\n+w\n\\ No newline at end of file\n\
            diff --git a/c b/c\n--- /dev/null\n+++ b/c\n@@ -0,0 +1 @@\n+c\n";
        let want = [
            "a b.txt is b",
            "path new",
            "new is b",
            "path c",
            "c is b",
            "a b.txt:1 ++ b/fake",
            "a b.txt:8 @@ -1 +1 @@",
            "a b.txt:9 \0z",
            "a b.txt:10 w",
            "c:1 c",
        ];
        assert_eq!(added(output).unwrap(), want);
        assert_eq!(added("").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn a_hunk_header_ends_in_a_line_of_any_encoding() {
        assert_eq!(hunk(b"@@ -4,3 +5 @@ caf\xe9 @@"), Some((3, 5, 1)));
        assert_eq!(hunk(b"@@ -4,3 +5"), None);
        assert_eq!(hunk(b"@@ -4,3 +5,x @@"), None);
    }

    #[test]
    fn context_is_passed_over() {
        let output = ":1 1 a b M\0f\0\0+++ b/f\n@@ -4,3 +4,4 @@\n one\n+two\n\n four\n";
        assert_eq!(added(output).unwrap(), ["f is b", "f:5 two"]);
    }

    #[test]
    fn output_cut_off_is_no_answer() {
        let whole = ":1 1 a b M\0f\0\0+++ b/f\n@@ -0,0 +1,2 @@\n+a\n+b";
        assert!(added(whole).is_some());
        for cut_off in [&whole[..whole.len() - 3], ":1 1 a b M\0f", "warning: x"] {
            assert!(added(cut_off).is_none(), "{cut_off}");
        }
    }
}

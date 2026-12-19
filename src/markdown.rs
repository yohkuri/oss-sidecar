//! What the tool reads of Markdown, from Python's `markdown` module: fenced
//! code and ATX headings, line by line.
//!
//! It reads lines, not the nesting of lists, block quotes or HTML, and it
//! leaves out setext headings, whose `---` underline reads like a thematic
//! break. It reads bytes, as the syntax it looks for is ASCII; a caller that
//! needs text checks it is UTF-8 first.
//!
//! A line ends at CR, LF or CRLF, as CommonMark has it. Python's handoff
//! lint ended lines at LF only.

/// The lines of `data`, each without its end. Text after the last end is a
/// line; nothing after it is none.
pub fn lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    spans(data).map(|(_, line, _)| line)
}

/// The lines of `data` as [`lines`] has them, each with where it starts and
/// where the next one does, after its end.
fn spans(data: &[u8]) -> impl Iterator<Item = (usize, &[u8], usize)> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let rest = &data[at..];
        if rest.is_empty() {
            return None;
        }
        let end = rest
            .iter()
            .position(|&b| b == b'\n' || b == b'\r')
            .unwrap_or(rest.len());
        let after = match rest.get(end..end + 2) {
            Some(b"\r\n") => end + 2,
            _ => (end + 1).min(rest.len()),
        };
        let start = at;
        at += after;
        Some((start, &rest[..end], at))
    })
}

/// Whether the line holds nothing but spaces and tabs.
pub fn blank(line: &[u8]) -> bool {
    line.iter().all(|&b| b == b' ' || b == b'\t')
}

/// The run of backticks or tildes that opened a fenced block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fence {
    mark: u8,
    len: usize,
}

/// What follows an indent of at most three spaces, or nothing when the
/// line is indented further.
fn after_indent(line: &[u8]) -> &[u8] {
    let indent = line.iter().take(4).take_while(|&&b| b == b' ').count();
    if indent > 3 { b"" } else { &line[indent..] }
}

fn run_of(text: &[u8], mark: u8) -> usize {
    text.iter().take_while(|&&b| b == mark).count()
}

/// The fence that encloses the line after `line`, given the one that
/// enclosed it: a closing fence ends a block, and an opening one starts
/// one. A backtick fence whose info string holds a backtick opens nothing.
pub fn fence_after(line: &[u8], opened: Option<Fence>) -> Option<Fence> {
    let text = after_indent(line);
    let Some(&mark) = text.first().filter(|&&b| b == b'`' || b == b'~') else {
        return opened;
    };
    let len = run_of(text, mark);
    if len < 3 {
        return opened;
    }
    let tail = &text[len..];
    match opened {
        Some(open) if mark == open.mark && len >= open.len && blank(tail) => None,
        Some(open) => Some(open),
        None if mark == b'`' && tail.contains(&b'`') => None,
        None => Some(Fence { mark, len }),
    }
}

/// The level and raw title of an ATX heading: one to six `#` after at most
/// three spaces, then the end of the line or spaces and tabs before the
/// title.
pub fn heading(line: &[u8]) -> Option<(usize, &[u8])> {
    let text = after_indent(line);
    let level = run_of(text, b'#');
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &text[level..];
    let title_at = rest
        .iter()
        .position(|&b| b != b' ' && b != b'\t')
        .unwrap_or(rest.len());
    if title_at == 0 && !rest.is_empty() {
        return None;
    }
    Some((level, &rest[title_at..]))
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

/// An ATX heading or a fenced block, and the line it starts on, from 1.
#[derive(Debug)]
struct Item<'a> {
    line: usize,
    kind: Kind<'a>,
}

/// What a translation keeps of the source's structure.
#[derive(Debug, PartialEq, Eq)]
enum Kind<'a> {
    /// A heading, by its level.
    Heading(usize),
    /// A fenced block's lines, its fences and line ends included.
    Fenced(&'a [u8]),
}

impl Kind<'_> {
    fn describe(&self) -> String {
        match self {
            Kind::Heading(level) => format!("a level {level} heading"),
            Kind::Fenced(_) => "a fenced block".to_owned(),
        }
    }
}

/// The ATX headings and fenced blocks of `data`, in order. A fence left
/// open runs to the end.
fn outline(data: &[u8]) -> Vec<Item<'_>> {
    let mut items = Vec::new();
    let mut opened = None;
    let (mut first, mut start) = (0, 0);
    for (n, (at, line, next)) in (1..).zip(spans(data)) {
        let fence = fence_after(line, opened);
        if opened.is_some() {
            if fence.is_none() {
                let kind = Kind::Fenced(&data[start..next]);
                items.push(Item { line: first, kind });
            }
        } else if fence.is_some() {
            (first, start) = (n, at);
        } else if let Some((level, _)) = heading(line) {
            let kind = Kind::Heading(level);
            items.push(Item { line: n, kind });
        }
        opened = fence;
    }
    if opened.is_some() {
        let kind = Kind::Fenced(&data[start..]);
        items.push(Item { line: first, kind });
    }
    items
}

/// Where the headings and fenced blocks of `translation` first differ from
/// those of `source`: in the levels of the headings, or in the fenced
/// blocks byte for byte. None when they do not.
pub fn structure_mismatch(source: &[u8], translation: &[u8]) -> Option<String> {
    let (mut source, mut translation) = (
        outline(source).into_iter(),
        outline(translation).into_iter(),
    );
    loop {
        let (x, y) = match (source.next(), translation.next()) {
            (None, None) => return None,
            (Some(x), None) => {
                let (what, line) = (x.kind.describe(), x.line);
                return Some(format!(
                    "the translation lacks {what} for source line {line}"
                ));
            }
            (None, Some(y)) => {
                let (line, what) = (y.line, y.kind.describe());
                return Some(format!(
                    "translation line {line} has {what} beyond the source's"
                ));
            }
            (Some(x), Some(y)) => (x, y),
        };
        if x.kind == y.kind {
            continue;
        }
        return Some(match (&x.kind, &y.kind) {
            (Kind::Fenced(_), Kind::Fenced(_)) => format!(
                "the fenced block at source line {} differs from the one at translation line {}",
                x.line, y.line
            ),
            (a, b) => format!(
                "source line {} has {}, and translation line {} {}",
                x.line,
                a.describe(),
                y.line,
                b.describe()
            ),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(data: &str) -> Vec<&str> {
        lines(data.as_bytes())
            .map(|line| std::str::from_utf8(line).unwrap())
            .collect()
    }

    #[test]
    fn cr_lf_and_crlf_each_end_a_line() {
        assert_eq!(split("a\nb\rc\r\nd"), ["a", "b", "c", "d"]);
        assert_eq!(split("a\n"), ["a"]);
        assert_eq!(split("\n\r\n\r"), ["", "", ""]);
        assert_eq!(split("a\r\rb\n\n"), ["a", "", "b", ""]);
        assert_eq!(split(""), Vec::<&str>::new());
    }

    #[test]
    fn only_spaces_and_tabs_are_blank() {
        assert!(blank(b""));
        assert!(blank(b" \t "));
        assert!(!blank("\u{a0}".as_bytes()));
        assert!(!blank(b"\x0b"));
    }

    fn fences(text: &str) -> Vec<bool> {
        let mut opened = None;
        lines(text.as_bytes())
            .map(|line| {
                opened = fence_after(line, opened);
                opened.is_some()
            })
            .collect()
    }

    #[test]
    fn a_fence_closes_with_a_run_as_long_of_the_same_mark() {
        assert_eq!(fences("```\nx\n```\ny"), [true, true, false, false]);
        assert_eq!(
            fences("````\n```\n~~~~\n````` \n"),
            [true, true, true, false]
        );
        assert_eq!(fences("~~~\n```\n~~~\t\n"), [true, true, false]);
        assert_eq!(fences("```\n``` x\n"), [true, true]);
    }

    #[test]
    fn what_opens_no_fence() {
        assert_eq!(fences("``\n    ```\n``` a`b\n"), [false, false, false]);
        assert_eq!(fences("   ~~~ a`b\n"), [true]);
    }

    #[test]
    fn atx_headings_and_what_is_none() {
        let cases: [(&str, Option<(usize, &str)>); 10] = [
            ("# a", Some((1, "a"))),
            ("   ###### six", Some((6, "six"))),
            ("##", Some((2, ""))),
            ("## \t", Some((2, ""))),
            ("##\tNext ##", Some((2, "Next ##"))),
            ("####### seven", None),
            ("#hashtag", None),
            ("    # indented code", None),
            ("", None),
            ("text", None),
        ];
        for (line, want) in cases {
            let got = heading(line.as_bytes())
                .map(|(level, title)| (level, std::str::from_utf8(title).unwrap()));
            assert_eq!(got, want, "{line:?}");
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

    const DOC: &str = "# Title\n\nText.\n\n```sh\necho hi\n```\n\n## Part\n";
    const DOC_JA: &str = "# タイトル\n\n本文。\n\n```sh\necho hi\n```\n\n## 部\n";

    fn mismatch(source: &str, translation: &str) -> Option<String> {
        structure_mismatch(source.as_bytes(), translation.as_bytes())
    }

    /// Asserts that the structures differ, as `why` says among other things.
    fn differs(source: &str, translation: &str, why: &str) {
        let found = mismatch(source, translation);
        assert!(
            found.as_ref().is_some_and(|found| found.contains(why)),
            "{found:?}"
        );
    }

    #[test]
    fn a_translation_keeps_the_heading_levels() {
        assert_eq!(mismatch(DOC, DOC_JA), None);
        differs(
            "# a\n## b\n",
            "# a\n### b\n",
            "source line 2 has a level 2 heading, and translation line 2 a level 3 heading",
        );
        differs(
            "# a\n## b\n",
            "# a\n",
            "the translation lacks a level 2 heading for source line 2",
        );
        differs(
            "# a\n",
            "# a\n# b\n",
            "translation line 2 has a level 1 heading beyond the source's",
        );
        let none = "# a\n#hashtag\n    # indented code\n####### seven\n";
        assert_eq!(mismatch("# a\n", none), None);
    }

    #[test]
    fn a_translation_keeps_the_fenced_blocks_byte_for_byte() {
        let why = "the fenced block at source line 1 differs from the one at translation line 1";
        differs("```\nx # one\n```\n", "```\nx # 一\n```\n", why);
        let block = "~~~\n# not a heading\n~~~\n";
        assert_eq!(mismatch(block, block), None);
        // One left open runs to the end, and what is in it is no heading.
        assert_eq!(mismatch("```\n# a\n", "```\n# a\n"), None);
        differs("```\n# a\n", "```\n# b\n", why);
        assert_eq!(mismatch("``` a`b\n# x\n", "``` a`b\n# y\n"), None);
        differs(
            "# a\n```\nx\n```\n",
            "# a\n",
            "lacks a fenced block for source line 2",
        );
    }

    #[test]
    fn line_ends_count_in_fenced_blocks_and_cr_alone_ends_a_line() {
        let block = "```\nx\n```\n";
        assert_ne!(mismatch(block, "```\nx\n```"), None);
        assert_ne!(mismatch(block, "```\r\nx\r\n```\r\n"), None);
        assert_eq!(mismatch("```\r\nx\r\n```\r\n", "```\r\nx\r\n```\r\n"), None);
        // Outside a fenced block, they do not.
        assert_eq!(mismatch("# a\r\n## b\r\n", "# a\n## b"), None);
        differs("# a\r## b\r", "# a\r", "lacks a level 2 heading");
    }
}

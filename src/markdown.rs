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
    let mut rest = data;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let end = rest
            .iter()
            .position(|&b| b == b'\n' || b == b'\r')
            .unwrap_or(rest.len());
        let line = &rest[..end];
        let after = match rest.get(end..end + 2) {
            Some(b"\r\n") => end + 2,
            _ => (end + 1).min(rest.len()),
        };
        rest = &rest[after..];
        Some(line)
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
}

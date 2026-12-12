//! Python's `str` and `bytes` operations whose results the tool shows or
//! compares, where Rust's own differ.
//!
//! `casefold` and NFC are pinned to Unicode 16.0.0, the version of Python
//! 3.14: later tables fold and compose characters assigned since then
//! differently.

use unicode_normalization::UnicodeNormalization;

/// `str.isspace()` for one character. Rust's `char::is_whitespace` leaves
/// out the four separators U+001C to U+001F, which Python counts.
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `str.strip()`.
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// `bytes.strip()`: ASCII whitespace, with the vertical tab, which Rust's
/// `trim_ascii` keeps.
pub fn strip_bytes(data: &[u8]) -> &[u8] {
    let space = |b: &u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0b' | b'\x0c');
    let start = data.iter().position(|b| !space(b)).unwrap_or(data.len());
    let end = data
        .iter()
        .rposition(|b| !space(b))
        .map_or(start, |i| i + 1);
    &data[start..end]
}

/// Whether `str.splitlines()` ends a line at `c`. Besides `\n` and `\r`, it
/// takes the vertical tab, the form feed, U+001C to U+001E, NEL and the
/// Unicode line and paragraph separators.
fn is_line_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r'
            | '\u{b}'
            | '\u{c}'
            | '\u{1c}'
            | '\u{1d}'
            | '\u{1e}'
            | '\u{85}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

/// `str.splitlines()`: the lines without their ends, where `\r\n` is one
/// end. A text that ends with a line break has no empty last line.
pub fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if !is_line_break(c) {
            continue;
        }
        lines.push(&text[start..i]);
        start = i + c.len_utf8();
        if c == '\r' && chars.next_if(|&(_, next)| next == '\n').is_some() {
            start += 1;
        }
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// `report.one_line`: control characters and the Unicode line and paragraph
/// separators written as `unicode_escape` writes them, so that a finding
/// stays on one line. Everything else, the backslash included, is kept.
pub fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            // Category Cc is exactly what is_control matches, all below U+0100.
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            '\u{2028}' | '\u{2029}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// `str.casefold()`.
pub fn casefold(text: &str) -> String {
    caseless::default_case_fold_str(text)
}

/// `unicodedata.normalize("NFC", text)`.
pub fn nfc(text: &str) -> String {
    text.nfc().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_counts_more_characters_as_space_than_rust() {
        for c in ['\u{1c}', '\u{1f}', ' ', '\u{85}', '\u{a0}', '\u{3000}'] {
            assert!(is_space(c), "{c:?}");
        }
        for c in ['\u{1b}', '\u{200b}', '\u{feff}', 'a'] {
            assert!(!is_space(c), "{c:?}");
        }
        assert_eq!(strip("\u{1c} \u{3000}a b\u{85}\t"), "a b");
        assert_eq!(strip("\u{200b}a"), "\u{200b}a");
    }

    #[test]
    fn bytes_strip_only_ascii_whitespace() {
        assert_eq!(strip_bytes(b"\x0b \t{}\r\n\x0c"), b"{}");
        assert_eq!(strip_bytes(b"\x1c{}\xa0"), b"\x1c{}\xa0");
        assert_eq!(strip_bytes(b" \n "), b"");
        assert_eq!(strip_bytes(b""), b"");
    }

    #[test]
    fn splitlines_ends_lines_where_python_does() {
        assert_eq!(splitlines(""), Vec::<&str>::new());
        assert_eq!(splitlines("\n"), [""]);
        assert_eq!(splitlines("a\n\nb\n"), ["a", "", "b"]);
        assert_eq!(splitlines("a\r\nb\rc\n\rd"), ["a", "b", "c", "", "d"]);
        assert_eq!(
            splitlines("a\u{b}b\u{c}c\u{1c}d\u{1d}e\u{1e}f\u{85}g\u{2028}h\u{2029}i\u{1f}j"),
            ["a", "b", "c", "d", "e", "f", "g", "h", "i\u{1f}j"]
        );
        assert_eq!(splitlines("\r"), [""]);
        assert_eq!(splitlines("\r\r\n"), ["", ""]);
    }

    #[test]
    fn one_line_escapes_what_would_break_a_line() {
        assert_eq!(one_line("a\nb\tc\rd"), "a\\nb\\tc\\rd");
        assert_eq!(
            one_line("\u{0}\u{1b}\u{7f}\u{85}\u{9f}\u{2028}\u{2029}"),
            "\\x00\\x1b\\x7f\\x85\\x9f\\u2028\\u2029"
        );
        assert_eq!(
            one_line("a\\b \u{a0}\u{200b}\u{e9}"),
            "a\\b \u{a0}\u{200b}\u{e9}"
        );
    }

    #[test]
    fn the_tables_are_those_of_python_3_14() {
        assert_eq!(caseless::UNICODE_VERSION, (16, 0, 0));
        assert_eq!(unicode_normalization::UNICODE_VERSION, (16, 0, 0));
    }

    #[test]
    fn casefold_and_nfc() {
        assert_eq!(casefold("Stra\u{df}e \u{3a3}\u{fb01}"), "strasse \u{3c3}fi");
        assert_eq!(nfc("cafe\u{301}"), "caf\u{e9}");
        assert_eq!(casefold(&nfc("CAFE\u{301}")), "caf\u{e9}");
    }
}

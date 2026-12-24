//! Text as the tool shows it, and names as file systems compare them.

use std::fmt::Write;

use unicode_normalization::UnicodeNormalization;

/// `report.one_line`: control characters and the Unicode line and paragraph
/// separators written as `unicode_escape` writes them, so that a finding
/// stays on one line. Everything else, the backslash included, is kept.
pub fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        push_escaped(&mut out, c);
    }
    out
}

/// Appends `c` as [`one_line`] writes it.
fn push_escaped(out: &mut String, c: char) {
    match c {
        '\t' => out.push_str("\\t"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        // Category Cc is exactly what is_control matches, all below U+0100.
        c if c.is_control() => write!(out, "\\x{:02x}", c as u32).unwrap(),
        '\u{2028}' | '\u{2029}' => write!(out, "\\u{:04x}", c as u32).unwrap(),
        c => out.push(c),
    }
}

/// `unicodedata.normalize("NFC", text)`.
pub fn nfc(text: &str) -> String {
    text.nfc().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
}

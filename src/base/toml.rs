//! TOML that a person wrote, read for the tool.

use toml::Table;

/// Reads `text`, or says on one line why it is no TOML.
pub fn parse(text: &str) -> Result<Table, String> {
    text.parse().map_err(|e| message(text, &e))
}

/// The parser's message on one line, with where it stopped as a line and a
/// column. The parser's own display quotes the line, which hook output and
/// later readers of other files should not repeat.
fn message(text: &str, error: &toml::de::Error) -> String {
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

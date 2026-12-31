//! TOML that a person wrote, read for the tool, and strings that it writes.

use toml::Table;

use super::json::Value;

/// `text` as a TOML string.
pub fn quoted(text: &str) -> String {
    // A JSON string is a valid TOML basic string.
    Value::from(text).to_string()
}

/// Reads `text`, or says on one line why it is no TOML.
pub fn parse(text: &str) -> Result<Table, String> {
    text.parse().map_err(|e| message(text, &e))
}

/// The parser's message on one line, with where it stopped as a line and a
/// column. The parser's own display quotes the line, which hook output and
/// later readers of other files should not repeat.
fn message(text: &str, error: &toml::de::Error) -> String {
    let message = error.message().replace('\n', "; ");
    let Some(span) = error.span() else {
        return message;
    };
    let before = text.get(..span.start).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let last = before.rsplit('\n').next().unwrap_or("");
    let column = last.chars().count() + 1;
    format!("{message} (at line {line}, column {column})")
}

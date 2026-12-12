//! Python's `shlex.quote`, and `shlex.split` as the tool calls it: POSIX
//! rules, with `#` an ordinary character.

use std::borrow::Cow;
use std::fmt;

/// `shlex.quote`: the text as it is when every byte is an ASCII letter,
/// digit or one of `%+,-./:=@_`, and else in single quotes, with each single
/// quote written as `'"'"'`.
pub fn quote(text: &str) -> Cow<'_, str> {
    let safe = |b: u8| b.is_ascii_alphanumeric() || b"%+,-./:=@_".contains(&b);
    if text.is_empty() {
        Cow::Borrowed("''")
    } else if text.bytes().all(safe) {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(format!("'{}'", text.replace('\'', r#"'"'"'"#)))
    }
}

/// Why `split` could not read its input: Python raises `ValueError` with
/// these messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitError {
    NoClosingQuotation,
    NoEscapedCharacter,
}

impl fmt::Display for SplitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SplitError::NoClosingQuotation => "No closing quotation",
            SplitError::NoEscapedCharacter => "No escaped character",
        })
    }
}

impl std::error::Error for SplitError {}

/// Where `split` is in its input.
#[derive(Clone, Copy)]
enum State {
    Between,
    Word,
    Single,
    Double,
    /// After a backslash outside quotes.
    Escape,
    /// After a backslash in double quotes.
    DoubleEscape,
}

/// `shlex.split(text)`. Words are separated by spaces, tabs, carriage
/// returns and line feeds only. Outside quotes a backslash keeps the next
/// character; in double quotes it does so only before `"` or `\`, and stays
/// otherwise; in single quotes it is an ordinary character. Quotes may join
/// a word, and `''` is an empty word.
pub fn split(text: &str) -> Result<Vec<String>, SplitError> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut state = State::Between;
    let mut chars = text.chars();
    loop {
        let next = chars.next();
        state = match (state, next) {
            (State::Between, None) => break,
            (State::Word, None) => {
                words.push(word);
                break;
            }
            (State::Single | State::Double, None) => return Err(SplitError::NoClosingQuotation),
            (State::Escape | State::DoubleEscape, None) => {
                return Err(SplitError::NoEscapedCharacter);
            }
            (State::Between, Some(' ' | '\t' | '\r' | '\n')) => State::Between,
            (State::Word, Some(' ' | '\t' | '\r' | '\n')) => {
                words.push(std::mem::take(&mut word));
                State::Between
            }
            (State::Between | State::Word, Some('\'')) => State::Single,
            (State::Between | State::Word, Some('"')) => State::Double,
            (State::Between | State::Word, Some('\\')) => State::Escape,
            (State::Single, Some('\'')) | (State::Double, Some('"')) => State::Word,
            (State::Double, Some('\\')) => State::DoubleEscape,
            (State::DoubleEscape, Some(c)) => {
                if c != '"' && c != '\\' {
                    word.push('\\');
                }
                word.push(c);
                State::Double
            }
            (State::Between | State::Word | State::Escape, Some(c)) => {
                word.push(c);
                State::Word
            }
            (State::Single | State::Double, Some(c)) => {
                word.push(c);
                state
            }
        };
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_leaves_safe_ascii_alone() {
        assert_eq!(quote(""), "''");
        assert_eq!(quote("docs/a-b_c.md"), "docs/a-b_c.md");
        assert_eq!(quote("%+,-./:=@_"), "%+,-./:=@_");
        assert_eq!(quote("a b"), "'a b'");
        assert_eq!(quote("it's"), r#"'it'"'"'s'"#);
        assert_eq!(quote("~"), "'~'");
        assert_eq!(quote("caf\u{e9}"), "'caf\u{e9}'");
    }

    #[test]
    fn split_reads_what_quote_writes() {
        for text in ["", "a b", "it's", "\"\\$'", "a\n\u{2028}\t", "caf\u{e9}"] {
            assert_eq!(split(&quote(text)).unwrap(), [text], "{text:?}");
        }
    }

    #[test]
    fn split_follows_posix_quoting() {
        let words = |text| split(text).unwrap();
        assert_eq!(words(" a\tb\r\nc  "), ["a", "b", "c"]);
        assert_eq!(words(""), Vec::<String>::new());
        assert_eq!(words("''"), [""]);
        assert_eq!(words("'' \"\""), ["", ""]);
        assert_eq!(words("a'b c'\"d\""), ["ab cd"]);
        assert_eq!(words(r"a\ b \'"), ["a b", "'"]);
        assert_eq!(words(r#""a\"b\\c\d\$""#), [r#"a"b\c\d\$"#]);
        assert_eq!(words(r"'a\b'"), [r"a\b"]);
        assert_eq!(words("a#b # c"), ["a#b", "#", "c"]);
        assert_eq!(words("a\u{a0}b\x0bc"), ["a\u{a0}b\x0bc"]);
        assert_eq!(words("\\\n"), ["\n"]);
    }

    #[test]
    fn split_reports_an_unfinished_quote_or_escape() {
        assert_eq!(split("'open"), Err(SplitError::NoClosingQuotation));
        assert_eq!(split("a \"b"), Err(SplitError::NoClosingQuotation));
        assert_eq!(split("a\\"), Err(SplitError::NoEscapedCharacter));
        assert_eq!(split("\"a\\"), Err(SplitError::NoEscapedCharacter));
        assert_eq!(
            SplitError::NoClosingQuotation.to_string(),
            "No closing quotation"
        );
    }
}

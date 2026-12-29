//! Python's `shlex.quote`, and the words of a command line as a shell has
//! them, with `#` an ordinary character.

use std::borrow::Cow;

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

/// Whether `word`, as [`split`] gives it, stands between commands or before a
/// file, and so is none to run.
pub fn is_separator(word: &str) -> bool {
    matches!(word, ";" | "&" | "|" | "<" | ">" | "(" | ")")
}

/// Where `split` is in its input.
#[derive(Clone, Copy)]
enum State {
    Between,
    Word,
    Single,
    Double,
}

/// `shlex.split(text)`, but with each of `;&|<>()` outside quotes a word of its
/// own, as in `a; b`. Other words are separated by spaces, tabs, carriage
/// returns and line feeds only. Outside quotes a backslash keeps the next
/// character; in double quotes it does so only before `"` or `\`, and stays
/// otherwise; in single quotes it is an ordinary character. Quotes may join
/// a word, and `''` is an empty word. None when a quote or an escape is not
/// finished.
pub fn split(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut state = State::Between;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        state = match (state, c) {
            (
                State::Between | State::Word,
                ' ' | '\t' | '\r' | '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')',
            ) => {
                if matches!(state, State::Word) {
                    words.push(std::mem::take(&mut word));
                }
                if !c.is_ascii_whitespace() {
                    words.push(c.to_string());
                }
                State::Between
            }
            (State::Between | State::Word, '\'') => State::Single,
            (State::Between | State::Word, '"') => State::Double,
            (State::Between | State::Word, '\\') => {
                word.push(chars.next()?);
                State::Word
            }
            (State::Single, '\'') | (State::Double, '"') => State::Word,
            (State::Double, '\\') => {
                let c = chars.next()?;
                if c != '"' && c != '\\' {
                    word.push('\\');
                }
                word.push(c);
                State::Double
            }
            (State::Between | State::Word, c) => {
                word.push(c);
                State::Word
            }
            (State::Single | State::Double, c) => {
                word.push(c);
                state
            }
        };
    }
    match state {
        State::Between => {}
        State::Word => words.push(word),
        State::Single | State::Double => return None,
    }
    Some(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_leaves_safe_ascii_alone() {
        assert_eq!(quote(""), "''");
        assert_eq!(quote("docs/a-b_c.md"), "docs/a-b_c.md");
        assert_eq!(quote("%+,-./:=@_09AZaz"), "%+,-./:=@_09AZaz");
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
        assert_eq!(words("a;b 2>&1"), ["a", ";", "b", "2", ">", "&", "1"]);
        assert_eq!(
            words(r"(a<b) 'c;d' e\;f"),
            ["(", "a", "<", "b", ")", "c;d", "e;f"]
        );
    }

    #[test]
    fn split_refuses_an_unfinished_quote_or_escape() {
        for text in ["'open", "a \"b", "a\\", "\"a\\"] {
            assert_eq!(split(text), None, "{text}");
        }
    }
}

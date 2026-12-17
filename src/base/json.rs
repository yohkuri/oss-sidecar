//! JSON, read and written with serde_json. The Python version reads what
//! this one writes, and the other way round; the bytes may differ.
//!
//! Reading needs two serde_json features. `preserve_order` keeps keys in the
//! order of the input, as a Python dict does; a repeated key keeps its first
//! place and its last value, also as in Python. `float_roundtrip` reads every
//! number to the nearest float, as Python does; without it, a creation time
//! in the ownership record can come back one unit in the last place off,
//! which makes the tool's own directory look foreign.
//!
//! Inputs the tool and the agents never write are out of scope: `NaN` and
//! `Infinity`, numbers that overflow a float, integers beyond `u64` and
//! `i64`, UTF-16 and UTF-32. So is an escaped lone surrogate, the form the
//! Python version gave a path that is not UTF-8: it makes the whole document
//! unreadable, except in a hook payload (see [`loads_payload`]).

use std::borrow::Cow;

pub use serde_json::{Error, Map, Value};

const BOM: &[u8] = b"\xef\xbb\xbf";

/// Reads bytes as `json.loads(bytes)` does: a leading UTF-8 byte order mark
/// is skipped. For session states, `settings.local.json` and translation
/// records.
pub fn loads_bytes(data: &[u8]) -> Result<Value, Error> {
    serde_json::from_slice(data.strip_prefix(BOM).unwrap_or(data))
}

/// Reads a file opened as UTF-8 text, as `json.load` does: a byte order mark
/// is an error. For the ownership record.
pub fn loads_text(data: &[u8]) -> Result<Value, Error> {
    serde_json::from_slice(data)
}

/// Reads a hook payload: as [`loads_bytes`], after an escaped lone surrogate
/// is replaced with `\ufffd`. Without this, one such escape in a field the
/// tool never reads would cost the whole payload; the fields it does read
/// are paths and identifiers, which hold none.
pub fn loads_payload(data: &[u8]) -> Result<Value, Error> {
    loads_bytes(&replace_lone_surrogates(data))
}

fn unicode_escape(data: &[u8]) -> Option<u16> {
    let digits = data.strip_prefix(b"\\u")?.get(..4)?;
    if !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    u16::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

/// Replaces each `\uXXXX` escape of a surrogate that is not half of a pair
/// with `\ufffd`, leaving the rest of the bytes as they are.
fn replace_lone_surrogates(data: &[u8]) -> Cow<'_, [u8]> {
    let mut out = Cow::Borrowed(data);
    let mut i = 0;
    while i < data.len() {
        if data[i] != b'\\' {
            i += 1;
            continue;
        }
        match unicode_escape(&data[i..]) {
            Some(0xd800..=0xdbff)
                if matches!(unicode_escape(&data[i + 6..]), Some(0xdc00..=0xdfff)) =>
            {
                i += 12;
            }
            Some(0xd800..=0xdfff) => {
                out.to_mut()[i..i + 6].copy_from_slice(b"\\ufffd");
                i += 6;
            }
            // The byte after a backslash belongs to the same escape.
            _ => i += 2,
        }
    }
    out
}

/// Writes `value` indented by two spaces a level, keeping the order of the
/// keys and text outside ASCII as it is.
pub fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).expect("a JSON value always serializes into memory")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_may_start_with_a_byte_order_mark_and_text_may_not() {
        let data = b"\xef\xbb\xbf{\"a\": 1}";
        assert_eq!(loads_bytes(data).unwrap()["a"], 1);
        assert!(loads_text(data).is_err());
        assert_eq!(loads_text(&data[3..]).unwrap()["a"], 1);
    }

    #[test]
    fn an_escaped_lone_surrogate_makes_a_file_unreadable() {
        for data in [&br#"["\udcff"]"#[..], br#"["\ud800x"]"#, br#"["\uDC80"]"#] {
            assert!(loads_bytes(data).is_err(), "{data:?}");
            assert!(loads_text(data).is_err(), "{data:?}");
        }
    }

    #[test]
    fn a_payload_reads_an_escaped_lone_surrogate_as_a_replacement() {
        let payload = br#"{"cwd": "/a", "x": "a\udcffb\ud800", "y": "\uD83D\uDE00\\udcff"}"#;
        let value = loads_payload(payload).unwrap();
        assert_eq!(value["cwd"], "/a");
        assert_eq!(value["x"], "a\u{fffd}b\u{fffd}");
        // A pair stays a pair, and an escaped backslash ends no escape.
        assert_eq!(value["y"], "\u{1f600}\\udcff");
    }

    #[test]
    fn a_high_surrogate_before_another_high_one_is_replaced_alone() {
        let value = loads_payload(br#"["\ud800\ud83d\ude00"]"#).unwrap();
        assert_eq!(value[0], "\u{fffd}\u{1f600}");
    }

    #[test]
    fn a_payload_without_surrogates_is_not_copied() {
        let data = br#"{"a": "\u00e9\ud000\ud83d\ude00\\udcff"}"#;
        assert!(matches!(replace_lone_surrogates(data), Cow::Borrowed(_)));
    }

    #[test]
    fn a_broken_escape_is_left_for_the_parser() {
        for data in [
            &br#"["\u"]"#[..],
            br#"["\ud8"]"#,
            br#"["\uzzzz"]"#,
            b"[\"\\",
        ] {
            assert_eq!(replace_lone_surrogates(data).as_ref(), data);
            assert!(loads_payload(data).is_err());
        }
    }

    #[test]
    fn a_repeated_key_keeps_its_first_place_and_its_last_value() {
        let value = loads_bytes(br#"{"a": 1, "b": 2, "a": 3}"#).unwrap();
        assert_eq!(value.to_string(), r#"{"a":3,"b":2}"#);
    }

    #[test]
    fn numbers_read_to_the_nearest_float() {
        // serde_json's default parser reads each of these as another float;
        // Python and str::parse do not.
        for text in [
            "1765432109.8123457",
            "1760564859.3188741",
            "1709304625.7382627",
        ] {
            let value = loads_text(text.as_bytes()).unwrap();
            assert_eq!(value.as_f64(), Some(text.parse().unwrap()), "{text}");
            assert_eq!(value.to_string(), text);
        }
    }

    #[test]
    fn pretty_keeps_the_order_and_the_text() {
        let text = "{\n  \"b\": [\n    1,\n    2.5,\n    {}\n  ],\n  \"a\": \"\u{e9}\\n\",\n  \"c\": []\n}";
        assert_eq!(pretty(&loads_bytes(text.as_bytes()).unwrap()), text);
    }
}

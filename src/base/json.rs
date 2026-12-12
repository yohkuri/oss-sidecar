//! JSON read with serde_json and written byte for byte as Python's
//! `json.dumps` writes it.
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
use std::io::{self, Write};

use serde::Serialize;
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

/// The options of `json.dumps` that the tool sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dumps {
    /// Escape everything outside printable ASCII as `\uXXXX`.
    pub ensure_ascii: bool,
    /// Put each item on its own line, indented by this many spaces a level.
    pub indent: Option<usize>,
    /// Write the keys of every object in code point order.
    pub sort_keys: bool,
}

impl Dumps {
    /// `json.dumps(value)`.
    pub const DEFAULT: Dumps = Dumps {
        ensure_ascii: true,
        indent: None,
        sort_keys: false,
    };
}

/// Writes `value` as `json.dumps(value, ...)` does with these options.
pub fn dumps(value: &Value, options: Dumps) -> String {
    let mut out = Vec::new();
    let formatter = PyFormatter {
        options,
        level: 0,
        has_value: false,
    };
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    let written = if options.sort_keys {
        Sorted(value).serialize(&mut serializer)
    } else {
        value.serialize(&mut serializer)
    };
    written.expect("a JSON value always serializes into memory");
    String::from_utf8(out).expect("serde_json writes UTF-8")
}

// Sort references to entries without cloning the keys or their values.
struct Sorted<'a>(&'a Value);

impl Serialize for Sorted<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Array(items) => serializer.collect_seq(items.iter().map(Sorted)),
            Value::Object(map) => {
                let mut entries: Vec<_> = map.iter().collect();
                entries.sort_unstable_by_key(|&(key, _)| key);
                serializer.collect_map(entries.into_iter().map(|(k, v)| (k, Sorted(v))))
            }
            other => other.serialize(serializer),
        }
    }
}

/// serde_json's output with Python's separators, ASCII escapes and float
/// repr. serde_json escapes quotes, backslashes and control characters
/// itself, the same way Python does.
struct PyFormatter {
    options: Dumps,
    level: usize,
    has_value: bool,
}

impl PyFormatter {
    fn newline<W: ?Sized + Write>(&self, w: &mut W) -> io::Result<()> {
        if let Some(width) = self.options.indent {
            w.write_all(b"\n")?;
            const SPACES: &[u8] = &[b' '; 64];
            let mut remaining = width * self.level;
            while remaining > 0 {
                let count = remaining.min(SPACES.len());
                w.write_all(&SPACES[..count])?;
                remaining -= count;
            }
        }
        Ok(())
    }

    fn separator<W: ?Sized + Write>(&self, w: &mut W, first: bool) -> io::Result<()> {
        if !first {
            // Python drops the space after the comma only when it indents.
            let comma: &[u8] = if self.options.indent.is_some() {
                b","
            } else {
                b", "
            };
            w.write_all(comma)?;
        }
        self.newline(w)
    }

    fn open<W: ?Sized + Write>(&mut self, w: &mut W, bracket: &[u8]) -> io::Result<()> {
        self.level += 1;
        self.has_value = false;
        w.write_all(bracket)
    }

    fn close<W: ?Sized + Write>(&mut self, w: &mut W, bracket: &[u8]) -> io::Result<()> {
        self.level -= 1;
        // An empty container stays on one line: `[]` and `{}`.
        if self.has_value {
            self.newline(w)?;
        }
        w.write_all(bracket)
    }
}

impl serde_json::ser::Formatter for PyFormatter {
    fn begin_array<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.open(w, b"[")
    }

    fn end_array<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.close(w, b"]")
    }

    fn begin_array_value<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.separator(w, first)
    }

    fn end_array_value<W: ?Sized + Write>(&mut self, _w: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }

    fn begin_object<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.open(w, b"{")
    }

    fn end_object<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.close(w, b"}")
    }

    fn begin_object_key<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.separator(w, first)
    }

    fn begin_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }

    fn end_object_value<W: ?Sized + Write>(&mut self, _w: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }

    fn write_f64<W: ?Sized + Write>(&mut self, w: &mut W, value: f64) -> io::Result<()> {
        w.write_all(float_repr(value).as_bytes())
    }

    fn write_string_fragment<W: ?Sized + Write>(
        &mut self,
        w: &mut W,
        text: &str,
    ) -> io::Result<()> {
        if !self.options.ensure_ascii {
            return w.write_all(text.as_bytes());
        }
        // Python's ESCAPE_ASCII keeps only ' ' to '~', so DEL is escaped too.
        let mut start = 0;
        for (i, c) in text.match_indices(|c| !(' '..='~').contains(&c)) {
            w.write_all(&text.as_bytes()[start..i])?;
            for unit in c.encode_utf16() {
                write!(w, "\\u{unit:04x}")?;
            }
            start = i + c.len();
        }
        w.write_all(&text.as_bytes()[start..])
    }
}

/// Python's `repr(float)`, which `json.dumps` writes.
fn float_repr(x: f64) -> String {
    debug_assert!(x.is_finite());
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0" } else { "0.0" }.into();
    }
    // `{:e}` finds the fewest digits n that read back as x. When two n-digit
    // numbers are equally near, it rounds the tie up and Python rounds it to
    // even; `{:.(n-1)e}` rounds x correctly to n digits, which picks the even
    // one. Just above a power of two the floats below are closer together
    // than those above, so the correctly rounded number can read back as the
    // float below; there `{:e}` is already the one Python writes.
    let shortest = format!("{x:e}");
    let mantissa = shortest.split_once('e').map_or("", |(m, _)| m);
    let n = mantissa.bytes().filter(u8::is_ascii_digit).count();
    let rounded = format!("{x:.*e}", n - 1);
    let mut chosen = if rounded == shortest || rounded.parse::<f64>() == Ok(x) {
        rounded
    } else {
        shortest
    };
    let (mantissa, exponent) = chosen.split_once('e').expect("{:e} writes an exponent");
    let exponent: i32 = exponent.parse().expect("{:e} writes a decimal exponent");
    // repr writes a plain decimal from 1e-4 up to, but not including, 1e16.
    if !(-4..16).contains(&exponent) {
        return format!("{mantissa}e{exponent:+03}");
    }
    chosen.truncate(mantissa.len());
    let sign = usize::from(x.is_sign_negative());
    chosen.retain(|c| c != '.');
    let point = exponent + 1;
    if point <= 0 {
        for _ in point..0 {
            chosen.insert(sign, '0');
        }
        chosen.insert_str(sign, "0.");
    } else {
        let index = sign + point as usize;
        if index >= chosen.len() {
            chosen.extend(std::iter::repeat_n('0', index - chosen.len()));
            chosen.push_str(".0");
        } else {
            chosen.insert(index, '.');
        }
    }
    chosen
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
        assert_eq!(dumps(&value, Dumps::DEFAULT), r#"{"a": 3, "b": 2}"#);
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
            assert_eq!(dumps(&value, Dumps::DEFAULT), text);
        }
    }

    #[test]
    fn the_settings_the_tool_writes_with() {
        let value =
            loads_bytes("{\"b\": [1, 2.5, {}], \"a\": \"\u{e9}\\u007f\", \"c\": []}".as_bytes())
                .unwrap();
        let options = |ensure_ascii, indent, sort_keys| Dumps {
            ensure_ascii,
            indent,
            sort_keys,
        };
        assert_eq!(
            dumps(&value, options(true, None, false)),
            r#"{"b": [1, 2.5, {}], "a": "\u00e9\u007f", "c": []}"#
        );
        assert_eq!(
            dumps(&value, options(true, None, true)),
            r#"{"a": "\u00e9\u007f", "b": [1, 2.5, {}], "c": []}"#
        );
        assert_eq!(
            dumps(&value, options(false, Some(2), false)),
            "{\n  \"b\": [\n    1,\n    2.5,\n    {}\n  ],\n  \"a\": \"\u{e9}\u{7f}\",\n  \"c\": []\n}"
        );
        assert_eq!(
            dumps(&value, options(true, Some(2), true)),
            "{\n  \"a\": \"\\u00e9\\u007f\",\n  \"b\": [\n    1,\n    2.5,\n    {}\n  ],\n  \"c\": []\n}"
        );
    }

    #[test]
    fn sorting_reaches_nested_objects_and_keeps_arrays_in_order() {
        let value = loads_bytes(br#"{"z": [{"y": 1, "x": 2}, 0], "\u00e9": 1, "Z": 2}"#).unwrap();
        let options = Dumps {
            sort_keys: true,
            ..Dumps::DEFAULT
        };
        assert_eq!(
            dumps(&value, options),
            r#"{"Z": 2, "z": [{"x": 2, "y": 1}, 0], "\u00e9": 1}"#
        );
    }

    #[test]
    fn ascii_between_escapes_is_kept() {
        let value = Value::from("a\u{e9}B\u{1f600}z");
        assert_eq!(dumps(&value, Dumps::DEFAULT), r#""a\u00e9B\ud83d\ude00z""#);
    }

    #[test]
    fn characters_beyond_the_basic_plane_are_escaped_as_pairs() {
        let value = Value::from("\u{1f600}\u{2028}\"\\\n\u{1}");
        assert_eq!(
            dumps(&value, Dumps::DEFAULT),
            r#""\ud83d\ude00\u2028\"\\\n\u0001""#
        );
        let raw = Dumps {
            ensure_ascii: false,
            ..Dumps::DEFAULT
        };
        assert_eq!(
            dumps(&value, raw),
            "\"\u{1f600}\u{2028}\\\"\\\\\\n\\u0001\""
        );
    }

    #[test]
    fn every_power_of_two_and_its_neighbors_read_back() {
        // The subnormal powers of two, then the normal ones up to 2**1023.
        let subnormal = (0..52).map(|k| 1u64 << k);
        let normal = (1..2047).map(|exponent| exponent << 52);
        for bits in subnormal.chain(normal) {
            for bits in [bits - 1, bits, bits + 1] {
                let x = f64::from_bits(bits);
                assert_eq!(float_repr(x).parse::<f64>(), Ok(x), "{x:e}");
                assert_eq!(float_repr(-x).parse::<f64>(), Ok(-x), "{x:e}");
            }
        }
    }

    #[test]
    // The tie below is written as the float's exact value, which has more
    // digits than its repr.
    #[allow(clippy::excessive_precision)]
    fn float_repr_matches_python() {
        for (x, repr) in [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1.0, "1.0"),
            (0.1, "0.1"),
            (1e-4, "0.0001"),
            (1e-5, "1e-05"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1.5e300, "1.5e+300"),
            (5e-324, "5e-324"),
            (f64::MAX, "1.7976931348623157e+308"),
            (123456.789, "123456.789"),
            (-1765432109.25, "-1765432109.25"),
            // A tie between two shortest candidates goes to the even one.
            (-991700824265885.25, "-991700824265885.2"),
            // Correct rounding to 16 digits would give ...062e-08, which
            // reads back as the float below 2**-24.
            (2f64.powi(-24), "5.960464477539063e-08"),
        ] {
            assert_eq!(float_repr(x), repr, "{x:e}");
        }
    }
}

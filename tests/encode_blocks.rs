//! JSON, URL, XML and CSV output around the blocks of 32 bytes and the shorter steps in which the
//! shared engine goes through its input. The expected output comes from the rules written here.

use std::fmt::{self, Write as _};

use strfence::stream_encode::{
    BoundedJsonWriter, BoundedUrlWriter, BoundedXmlWriter, EncodedWriteResult,
};
use strfence::{csv, json, url, xml};

/// The public functions of one format, with results as (prefix length, output length).
struct Format {
    name: &'static str,
    escape: fn(char) -> Option<String>,
    len: fn(&str) -> usize,
    clamp: fn(&str, usize, usize) -> (usize, usize),
    clamp_utf8: fn(&[u8], usize, usize) -> (usize, usize),
    write: fn(&mut Calls, &str) -> fmt::Result,
    write_into: fn(&mut [u8], &str) -> (usize, usize),
    writer: Option<Writer>,
}

/// Writes some pieces with a suffix and returns (raw bytes, output length, suffix applied).
type Writer = fn(&mut [u8], &str, &[&str]) -> (usize, usize, bool);

/// Takes `left` calls and remembers them.
#[derive(Default)]
struct Calls {
    calls: Vec<String>,
    left: usize,
}

impl fmt::Write for Calls {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.left = self.left.checked_sub(1).ok_or(fmt::Error)?;
        self.calls.push(text.to_owned());
        Ok(())
    }
}

fn json_escape(ch: char) -> Option<String> {
    match ch {
        '"' => Some("\\\"".into()),
        '\\' => Some("\\\\".into()),
        '\u{8}' => Some("\\b".into()),
        '\t' => Some("\\t".into()),
        '\n' => Some("\\n".into()),
        '\u{c}' => Some("\\f".into()),
        '\r' => Some("\\r".into()),
        '\0'..='\u{1f}' => Some(format!("\\u{:04x}", u32::from(ch))),
        _ => None,
    }
}

fn url_escape(ch: char) -> Option<String> {
    if ch.is_ascii_alphanumeric() || "-._~".contains(ch) {
        return None;
    }
    let mut escape = String::new();
    for byte in ch.to_string().bytes() {
        write!(escape, "%{byte:02X}").unwrap();
    }
    Some(escape)
}

fn xml_escape(ch: char) -> Option<String> {
    let entity = match ch {
        '&' => "&amp;",
        '<' => "&lt;",
        '>' => "&gt;",
        '"' => "&quot;",
        '\'' => "&#39;",
        _ => return None,
    };
    Some(entity.into())
}

fn csv_escape(ch: char) -> Option<String> {
    (ch == '"').then(|| "\"\"".into())
}

fn finish(res: &EncodedWriteResult<'_>) -> (usize, usize, bool) {
    (
        res.retained_raw_bytes(),
        res.written_bytes(),
        res.suffix_applied(),
    )
}

macro_rules! entry {
    ($escape:ident, $module:ident, $len:ident, $clamp:ident, $clamp_utf8:ident, $write:ident,
     $write_into:ident, $output_len:ident, $writer:expr) => {
        Format {
            name: stringify!($module),
            escape: $escape,
            len: $module::$len,
            clamp: |text, max, suffix| {
                let res = $module::$clamp(text, max, suffix);
                assert_eq!(res.text(), &text[..res.text().len()]);
                (res.text().len(), res.$output_len())
            },
            clamp_utf8: |text, max, suffix| {
                let res = $module::$clamp_utf8(text, max, suffix).unwrap();
                (res.text().len(), res.$output_len())
            },
            write: |calls, text| $module::$write(calls, text),
            write_into: |dst, text| {
                let res = $module::$write_into(dst, text);
                (res.raw_prefix_len(), res.written_bytes())
            },
            writer: $writer,
        }
    };
}

macro_rules! writer {
    ($writer:ident) => {
        Some(|buf, suffix, pieces| {
            let mut writer = $writer::with_suffix(buf, suffix);
            for piece in pieces {
                writer.write_str(piece).unwrap();
            }
            finish(&writer.finish())
        })
    };
}

const fn formats() -> [Format; 4] {
    [
        entry!(
            json_escape,
            json,
            json_escaped_len,
            clamp_str_json_escaped_for_suffix,
            clamp_utf8_json_escaped_for_suffix,
            write_json_escaped,
            write_json_escaped_into,
            escaped_len,
            writer!(BoundedJsonWriter)
        ),
        entry!(
            url_escape,
            url,
            percent_encoded_len,
            clamp_str_percent_encoded_for_suffix,
            clamp_utf8_percent_encoded_for_suffix,
            write_percent_encoded,
            write_percent_encoded_into,
            encoded_len,
            writer!(BoundedUrlWriter)
        ),
        entry!(
            xml_escape,
            xml,
            xml_escaped_len,
            clamp_str_xml_escaped_for_suffix,
            clamp_utf8_xml_escaped_for_suffix,
            write_xml_escaped,
            write_xml_escaped_into,
            escaped_len,
            writer!(BoundedXmlWriter)
        ),
        entry!(
            csv_escape,
            csv,
            csv_field_len,
            clamp_str_csv_field_for_suffix,
            clamp_utf8_csv_field_for_suffix,
            write_csv_field,
            write_csv_field_into,
            encoded_len,
            None
        ),
    ]
}

/// The pieces that `write` has to write: runs of text that stays as it is, and escapes. An escape
/// of several bytes of input is a piece for each of them.
fn expected_calls(format: &Format, text: &str) -> Vec<String> {
    let quoted = format.name == "csv" && text.contains([',', '"', '\r', '\n']);
    let mut calls = vec![String::new()];
    for ch in text.chars() {
        if let Some(escape) = (format.escape)(ch) {
            let size = escape.len() / ch.len_utf8();
            for piece in escape.as_bytes().chunks(size) {
                calls.push(String::from_utf8(piece.to_vec()).unwrap());
            }
            calls.push(String::new());
        } else {
            calls.last_mut().unwrap().push(ch);
        }
    }
    calls.retain(|call| !call.is_empty());
    if quoted {
        calls.insert(0, "\"".into());
        calls.push("\"".into());
    }
    calls
}

/// Checks every function for one text, with the budgets in `caps` and some around the whole output.
fn check(format: &Format, text: &str, caps: impl Iterator<Item = usize>) {
    let name = format.name;
    let calls = expected_calls(format, text);
    let whole = calls.concat();
    assert_eq!((format.len)(text), whole.len(), "{name} {text:?}");
    for left in [calls.len(), calls.len() / 2] {
        let mut written = Calls {
            calls: vec![],
            left,
        };
        let res = (format.write)(&mut written, text);
        assert_eq!(res.is_ok(), left == calls.len(), "{name} {text:?}");
        assert_eq!(written.calls, calls[..left], "{name} {text:?}");
    }

    // Each prefix up to a character boundary, and the length of its output.
    let ends = text.char_indices().map(|(end, _)| end).chain([text.len()]);
    let prefixes: Vec<(usize, usize)> = ends
        .map(|end| (end, expected_calls(format, &text[..end]).concat().len()))
        .collect();
    for cap in caps.chain(whole.len().saturating_sub(2)..=whole.len() + 1) {
        for suffix in ["", "...", "0123456789"] {
            let budget = if whole.len() <= cap {
                cap
            } else {
                cap.saturating_sub(suffix.len())
            };
            let fitting = prefixes.partition_point(|&(_, len)| len <= budget);
            let (end, len) = prefixes[fitting - 1];
            let context = format!("{name} {text:?} cap {cap} suffix {suffix:?}");
            let plan = (format.clamp)(text, cap, suffix.len());
            assert_eq!(plan, (end, len), "{context}");
            let plan = (format.clamp_utf8)(text.as_bytes(), cap, suffix.len());
            assert_eq!(plan, (end, len), "{context}");

            let output = expected_calls(format, &text[..end]).concat();
            if suffix.is_empty() {
                let mut dst = vec![0xAA; cap];
                assert_eq!((format.write_into)(&mut dst, text), (end, len), "{context}");
                assert_eq!(&dst[..len], output.as_bytes(), "{context}");
                assert!(dst[len..].iter().all(|&byte| byte == 0xAA), "{context}");
            }
            let Some(writer) = format.writer else {
                continue;
            };
            let applied = end < text.len() && !suffix.is_empty() && suffix.len() <= cap;
            let written = output + if applied { suffix } else { "" };
            let (front, back) = text.split_at(prefixes[prefixes.len() / 2].0);
            for pieces in [&[text][..], &[front, "", back]] {
                let mut buf = vec![0xAA; cap];
                let res = writer(&mut buf, suffix, pieces);
                assert_eq!(res, (end, written.len(), applied), "{context}");
                assert_eq!(&buf[..written.len()], written.as_bytes(), "{context}");
            }
        }
    }
}

#[test]
fn a_special_character_at_every_place_around_a_block() {
    for format in &formats() {
        for before in 0..=66 {
            for after in [0, 9, 35] {
                for special in [
                    "\"", "\\", "\n", "\u{1}", "&", "<", ",", " ", "é", "€", "🦀",
                ] {
                    let text = ["a".repeat(before), special.into(), "b".repeat(after)].concat();
                    check(format, &text, before.saturating_sub(2)..before + 15);
                }
            }
        }
    }
}

#[test]
fn text_of_only_one_character_in_every_length_around_a_block() {
    for format in &formats() {
        for special in ["a", "\"", "\r", "\0", "'", ",", "/", "é", "€", "🦀"] {
            for count in 0..=35 {
                let text = special.repeat(count);
                check(format, &text, (0..8).map(|part| text.len() * part / 3));
            }
        }
    }
}

#[test]
fn every_ascii_byte_in_a_whole_block_and_in_each_step() {
    for format in &formats() {
        for byte in 0..0x80_u8 {
            let special = char::from(byte);
            // The first two are in a block, and the others in a step of 8, 4, 2 and 1 bytes.
            for (before, after) in [(0, 31), (40, 23), (64, 7), (64, 6), (68, 2), (70, 0)] {
                let text = format!("{}{special}{}", "a".repeat(before), "b".repeat(after));
                check(format, &text, [before, before + 2, before + 6].into_iter());
            }
        }
    }
}

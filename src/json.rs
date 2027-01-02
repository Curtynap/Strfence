//! RFC 8259 JSON-escaped byte-budget clamping and zero-allocation escaping.
//!
//! Escaping control characters (`\u0000` -> `\\u0000`, 6x expansion) or quotes
//! and backslashes (`"` -> `\"`, 2x expansion) can expand a clamped raw UTF-8
//! string well beyond a wire or log-line byte budget. This `#![no_std]`,
//! `#![forbid(unsafe_code)]`, zero-allocation module finds the exact tightest
//! Unicode scalar prefix whose RFC 8259 JSON-escaped representation fits within
//! `max_escaped_bytes` in a single `O(max_escaped_bytes)` pass, and writes the
//! escaped bytes directly to a [`core::fmt::Write`] sink or fixed byte slice.
//!
//! A NUL takes six bytes when escaped. Leave out the entire character
//! if the remaining budget cannot hold its escape sequence.
//!
//! ```
//! use strfence::json::clamp_str_json_escaped;
//! let escaped = clamp_str_json_escaped("a\0b", 6);
//! assert_eq!(escaped.text(), "a");
//! assert_eq!(escaped.escaped_len(), 1);
//! ```

use core::fmt;
use core::str::Utf8Error;

use crate::encode::{self, Format, Units};

/// The contents of a JSON string.
pub(crate) struct Json;

/// The long escapes of `0x00..=0x1F`, six bytes each.
const LONG: &str = "\
    \\u0000\\u0001\\u0002\\u0003\\u0004\\u0005\\u0006\\u0007\
    \\u0008\\u0009\\u000a\\u000b\\u000c\\u000d\\u000e\\u000f\
    \\u0010\\u0011\\u0012\\u0013\\u0014\\u0015\\u0016\\u0017\
    \\u0018\\u0019\\u001a\\u001b\\u001c\\u001d\\u001e\\u001f";

static UNITS: Units = {
    let mut units = Units::PLAIN;
    let mut byte = 0_u8;
    while byte < 0x20 {
        let (_, escape) = LONG.as_bytes().split_at(byte as usize * 6);
        units = units.escape(byte, escape.split_at(6).0);
        byte += 1;
    }
    units
        .escape(b'"', b"\\\"")
        .escape(b'\\', b"\\\\")
        .escape(0x08, b"\\b")
        .escape(b'\t', b"\\t")
        .escape(b'\n', b"\\n")
        .escape(0x0C, b"\\f")
        .escape(b'\r', b"\\r")
};
static LENS: [u8; 256] = UNITS.lens();

impl Format for Json {
    const UNITS: &'static Units = &UNITS;
    const LENS: &'static [u8; 256] = &LENS;

    #[inline]
    fn extra(byte: u8) -> u8 {
        let short = byte.wrapping_sub(0x08) < 6 && byte != 0x0B;
        let quoted = byte == b'"' || byte == b'\\';
        u8::from(byte < 0x20) * 5 - u8::from(short) * 4 + u8::from(quoted)
    }

    #[inline]
    fn write_escape(writer: &mut impl fmt::Write, byte: u8) -> fmt::Result {
        match byte {
            b'"' => writer.write_str("\\\""),
            b'\\' => writer.write_str("\\\\"),
            0x08 => writer.write_str("\\b"),
            b'\t' => writer.write_str("\\t"),
            b'\n' => writer.write_str("\\n"),
            0x0C => writer.write_str("\\f"),
            b'\r' => writer.write_str("\\r"),
            _ => {
                let at = usize::from(byte % 0x20) * 6;
                writer.write_str(&LONG[at..at + 6])
            }
        }
    }
}

/// The result of clamping a UTF-8 string against an RFC 8259 JSON-escaped byte cap.
///
/// `AsRef<str>`, `AsRef<[u8]>`, and [`core::fmt::Display`] view [`Self::text`]
/// (the unescaped raw prefix, control characters included); use
/// [`write_json_escaped`] or [`write_json_escaped_into`] to emit JSON-escaped
/// output.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct EscapedClampResult<'a> {
    raw_prefix: &'a str,
    escaped_len: usize,
    original_len: usize,
}

impl fmt::Debug for EscapedClampResult<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EscapedClampResult")
            .field("raw_prefix_len", &self.raw_prefix.len())
            .field("escaped_len", &self.escaped_len)
            .field("original_len", &self.original_len)
            .finish_non_exhaustive()
    }
}

impl<'a> EscapedClampResult<'a> {
    /// Returns the unescaped UTF-8 prefix whose JSON-escaped form fits within the cap.
    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.raw_prefix
    }

    /// Returns the exact UTF-8 byte length of [`Self::text`] after RFC 8259 JSON
    /// escaping (excluding surrounding quotes).
    #[must_use]
    pub const fn escaped_len(&self) -> usize {
        self.escaped_len
    }

    /// Returns the original unescaped input length in bytes.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether clamping removed any original input bytes.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.raw_prefix.len() < self.original_len
    }

    /// Returns the number of original unescaped input bytes omitted from [`Self::text`].
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len - self.raw_prefix.len()
    }
}

impl AsRef<str> for EscapedClampResult<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.raw_prefix
    }
}

impl AsRef<[u8]> for EscapedClampResult<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.raw_prefix.as_bytes()
    }
}

impl fmt::Display for EscapedClampResult<'_> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.raw_prefix)
    }
}

/// The result of writing an RFC 8259 JSON-escaped prefix into a fixed byte slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EscapedWriteResult {
    written_bytes: usize,
    raw_prefix_len: usize,
    original_len: usize,
}

impl EscapedWriteResult {
    /// Returns the number of JSON-escaped UTF-8 bytes written into the destination slice.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    /// Returns the byte length of the unescaped prefix represented by the written bytes.
    #[must_use]
    pub const fn raw_prefix_len(&self) -> usize {
        self.raw_prefix_len
    }

    /// Returns the original unescaped input length in bytes.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether clamping removed any original input bytes.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.raw_prefix_len < self.original_len
    }

    /// Returns the number of original unescaped input bytes omitted.
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len - self.raw_prefix_len
    }
}

/// Returns the exact byte length of `input` after RFC 8259 JSON string escaping
/// (excluding surrounding quotes), saturating at `usize::MAX`.
///
/// Escapes `"` (`\"`), `\` (`\\`), `\x08` (`\b`), `\t` (`\t`), `\n` (`\n`),
/// `\x0C` (`\f`), `\r` (`\r`), and other ASCII control bytes `0x00..=0x1F` as
/// lowercase `\u00xx`, leaving all other valid UTF-8 scalars verbatim.
///
/// # Examples
///
/// ```
/// use strfence::json::json_escaped_len;
///
/// assert_eq!(json_escaped_len("café"), 5);
/// assert_eq!(json_escaped_len("a\"b\nc\x00"), 13);
/// ```
#[must_use]
pub fn json_escaped_len(input: &str) -> usize {
    encode::encoded_len::<Json>(input)
}

/// Returns the longest UTF-8 prefix of `input` whose RFC 8259 JSON-escaped
/// representation (excluding surrounding quotes) fits within `max_escaped_bytes`.
///
/// Runs in `O(max_escaped_bytes)` time without allocating or copying.
///
/// # Examples
///
/// ```
/// use strfence::json::{clamp_str_json_escaped, write_json_escaped};
///
/// let clamped = clamp_str_json_escaped("a\x00b", 6);
/// // 'a' (1 B) fits; '\x00' needs 6 B (total 7 > 6), so only "a" is retained.
/// assert_eq!(clamped.text(), "a");
/// assert_eq!(clamped.escaped_len(), 1);
/// assert!(clamped.was_truncated());
///
/// let mut out = String::new();
/// write_json_escaped(&mut out, clamped.text()).unwrap();
/// assert_eq!(out, "a");
/// assert_eq!(out.len(), clamped.escaped_len());
/// ```
#[must_use]
#[inline]
pub fn clamp_str_json_escaped(input: &str, max_escaped_bytes: usize) -> EscapedClampResult<'_> {
    clamp_str_json_escaped_for_suffix(input, max_escaped_bytes, 0)
}

/// Returns a UTF-8 prefix of `input` fitting within `max_escaped_bytes` after
/// RFC 8259 JSON escaping, reserving `suffix_escaped_bytes` only when truncation
/// is required.
///
/// Runs in a single `O(max_escaped_bytes)` pass without scanning past the budget.
///
/// # Examples
///
/// ```
/// use strfence::json::clamp_str_json_escaped_for_suffix;
///
/// // "a\"b" escapes to `a\"b` (4 bytes), so it fits cap 4 without truncation.
/// let fit = clamp_str_json_escaped_for_suffix("a\"b", 4, 3);
/// assert_eq!(fit.text(), "a\"b");
/// assert_eq!(fit.escaped_len(), 4);
/// assert!(!fit.was_truncated());
///
/// // "a\"bc" escapes to 5 bytes (> 4), so 3 bytes are reserved for the suffix,
/// // leaving a 1-byte escaped prefix ("a").
/// let cut = clamp_str_json_escaped_for_suffix("a\"bc", 4, 3);
/// assert_eq!(cut.text(), "a");
/// assert_eq!(cut.escaped_len(), 1);
/// assert!(cut.was_truncated());
/// assert!(cut.escaped_len() + 3 <= 4);
/// ```
#[must_use]
pub fn clamp_str_json_escaped_for_suffix(
    input: &str,
    max_escaped_bytes: usize,
    suffix_escaped_bytes: usize,
) -> EscapedClampResult<'_> {
    let (raw_prefix, escaped_len) =
        encode::clamp::<Json>(input, max_escaped_bytes, suffix_escaped_bytes);
    EscapedClampResult {
        raw_prefix,
        escaped_len,
        original_len: input.len(),
    }
}

/// Validates `input` as full-slice strict UTF-8 and clamps by RFC 8259
/// JSON-escaped byte budget.
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice even
/// when malformed bytes appear beyond the escaped budget.
pub fn clamp_utf8_json_escaped(
    input: &[u8],
    max_escaped_bytes: usize,
) -> Result<EscapedClampResult<'_>, Utf8Error> {
    clamp_utf8_json_escaped_for_suffix(input, max_escaped_bytes, 0)
}

/// Validates `input` as full-slice strict UTF-8 and clamps by RFC 8259
/// JSON-escaped byte budget, reserving `suffix_escaped_bytes` only on truncation.
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice even
/// when malformed bytes appear beyond the escaped budget.
pub fn clamp_utf8_json_escaped_for_suffix(
    input: &[u8],
    max_escaped_bytes: usize,
    suffix_escaped_bytes: usize,
) -> Result<EscapedClampResult<'_>, Utf8Error> {
    // At most 1 escaped byte per raw byte (multi-byte scalars are 1:1; ASCII is >= 1:1),
    // so clamping the raw slice to `max_escaped_bytes` validates the full slice via
    // Strfence's SIMD tail validator while borrowing every byte that could possibly fit.
    let validated = crate::clamp_utf8(input, max_escaped_bytes)?;
    let prefix = validated.text();
    if validated.was_truncated() {
        // The input already exceeds `max_escaped_bytes` even unescaped, so truncation
        // is guaranteed and we clamp strictly to `max_escaped_bytes.saturating_sub(suffix_escaped_bytes)`.
        let suffix_budget = max_escaped_bytes.saturating_sub(suffix_escaped_bytes);
        let plan = clamp_str_json_escaped(prefix, suffix_budget);
        Ok(EscapedClampResult {
            raw_prefix: plan.text(),
            escaped_len: plan.escaped_len(),
            original_len: input.len(),
        })
    } else {
        Ok(clamp_str_json_escaped_for_suffix(
            prefix,
            max_escaped_bytes,
            suffix_escaped_bytes,
        ))
    }
}

/// Writes the RFC 8259 JSON-escaped form of `input` (excluding surrounding
/// quotes) directly into `writer` without allocating.
///
/// The number of bytes written equals [`json_escaped_len(input)`](json_escaped_len).
///
/// # Errors
///
/// Propagates any [`core::fmt::Error`] returned by `writer`.
pub fn write_json_escaped<W: fmt::Write>(writer: &mut W, input: &str) -> fmt::Result {
    encode::write::<Json>(writer, input)
}

/// Writes the longest RFC 8259 JSON-escaped UTF-8 prefix of `input` that fits
/// within `dst` without allocating.
///
/// All bytes written to `dst[..result.written_bytes()]` are valid UTF-8 and valid
/// RFC 8259 JSON string content (excluding surrounding quotes).
///
/// # Examples
///
/// ```
/// use strfence::json::write_json_escaped_into;
///
/// let mut buf = [0_u8; 6];
/// let res = write_json_escaped_into(&mut buf, "a\"🦀");
/// // 'a' (1 B) + `\"` (2 B) = 3 B; '🦀' needs 4 B (total 7 > 6).
/// assert_eq!(&buf[..res.written_bytes()], b"a\\\"");
/// assert!(res.was_truncated());
/// ```
#[must_use]
pub fn write_json_escaped_into(dst: &mut [u8], input: &str) -> EscapedWriteResult {
    let (prefix, len) = encode::clamp::<Json>(input, dst.len(), 0);
    encode::fill::<Json>(&mut dst[..len], prefix);
    EscapedWriteResult {
        written_bytes: len,
        raw_prefix_len: prefix.len(),
        original_len: input.len(),
    }
}

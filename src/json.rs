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

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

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

#[inline]
const fn ascii_json_escaped_len(byte: u8) -> usize {
    match byte {
        b'"' | b'\\' | 0x08 | b'\t' | b'\n' | 0x0C | b'\r' => 2,
        0x00..=0x1F => 6,
        _ => 1,
    }
}

#[inline]
const fn utf8_scalar_len(lead: u8) -> usize {
    if lead < 0x80 {
        1
    } else if lead < 0xE0 {
        2
    } else if lead < 0xF0 {
        3
    } else {
        4
    }
}

#[inline]
const fn is_plain_json_byte(byte: u8) -> bool {
    byte >= 0x20 && byte != b'"' && byte != b'\\'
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
    let mut total = 0_usize;
    for &b in input.as_bytes() {
        let cost = if is_plain_json_byte(b) {
            1
        } else {
            ascii_json_escaped_len(b)
        };
        total = total.saturating_add(cost);
    }
    total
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
    let bytes = input.as_bytes();
    let suffix_budget = max_escaped_bytes.saturating_sub(suffix_escaped_bytes);
    let mut i = 0_usize;
    let mut esc_len = 0_usize;
    let mut suffix_raw_end = 0_usize;
    let mut suffix_esc_len = 0_usize;

    while i < bytes.len() {
        let b = bytes[i];
        let (raw_cost, esc_cost) = if b < 0x80 {
            (1, ascii_json_escaped_len(b))
        } else {
            let len = utf8_scalar_len(b);
            (len, len)
        };
        let Some(next_esc) = esc_len.checked_add(esc_cost) else {
            return EscapedClampResult {
                raw_prefix: &input[..suffix_raw_end],
                escaped_len: suffix_esc_len,
                original_len: bytes.len(),
            };
        };
        if next_esc > max_escaped_bytes {
            return EscapedClampResult {
                raw_prefix: &input[..suffix_raw_end],
                escaped_len: suffix_esc_len,
                original_len: bytes.len(),
            };
        }
        i += raw_cost;
        esc_len = next_esc;
        if esc_len <= suffix_budget {
            suffix_raw_end = i;
            suffix_esc_len = esc_len;
        }
    }

    EscapedClampResult {
        raw_prefix: input,
        escaped_len: esc_len,
        original_len: bytes.len(),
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

#[inline]
fn escape_control_bytes(byte: u8) -> [u8; 6] {
    [
        b'\\',
        b'u',
        b'0',
        b'0',
        HEX_LOWER[(byte >> 4) as usize],
        HEX_LOWER[(byte & 0x0F) as usize],
    ]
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
    let bytes = input.as_bytes();
    let mut plain_start = 0_usize;

    for (i, &b) in bytes.iter().enumerate() {
        if is_plain_json_byte(b) {
            continue;
        }
        if i > plain_start {
            writer.write_str(&input[plain_start..i])?;
        }
        match b {
            b'"' => writer.write_str("\\\"")?,
            b'\\' => writer.write_str("\\\\")?,
            0x08 => writer.write_str("\\b")?,
            b'\t' => writer.write_str("\\t")?,
            b'\n' => writer.write_str("\\n")?,
            0x0C => writer.write_str("\\f")?,
            b'\r' => writer.write_str("\\r")?,
            _ => {
                let esc = escape_control_bytes(b);
                if let Ok(text) = core::str::from_utf8(&esc) {
                    writer.write_str(text)?;
                }
            }
        }
        plain_start = i + 1;
    }

    if plain_start < bytes.len() {
        writer.write_str(&input[plain_start..])?;
    }
    Ok(())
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
    let plan = clamp_str_json_escaped(input, dst.len());
    let src = plan.text().as_bytes();
    let mut out_pos = 0_usize;
    let mut plain_start = 0_usize;

    for (i, &b) in src.iter().enumerate() {
        if is_plain_json_byte(b) {
            continue;
        }
        if i > plain_start {
            let run = &src[plain_start..i];
            dst[out_pos..out_pos + run.len()].copy_from_slice(run);
            out_pos += run.len();
        }
        match b {
            b'"' => {
                dst[out_pos..out_pos + 2].copy_from_slice(b"\\\"");
                out_pos += 2;
            }
            b'\\' => {
                dst[out_pos..out_pos + 2].copy_from_slice(b"\\\\");
                out_pos += 2;
            }
            0x08 => {
                dst[out_pos..out_pos + 2].copy_from_slice(b"\\b");
                out_pos += 2;
            }
            b'\t' => {
                dst[out_pos..out_pos + 2].copy_from_slice(b"\\t");
                out_pos += 2;
            }
            b'\n' => {
                dst[out_pos..out_pos + 2].copy_from_slice(b"\\n");
                out_pos += 2;
            }
            0x0C => {
                dst[out_pos..out_pos + 2].copy_from_slice(b"\\f");
                out_pos += 2;
            }
            b'\r' => {
                dst[out_pos..out_pos + 2].copy_from_slice(b"\\r");
                out_pos += 2;
            }
            _ => {
                let esc = escape_control_bytes(b);
                dst[out_pos..out_pos + 6].copy_from_slice(&esc);
                out_pos += 6;
            }
        }
        plain_start = i + 1;
    }

    if plain_start < src.len() {
        let run = &src[plain_start..];
        dst[out_pos..out_pos + run.len()].copy_from_slice(run);
        out_pos += run.len();
    }

    EscapedWriteResult {
        written_bytes: out_pos,
        raw_prefix_len: src.len(),
        original_len: input.len(),
    }
}

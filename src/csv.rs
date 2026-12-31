//! RFC 4180 CSV field byte-budget clamping and zero-allocation quoting.
//!
//! Enclosing a CSV field containing `,`, `"`, `\r`, or `\n` in surrounding
//! double quotes (`"..."`) adds 2 bytes, and doubling each internal `"` to `""`
//! expands every quote byte by 2x. Clamping raw UTF-8 before quoting can exceed
//! a fixed wire, column, or log-line byte budget, while slicing an
//! already-quoted field can orphan the closing quote, split a `""` escape pair,
//! or cut through a multi-byte UTF-8 scalar.
//!
//! This `#![no_std]`, `#![forbid(unsafe_code)]`, zero-allocation module finds
//! the exact tightest Unicode scalar prefix whose RFC 4180 CSV field encoding
//! fits within `max_encoded_bytes` in a single `O(max_encoded_bytes)` pass, and
//! writes the encoded field directly to a [`core::fmt::Write`] sink or fixed
//! byte slice.
//!
//! # Quoting Policy
//!
//! Follows RFC 4180 §2 structural field quoting:
//!
//! - A field is wrapped in double quotes (`"..."`, +2 bytes) if and only if it
//!   contains `,`, `"`, `\r`, or `\n`.
//! - Inside a quoted field, every `"` byte doubles to `""` (2 bytes).
//! - All other valid Unicode scalar values pass through verbatim (1..=4 UTF-8
//!   bytes).
//! - An empty field `""` needs no quoting (`encoded_len == 0`,
//!   `needs_quoting == false`).
//!
//! This module handles RFC 4180 structural quoting and does not sanitize
//! spreadsheet formula prefixes (`=`, `+`, `-`, `@`) or strip control and
//! bidirectional characters; callers needing display hygiene can pair this
//! module with [`crate::hygiene`].
//!
//! Adding the first `,`, `"`, `\r`, or `\n` triggers the 2-byte surrounding
//! quote transition (and `+2` more for a doubled `"`). If the remaining budget
//! cannot hold that transition, the prefix stops before the trigger character
//! and remains unquoted:
//!
//! ```
//! use strfence::csv::{clamp_str_csv_field, write_csv_field};
//!
//! // "a" fits unquoted (1 B); adding ',' would require `"a,"` (4 B > 3).
//! let clamped = clamp_str_csv_field("a,b", 3);
//! assert_eq!(clamped.text(), "a");
//! assert_eq!(clamped.encoded_len(), 1);
//! assert!(!clamped.needs_quoting());
//! assert!(clamped.was_truncated());
//!
//! let mut out = String::new();
//! write_csv_field(&mut out, clamped.text()).unwrap();
//! assert_eq!(out, "a");
//! assert_eq!(out.len(), clamped.encoded_len());
//! ```
//!
//! # Logging
//!
//! [`core::fmt::Debug`] for [`CsvClampResult`] reports metadata (byte counts
//! and quoting state) without printing borrowed input text. Use
//! [`CsvClampResult::text`], [`core::fmt::Display`], [`write_csv_field`], or
//! [`write_csv_field_into`] only when the retained text is appropriate for the
//! destination.

use core::fmt;
use core::str::Utf8Error;

/// The result of clamping a UTF-8 string against an RFC 4180 CSV field byte cap.
///
/// The result borrows the input and cannot outlive the slice it references.
/// [`core::fmt::Display`] formats [`Self::text`] (the unquoted raw prefix);
/// use [`write_csv_field`] or [`write_csv_field_into`] to emit RFC 4180
/// encoded field output.
///
/// ```compile_fail
/// use strfence::csv::clamp_utf8_csv_field;
///
/// let result = {
///     let bytes = Vec::from(b"a,b");
///     clamp_utf8_csv_field(&bytes, 5).unwrap()
/// };
/// assert_eq!(result.text(), "a,b");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct CsvClampResult<'a> {
    raw_prefix: &'a str,
    encoded_len: usize,
    needs_quoting: bool,
    original_len: usize,
}

impl fmt::Debug for CsvClampResult<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CsvClampResult")
            .field("raw_prefix_len", &self.raw_prefix.len())
            .field("encoded_len", &self.encoded_len)
            .field("needs_quoting", &self.needs_quoting)
            .field("original_len", &self.original_len)
            .finish_non_exhaustive()
    }
}

impl<'a> CsvClampResult<'a> {
    /// Returns the raw UTF-8 prefix whose RFC 4180 CSV field encoding fits
    /// within the cap.
    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.raw_prefix
    }

    /// Returns the exact UTF-8 byte length of [`Self::text`] after RFC 4180 CSV
    /// field encoding (including surrounding quotes and doubled `"` bytes when
    /// [`Self::needs_quoting`] is `true`).
    #[must_use]
    pub const fn encoded_len(&self) -> usize {
        self.encoded_len
    }

    /// Returns whether [`Self::text`] requires surrounding RFC 4180 double
    /// quotes (`"..."`) because it contains `,`, `"`, `\r`, or `\n`.
    #[must_use]
    pub const fn needs_quoting(&self) -> bool {
        self.needs_quoting
    }

    /// Returns the original raw input length in UTF-8 bytes.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether clamping removed any original input bytes.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.raw_prefix.len() < self.original_len
    }

    /// Returns the number of original raw input bytes omitted from
    /// [`Self::text`].
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len - self.raw_prefix.len()
    }
}

impl AsRef<str> for CsvClampResult<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.raw_prefix
    }
}

impl AsRef<[u8]> for CsvClampResult<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.raw_prefix.as_bytes()
    }
}

impl fmt::Display for CsvClampResult<'_> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.raw_prefix)
    }
}

/// The result of writing an RFC 4180 CSV field prefix into a fixed byte slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CsvWriteResult {
    written_bytes: usize,
    raw_prefix_len: usize,
    original_len: usize,
    quoted: bool,
}

impl CsvWriteResult {
    /// Returns the number of RFC 4180 encoded UTF-8 bytes written into the
    /// destination slice.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    /// Returns the byte length of the raw UTF-8 prefix represented by the
    /// written field.
    #[must_use]
    pub const fn raw_prefix_len(&self) -> usize {
        self.raw_prefix_len
    }

    /// Returns the original raw input length in UTF-8 bytes.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether the written field was enclosed in RFC 4180 double
    /// quotes (`"..."`).
    #[must_use]
    pub const fn quoted(&self) -> bool {
        self.quoted
    }

    /// Returns whether clamping removed any original input bytes.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.raw_prefix_len < self.original_len
    }

    /// Returns the number of original raw input bytes omitted.
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len - self.raw_prefix_len
    }
}

#[inline]
const fn is_csv_quote_trigger(byte: u8) -> bool {
    matches!(byte, b',' | b'"' | b'\r' | b'\n')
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

/// Returns whether `input` requires surrounding RFC 4180 double quotes
/// (`"..."`).
///
/// Returns `true` if and only if `input` contains `,`, `"`, `\r`, or `\n`.
/// Empty input returns `false`.
///
/// # Examples
///
/// ```
/// use strfence::csv::needs_csv_quoting;
///
/// assert!(!needs_csv_quoting(""));
/// assert!(!needs_csv_quoting("café 123"));
/// assert!(needs_csv_quoting("a,b"));
/// assert!(needs_csv_quoting("say \"hi\""));
/// assert!(needs_csv_quoting("line1\nline2"));
/// assert!(needs_csv_quoting("line1\rline2"));
/// ```
#[must_use]
pub fn needs_csv_quoting(input: &str) -> bool {
    input.as_bytes().iter().any(|&b| is_csv_quote_trigger(b))
}

/// Returns the exact UTF-8 byte length of `input` encoded as an RFC 4180 CSV
/// field, saturating at `usize::MAX`.
///
/// Unquoted fields (containing none of `,`, `"`, `\r`, `\n`) have length
/// `input.len()`. Quoted fields add 2 bytes for surrounding `"..."` plus 1
/// extra byte for each internal `"` doubled to `""`.
///
/// # Examples
///
/// ```
/// use strfence::csv::csv_field_len;
///
/// assert_eq!(csv_field_len(""), 0);
/// assert_eq!(csv_field_len("café"), 5);
/// assert_eq!(csv_field_len("a,b"), 5);
/// assert_eq!(csv_field_len("\""), 4);
/// assert_eq!(csv_field_len("a\"b"), 6);
/// ```
#[must_use]
pub fn csv_field_len(input: &str) -> usize {
    let bytes = input.as_bytes();
    let mut needs_quote = false;
    let mut extra_quotes = 0_usize;

    for &b in bytes {
        if b == b'"' {
            needs_quote = true;
            extra_quotes += 1;
        } else if b == b',' || b == b'\r' || b == b'\n' {
            needs_quote = true;
        }
    }

    if needs_quote {
        bytes.len().saturating_add(extra_quotes).saturating_add(2)
    } else {
        bytes.len()
    }
}

/// Returns the longest UTF-8 prefix of `input` whose RFC 4180 CSV field
/// encoding fits within `max_encoded_bytes`.
///
/// Never splits a UTF-8 scalar, leaves an unclosed quote, or emits an unpaired
/// internal quote. Runs in a single `O(max_encoded_bytes)` pass without
/// scanning the discarded tail or allocating.
///
/// # Examples
///
/// ```
/// use strfence::csv::clamp_str_csv_field;
///
/// // Adding '"' from unquoted requires `""""` (4 bytes), so cap 3 retains "".
/// let cliff = clamp_str_csv_field("\"a", 3);
/// assert_eq!(cliff.text(), "");
/// assert_eq!(cliff.encoded_len(), 0);
/// assert!(!cliff.needs_quoting());
/// assert!(cliff.was_truncated());
///
/// // At cap 4, `""""` fits cleanly.
/// let quoted = clamp_str_csv_field("\"a", 4);
/// assert_eq!(quoted.text(), "\"");
/// assert_eq!(quoted.encoded_len(), 4);
/// assert!(quoted.needs_quoting());
/// assert!(quoted.was_truncated());
/// ```
#[must_use]
#[inline]
pub fn clamp_str_csv_field(input: &str, max_encoded_bytes: usize) -> CsvClampResult<'_> {
    clamp_str_csv_field_for_suffix(input, max_encoded_bytes, 0)
}

/// Returns a UTF-8 prefix of `input` fitting within `max_encoded_bytes` as an
/// RFC 4180 CSV field, reserving `suffix_bytes` only when truncation is
/// required.
///
/// Runs in a single `O(max_encoded_bytes)` pass without scanning past the
/// budget or allocating.
///
/// `suffix_bytes` represents the byte length of a **plain** truncation marker
/// (such as `"..."`, 3 bytes) containing none of `,`, `"`, `\r`, or `\n`:
///
/// - When [`csv_field_len(input)`](csv_field_len) `<= max_encoded_bytes`,
///   returns all of `input` with [`CsvClampResult::was_truncated`] equal to
///   `false` so the caller omits the suffix.
/// - When `input` exceeds `max_encoded_bytes` after CSV encoding, returns the
///   longest scalar-boundary prefix fitting within
///   `max_encoded_bytes.saturating_sub(suffix_bytes)` with
///   [`CsvClampResult::was_truncated`] equal to `true`.
///   - If [`CsvClampResult::needs_quoting`] is `true`, the caller emits the
///     plain suffix **inside** the closing quote (e.g., `"a,b..."`), adding
///     `suffix_bytes` bytes cleanly within `max_encoded_bytes`.
///   - If [`CsvClampResult::needs_quoting`] is `false`, the caller emits the
///     plain suffix directly after the unquoted prefix (e.g., `a...`), also
///     adding `suffix_bytes` bytes cleanly within `max_encoded_bytes`.
///
/// If `suffix_bytes > max_encoded_bytes` and truncation occurs, the retained
/// prefix is empty (`""`, `encoded_len == 0`, `needs_quoting == false`) without
/// panicking; callers enforcing a hard total ceiling should ensure
/// `suffix_bytes <= max_encoded_bytes` or fall back when the suffix alone
/// cannot fit.
///
/// # Examples
///
/// ```
/// use strfence::csv::{clamp_str_csv_field_for_suffix, write_csv_field};
///
/// // "a,b" encodes to `"a,b"` (5 bytes), fitting cap 5 without truncation.
/// let fit = clamp_str_csv_field_for_suffix("a,b", 5, 3);
/// assert_eq!(fit.text(), "a,b");
/// assert_eq!(fit.encoded_len(), 5);
/// assert!(fit.needs_quoting());
/// assert!(!fit.was_truncated());
///
/// // "a,bc" encodes to 6 bytes (> 5), reserving 3 bytes (budget 2 bytes):
/// // adding ',' would require `"a,"` (4 B > 2), so "a" is retained unquoted.
/// let cut_unquoted = clamp_str_csv_field_for_suffix("a,bc", 5, 3);
/// assert_eq!(cut_unquoted.text(), "a");
/// assert_eq!(cut_unquoted.encoded_len(), 1);
/// assert!(!cut_unquoted.needs_quoting());
/// assert!(cut_unquoted.was_truncated());
/// assert!(cut_unquoted.encoded_len() + 3 <= 5);
///
/// // "a,bcdef" encodes to 9 bytes (> 8), reserving 3 bytes (budget 5 bytes):
/// // "a,b" fits quoted (`"a,b"`, 5 B), so `"a,b..."` fits within 8 bytes.
/// let cut_quoted = clamp_str_csv_field_for_suffix("a,bcdef", 8, 3);
/// assert_eq!(cut_quoted.text(), "a,b");
/// assert_eq!(cut_quoted.encoded_len(), 5);
/// assert!(cut_quoted.needs_quoting());
/// assert!(cut_quoted.was_truncated());
/// let mut field = String::new();
/// write_csv_field(&mut field, &format!("{}...", cut_quoted.text())).unwrap();
/// assert_eq!(field, "\"a,b...\"");
/// assert_eq!(field.len(), cut_quoted.encoded_len() + 3);
/// ```
#[must_use]
pub fn clamp_str_csv_field_for_suffix(
    input: &str,
    max_encoded_bytes: usize,
    suffix_bytes: usize,
) -> CsvClampResult<'_> {
    let bytes = input.as_bytes();
    let suffix_budget = max_encoded_bytes.saturating_sub(suffix_bytes);
    let mut i = 0_usize;
    let mut inner_len = 0_usize;
    let mut enc_len = 0_usize;
    let mut needs_quote = false;
    let mut suffix_raw_end = 0_usize;
    let mut suffix_enc_len = 0_usize;
    let mut suffix_needs_quote = false;

    while i < bytes.len() {
        let b = bytes[i];
        let (raw_cost, inner_cost, triggers_quote) = if b < 0x80 {
            match b {
                b'"' => (1, 2, true),
                b',' | b'\r' | b'\n' => (1, 1, true),
                _ => (1, 1, false),
            }
        } else {
            let len = utf8_scalar_len(b);
            (len, len, false)
        };

        let next_needs_quote = needs_quote || triggers_quote;
        let Some(next_inner) = inner_len.checked_add(inner_cost) else {
            return CsvClampResult {
                raw_prefix: &input[..suffix_raw_end],
                encoded_len: suffix_enc_len,
                needs_quoting: suffix_needs_quote,
                original_len: bytes.len(),
            };
        };
        let next_enc = if next_needs_quote {
            let Some(v) = next_inner.checked_add(2) else {
                return CsvClampResult {
                    raw_prefix: &input[..suffix_raw_end],
                    encoded_len: suffix_enc_len,
                    needs_quoting: suffix_needs_quote,
                    original_len: bytes.len(),
                };
            };
            v
        } else {
            next_inner
        };

        if next_enc > max_encoded_bytes {
            return CsvClampResult {
                raw_prefix: &input[..suffix_raw_end],
                encoded_len: suffix_enc_len,
                needs_quoting: suffix_needs_quote,
                original_len: bytes.len(),
            };
        }

        i += raw_cost;
        inner_len = next_inner;
        enc_len = next_enc;
        needs_quote = next_needs_quote;
        if enc_len <= suffix_budget {
            suffix_raw_end = i;
            suffix_enc_len = enc_len;
            suffix_needs_quote = needs_quote;
        }
    }

    CsvClampResult {
        raw_prefix: input,
        encoded_len: enc_len,
        needs_quoting: needs_quote,
        original_len: bytes.len(),
    }
}

/// Validates `input` as full-slice strict UTF-8 and clamps by an RFC 4180 CSV
/// field byte budget.
///
/// Validates the entire slice via Strfence's SIMD tail validator before
/// returning.
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice,
/// matching [`core::str::from_utf8`], even when malformed bytes appear beyond
/// `max_encoded_bytes` or `max_encoded_bytes` is zero.
///
/// # Examples
///
/// ```
/// use strfence::csv::clamp_utf8_csv_field;
///
/// let ok = clamp_utf8_csv_field(b"a,b", 4).unwrap();
/// assert_eq!(ok.text(), "a,");
/// assert_eq!(ok.encoded_len(), 4);
/// assert!(ok.needs_quoting());
/// assert!(ok.was_truncated());
///
/// let err = clamp_utf8_csv_field(b"a,b\xff", 1).unwrap_err();
/// assert_eq!(err.valid_up_to(), 3);
/// assert_eq!(err.error_len(), Some(1));
/// ```
#[inline]
pub fn clamp_utf8_csv_field(
    input: &[u8],
    max_encoded_bytes: usize,
) -> Result<CsvClampResult<'_>, Utf8Error> {
    clamp_utf8_csv_field_for_suffix(input, max_encoded_bytes, 0)
}

/// Validates `input` as full-slice strict UTF-8 and clamps by an RFC 4180 CSV
/// field byte budget, reserving `suffix_bytes` for a plain truncation suffix
/// only when truncation occurs.
///
/// Validates the entire slice via Strfence's SIMD tail validator before
/// returning. See [`clamp_str_csv_field_for_suffix`] for plain-suffix
/// composition details.
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice,
/// matching [`core::str::from_utf8`], even when malformed bytes appear beyond
/// `max_encoded_bytes` or `max_encoded_bytes` is zero.
///
/// # Examples
///
/// ```
/// use strfence::csv::clamp_utf8_csv_field_for_suffix;
///
/// let res = clamp_utf8_csv_field_for_suffix(b"a,bcdef", 8, 3).unwrap();
/// assert_eq!(res.text(), "a,b");
/// assert_eq!(res.encoded_len(), 5);
/// assert!(res.needs_quoting());
/// assert!(res.was_truncated());
/// ```
pub fn clamp_utf8_csv_field_for_suffix(
    input: &[u8],
    max_encoded_bytes: usize,
    suffix_bytes: usize,
) -> Result<CsvClampResult<'_>, Utf8Error> {
    // Every raw UTF-8 byte encodes to at least 1 byte (2 bytes for doubled `"`,
    // plus 2 surrounding quote bytes when quoted), so `encoded_len >= raw_len`
    // always holds. Clamping the raw slice to `max_encoded_bytes` validates the
    // full slice via Strfence's SIMD tail validator while borrowing every byte
    // that could possibly fit.
    let validated = crate::clamp_utf8(input, max_encoded_bytes)?;
    let prefix = validated.text();
    if validated.was_truncated() {
        // The input already exceeds `max_encoded_bytes` even unquoted, so
        // truncation is guaranteed and we clamp strictly to the suffix budget.
        let suffix_budget = max_encoded_bytes.saturating_sub(suffix_bytes);
        let plan = clamp_str_csv_field(prefix, suffix_budget);
        Ok(CsvClampResult {
            raw_prefix: plan.text(),
            encoded_len: plan.encoded_len(),
            needs_quoting: plan.needs_quoting(),
            original_len: input.len(),
        })
    } else {
        Ok(clamp_str_csv_field_for_suffix(
            prefix,
            max_encoded_bytes,
            suffix_bytes,
        ))
    }
}

/// Writes the RFC 4180 CSV field representation of `input` directly into
/// `writer` without allocating, batching contiguous plain runs into single
/// [`core::fmt::Write::write_str`] calls.
///
/// Wraps `input` in `"..."` and doubles internal `"` bytes to `""` when
/// [`needs_csv_quoting(input)`](needs_csv_quoting) is `true`; otherwise emits
/// `input` verbatim. Empty input issues zero writes. The total bytes written
/// equal [`csv_field_len(input)`](csv_field_len).
///
/// # Errors
///
/// Propagates any [`core::fmt::Error`] returned by `writer`.
///
/// # Examples
///
/// ```
/// use strfence::csv::write_csv_field;
///
/// let mut plain = String::new();
/// write_csv_field(&mut plain, "café").unwrap();
/// assert_eq!(plain, "café");
///
/// let mut quoted = String::new();
/// write_csv_field(&mut quoted, "say \"hi\", world").unwrap();
/// assert_eq!(quoted, "\"say \"\"hi\"\", world\"");
/// ```
pub fn write_csv_field<W: fmt::Write>(writer: &mut W, input: &str) -> fmt::Result {
    let bytes = input.as_bytes();
    let Some(first_trigger) = bytes.iter().position(|&b| is_csv_quote_trigger(b)) else {
        if !input.is_empty() {
            writer.write_str(input)?;
        }
        return Ok(());
    };

    writer.write_str("\"")?;
    let mut plain_start = 0_usize;

    for (offset, &b) in bytes[first_trigger..].iter().enumerate() {
        if b != b'"' {
            continue;
        }
        let i = first_trigger + offset;
        if i > plain_start {
            writer.write_str(&input[plain_start..i])?;
        }
        writer.write_str("\"\"")?;
        plain_start = i + 1;
    }

    if plain_start < bytes.len() {
        writer.write_str(&input[plain_start..])?;
    }
    writer.write_str("\"")
}

/// Writes the longest RFC 4180 CSV field prefix of `input` that fits within
/// `dst` without allocating.
///
/// All bytes written to `dst[..result.written_bytes()]` are valid UTF-8 and a
/// complete RFC 4180 CSV field without split Unicode scalar values, unclosed
/// quotes, or unpaired internal quotes. Bytes in `dst[result.written_bytes()..]`
/// are left untouched.
///
/// # Examples
///
/// ```
/// use strfence::csv::write_csv_field_into;
///
/// let mut buf = [0_u8; 5];
/// let res = write_csv_field_into(&mut buf, "a\"b");
/// // 'a' (1 B) + '"' (doubled `""` + surrounding quotes = 5 B total).
/// assert_eq!(&buf[..res.written_bytes()], b"\"a\"\"\"");
/// assert_eq!(res.raw_prefix_len(), 2);
/// assert!(res.quoted());
/// assert!(res.was_truncated());
/// ```
#[must_use]
pub fn write_csv_field_into(dst: &mut [u8], input: &str) -> CsvWriteResult {
    let plan = clamp_str_csv_field(input, dst.len());
    let src = plan.text().as_bytes();
    let quoted = plan.needs_quoting();

    if !quoted {
        dst[..src.len()].copy_from_slice(src);
        return CsvWriteResult {
            written_bytes: src.len(),
            raw_prefix_len: src.len(),
            original_len: input.len(),
            quoted: false,
        };
    }

    let mut out_pos = 0_usize;
    dst[out_pos] = b'"';
    out_pos += 1;

    let mut plain_start = 0_usize;
    for (i, &b) in src.iter().enumerate() {
        if b != b'"' {
            continue;
        }
        if i > plain_start {
            let run = &src[plain_start..i];
            dst[out_pos..out_pos + run.len()].copy_from_slice(run);
            out_pos += run.len();
        }
        dst[out_pos..out_pos + 2].copy_from_slice(b"\"\"");
        out_pos += 2;
        plain_start = i + 1;
    }

    if plain_start < src.len() {
        let run = &src[plain_start..];
        dst[out_pos..out_pos + run.len()].copy_from_slice(run);
        out_pos += run.len();
    }

    dst[out_pos] = b'"';
    out_pos += 1;

    CsvWriteResult {
        written_bytes: out_pos,
        raw_prefix_len: src.len(),
        original_len: input.len(),
        quoted: true,
    }
}

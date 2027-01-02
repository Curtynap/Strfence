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

use crate::encode::{self, BLOCK, Format, Units};

/// The contents of a quoted field.
pub(crate) struct Quoted;

static UNITS: Units = Units::PLAIN.escape(b'"', b"\"\"");
static LENS: [u8; 256] = UNITS.lens();

impl Format for Quoted {
    const UNITS: &'static Units = &UNITS;
    const LENS: &'static [u8; 256] = &LENS;

    #[inline]
    fn extra(byte: u8) -> u8 {
        u8::from(byte == b'"')
    }

    #[inline]
    fn write_escape(writer: &mut impl fmt::Write, _: u8) -> fmt::Result {
        writer.write_str("\"\"")
    }
}

/// Set in the output length of a byte that needs quotes around the field. The output of a block is
/// shorter than this.
const TRIGGER: usize = 1 << 7;

/// The output length of each byte inside the quotes, with [`TRIGGER`] if it needs them.
static TRIGGER_LENS: [u8; 256] = {
    let mut lens = LENS;
    lens[b',' as usize] |= 1 << 7;
    lens[b'"' as usize] |= 1 << 7;
    lens[b'\r' as usize] |= 1 << 7;
    lens[b'\n' as usize] |= 1 << 7;
    lens
};

/// Returns 1 if `byte` needs quotes around the field, and 0 otherwise.
#[inline]
fn is_trigger(byte: u8) -> u8 {
    u8::from(byte == b',')
        | u8::from(byte == b'"')
        | u8::from(byte == b'\r')
        | u8::from(byte == b'\n')
}

/// Returns the sum of [`TRIGGER_LENS`] over `block`, but [`TRIGGER`] only once.
#[inline]
fn block_len(block: &[u8; BLOCK]) -> usize {
    // One loop for both. Compilers do much worse with two.
    let (mut extra, mut triggers) = (0_u8, 0_u8);
    for &byte in block {
        extra += Quoted::extra(byte);
        triggers |= is_trigger(byte);
    }
    BLOCK + usize::from(extra) + usize::from(triggers) * TRIGGER
}

/// Shortens a field as [`encode::back_off`] does. `step` is where the step with the first byte that
/// needs quotes around the field starts, if there is one. Returns whether the rest needs them too.
fn back_off(
    input: &str,
    end: usize,
    len: usize,
    limit: usize,
    step: Option<usize>,
) -> (&str, usize, bool) {
    let (kept, len) = encode::back_off::<Quoted>(input, end, len, limit);
    let Some(step) = step else {
        return (kept, len, false);
    };
    let bytes = input.as_bytes()[step..end].iter();
    let plain = step + bytes.take_while(|&&byte| is_trigger(byte) == 0).count();
    if kept.len() > plain {
        return (kept, len, true);
    }
    // No byte that needs the quotes fits. What is before the first one goes without them.
    let (kept, len) = encode::back_off::<Quoted>(input, plain, plain, limit);
    (kept, len, false)
}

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
    // The lengths do not matter here.
    let block_trigger = |block: &[u8; BLOCK]| {
        let found = block
            .iter()
            .fold(0, |found, &byte| found | is_trigger(byte));
        usize::from(found) * TRIGGER
    };
    let plain = encode::scan(input.as_bytes(), &TRIGGER_LENS, block_trigger, |len| {
        len < TRIGGER
    });
    plain < input.len()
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
    let (mut total, mut around) = (0_usize, 0);
    encode::scan(input.as_bytes(), &TRIGGER_LENS, block_len, |len| {
        total = total.saturating_add(len % TRIGGER);
        around = if len < TRIGGER { around } else { 2 };
        true
    });
    total.saturating_add(around)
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
    let (part, max) = encode::window(input, max_encoded_bytes, suffix_bytes);
    // The first byte that needs the quotes around the field pays for them. Every byte before it
    // takes one, so its step starts at `max - room`.
    let (mut room, mut around, mut step) = (max, 2, None);
    let end = encode::scan(part.as_bytes(), &TRIGGER_LENS, block_len, |len| {
        let due = if len < TRIGGER { 0 } else { around };
        let len = len % TRIGGER + due;
        let fits = len <= room;
        if fits {
            if due > 0 {
                step = Some(max - room);
            }
            room -= len;
            around -= due;
        }
        fits
    });
    let (raw_prefix, encoded_len, needs_quoting) = if end == input.len() {
        (input, max - room, step.is_some())
    } else {
        let limit = max_encoded_bytes.saturating_sub(suffix_bytes);
        back_off(input, end, max - room, limit, step)
    };
    CsvClampResult {
        raw_prefix,
        encoded_len,
        needs_quoting,
        original_len: input.len(),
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
    if !needs_csv_quoting(input) {
        return if input.is_empty() {
            Ok(())
        } else {
            writer.write_str(input)
        };
    }
    writer.write_str("\"")?;
    encode::write::<Quoted>(writer, input)?;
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
    let out = &mut dst[..plan.encoded_len];
    if plan.needs_quoting {
        let last = out.len() - 1;
        out[0] = b'"';
        encode::fill::<Quoted>(&mut out[1..last], plan.raw_prefix);
        out[last] = b'"';
    } else {
        out.copy_from_slice(plan.raw_prefix.as_bytes());
    }
    CsvWriteResult {
        written_bytes: plan.encoded_len,
        raw_prefix_len: plan.raw_prefix.len(),
        original_len: input.len(),
        quoted: plan.needs_quoting,
    }
}

//! XML/HTML text and attribute escaped byte-budget clamping and zero-allocation escaping.
//!
//! Escaping XML/HTML markup characters (`&`, `<`, `>`, `"`, `'`) expands input
//! by up to 6x (`"` -> `&quot;`), which can push a clamped raw UTF-8 string past
//! a fixed wire, template, or diagnostic byte budget. This `#![no_std]`,
//! `#![forbid(unsafe_code)]`, zero-allocation module finds the exact tightest
//! Unicode scalar prefix whose XML/HTML-escaped representation fits within
//! `max_escaped_bytes` in a single `O(max_escaped_bytes)` pass, and writes the
//! escaped bytes directly to a [`core::fmt::Write`] sink or fixed byte slice.
//!
//! # Escaping Policy
//!
//! Compatible with both XML 1.0 text/attribute content and HTML4/HTML5:
//!
//! - `&` -> `&amp;` (5 bytes)
//! - `<` -> `&lt;` (4 bytes)
//! - `>` -> `&gt;` (4 bytes)
//! - `"` -> `&quot;` (6 bytes)
//! - `'` -> `&#39;` (5 bytes; uses numeric reference for HTML4 compatibility)
//!
//! All other valid Unicode scalar values pass through verbatim (1..=4 UTF-8
//! bytes). This module focuses on XML/HTML special-character escaping and does
//! not strip or reject XML 1.0 disallowed C0 control characters; callers that
//! also need to detect or filter control or bidirectional characters can pair
//! this module with [`crate::hygiene`].
//!
//! An ampersand expands to five bytes (`&amp;`). If the remaining budget cannot
//! hold the full entity reference, the entire character is omitted rather than
//! half-emitting an entity:
//!
//! ```
//! use strfence::xml::clamp_str_xml_escaped;
//!
//! let clamped = clamp_str_xml_escaped("a&b", 5);
//! assert_eq!(clamped.text(), "a");
//! assert_eq!(clamped.escaped_len(), 1);
//! assert!(clamped.was_truncated());
//! ```
//!
//! # Logging
//!
//! [`core::fmt::Debug`] for [`XmlClampResult`] reports metadata (byte counts)
//! without printing borrowed input text. Use [`XmlClampResult::text`],
//! [`core::fmt::Display`], [`write_xml_escaped`], or [`write_xml_escaped_into`]
//! only when the retained text is appropriate for the destination.

use core::fmt;
use core::str::Utf8Error;

use crate::encode::{self, Format, Units};

/// XML/HTML text and attribute values.
pub(crate) struct Xml;

static UNITS: Units = Units::PLAIN
    .escape(b'&', b"&amp;")
    .escape(b'<', b"&lt;")
    .escape(b'>', b"&gt;")
    .escape(b'"', b"&quot;")
    .escape(b'\'', b"&#39;");
static LENS: [u8; 256] = UNITS.lens();

impl Format for Xml {
    const UNITS: &'static Units = &UNITS;
    const LENS: &'static [u8; 256] = &LENS;

    #[inline]
    fn extra(byte: u8) -> u8 {
        u8::from(byte == b'"') * 5
            + u8::from(byte == b'&' || byte == b'\'') * 4
            + u8::from(byte == b'<' || byte == b'>') * 3
    }

    #[inline]
    fn write_escape(writer: &mut impl fmt::Write, byte: u8) -> fmt::Result {
        match byte {
            b'&' => writer.write_str("&amp;"),
            b'<' => writer.write_str("&lt;"),
            b'>' => writer.write_str("&gt;"),
            b'"' => writer.write_str("&quot;"),
            _ => writer.write_str("&#39;"),
        }
    }
}

/// The result of clamping a UTF-8 string against an XML/HTML-escaped byte cap.
///
/// The result borrows the input and cannot outlive the slice it references.
/// [`core::fmt::Display`] formats [`Self::text`] (the unescaped raw prefix);
/// use [`write_xml_escaped`] or [`write_xml_escaped_into`] to emit escaped
/// XML/HTML output.
///
/// ```compile_fail
/// use strfence::xml::clamp_utf8_xml_escaped;
///
/// let result = {
///     let bytes = Vec::from(b"a&b");
///     clamp_utf8_xml_escaped(&bytes, 6).unwrap()
/// };
/// assert_eq!(result.text(), "a&");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct XmlClampResult<'a> {
    raw_prefix: &'a str,
    escaped_len: usize,
    original_len: usize,
}

impl fmt::Debug for XmlClampResult<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XmlClampResult")
            .field("raw_prefix_len", &self.raw_prefix.len())
            .field("escaped_len", &self.escaped_len)
            .field("original_len", &self.original_len)
            .finish_non_exhaustive()
    }
}

impl<'a> XmlClampResult<'a> {
    /// Returns the unescaped UTF-8 prefix whose XML/HTML-escaped form fits within the cap.
    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.raw_prefix
    }

    /// Returns the exact UTF-8 byte length of [`Self::text`] after XML/HTML escaping.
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

impl AsRef<str> for XmlClampResult<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.raw_prefix
    }
}

impl AsRef<[u8]> for XmlClampResult<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.raw_prefix.as_bytes()
    }
}

impl fmt::Display for XmlClampResult<'_> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.raw_prefix)
    }
}

/// The result of writing an XML/HTML-escaped prefix into a fixed byte slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct XmlWriteResult {
    written_bytes: usize,
    raw_prefix_len: usize,
    original_len: usize,
}

impl XmlWriteResult {
    /// Returns the number of XML/HTML-escaped UTF-8 bytes written into the destination slice.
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

/// Returns the exact byte length of `input` after XML/HTML escaping,
/// saturating at `usize::MAX`.
///
/// Escapes `&` (`&amp;`, 5 bytes), `<` (`&lt;`, 4 bytes), `>` (`&gt;`, 4
/// bytes), `"` (`&quot;`, 6 bytes), and `'` (`&#39;`, 5 bytes), leaving all
/// other valid UTF-8 scalars verbatim.
///
/// # Examples
///
/// ```
/// use strfence::xml::xml_escaped_len;
///
/// assert_eq!(xml_escaped_len("café"), 5);
/// assert_eq!(xml_escaped_len("&<>\"'"), 24);
/// assert_eq!(xml_escaped_len("<a & \"b\" 'c'>"), 41);
/// ```
#[must_use]
pub fn xml_escaped_len(input: &str) -> usize {
    encode::encoded_len::<Xml>(input)
}

/// Returns the longest UTF-8 prefix of `input` whose XML/HTML-escaped
/// representation fits within `max_escaped_bytes`.
///
/// Runs in a single `O(max_escaped_bytes)` pass without allocating or copying,
/// and never splits a UTF-8 scalar value or an XML/HTML entity reference.
///
/// # Examples
///
/// ```
/// use strfence::xml::{clamp_str_xml_escaped, write_xml_escaped};
///
/// let clamped = clamp_str_xml_escaped("a\"b", 6);
/// // 'a' (1 B) fits; '"' needs 6 B (`&quot;`, total 7 > 6), so only "a" is retained.
/// assert_eq!(clamped.text(), "a");
/// assert_eq!(clamped.escaped_len(), 1);
/// assert!(clamped.was_truncated());
///
/// let mut out = String::new();
/// write_xml_escaped(&mut out, clamped.text()).unwrap();
/// assert_eq!(out, "a");
/// assert_eq!(out.len(), clamped.escaped_len());
/// ```
#[must_use]
#[inline]
pub fn clamp_str_xml_escaped(input: &str, max_escaped_bytes: usize) -> XmlClampResult<'_> {
    clamp_str_xml_escaped_for_suffix(input, max_escaped_bytes, 0)
}

/// Returns a UTF-8 prefix of `input` fitting within `max_escaped_bytes` after
/// XML/HTML escaping, reserving `suffix_escaped_bytes` only when truncation is
/// required.
///
/// Runs in a single `O(max_escaped_bytes)` pass without scanning past the budget
/// or allocating.
///
/// - When `xml_escaped_len(input) <= max_escaped_bytes`, returns all of `input`
///   with [`XmlClampResult::was_truncated`] equal to `false` so the caller omits
///   the suffix.
/// - When `xml_escaped_len(input) > max_escaped_bytes`, returns the longest
///   scalar-boundary prefix fitting within
///   `max_escaped_bytes.saturating_sub(suffix_escaped_bytes)` with
///   [`XmlClampResult::was_truncated`] equal to `true`.
///
/// If `suffix_escaped_bytes > max_escaped_bytes` and truncation occurs, the
/// retained prefix is empty (`""`) without panicking; callers enforcing a hard
/// total ceiling should ensure `suffix_escaped_bytes <= max_escaped_bytes` or
/// fall back when the suffix alone cannot fit.
///
/// # Examples
///
/// ```
/// use strfence::xml::clamp_str_xml_escaped_for_suffix;
///
/// // "a<b" escapes to `a&lt;b` (6 bytes), so it fits cap 6 without truncation.
/// let fit = clamp_str_xml_escaped_for_suffix("a<b", 6, 3);
/// assert_eq!(fit.text(), "a<b");
/// assert_eq!(fit.escaped_len(), 6);
/// assert!(!fit.was_truncated());
///
/// // "a<bc" escapes to 7 bytes (> 6), so 3 bytes are reserved for the suffix,
/// // leaving a 3-byte escaped budget (only "a" fits because `&lt;` needs 4 B).
/// let cut = clamp_str_xml_escaped_for_suffix("a<bc", 6, 3);
/// assert_eq!(cut.text(), "a");
/// assert_eq!(cut.escaped_len(), 1);
/// assert!(cut.was_truncated());
/// assert!(cut.escaped_len() + 3 <= 6);
///
/// // Does not panic when `suffix_escaped_bytes > max_escaped_bytes`.
/// let tiny = clamp_str_xml_escaped_for_suffix("a&b", 3, 10);
/// assert_eq!(tiny.text(), "");
/// assert_eq!(tiny.escaped_len(), 0);
/// assert!(tiny.was_truncated());
/// ```
#[must_use]
pub fn clamp_str_xml_escaped_for_suffix(
    input: &str,
    max_escaped_bytes: usize,
    suffix_escaped_bytes: usize,
) -> XmlClampResult<'_> {
    let (raw_prefix, escaped_len) =
        encode::clamp::<Xml>(input, max_escaped_bytes, suffix_escaped_bytes);
    XmlClampResult {
        raw_prefix,
        escaped_len,
        original_len: input.len(),
    }
}

/// Validates `input` as full-slice strict UTF-8 and clamps by XML/HTML-escaped
/// byte budget.
///
/// Validates the entire slice via Strfence's SIMD tail validator before
/// returning.
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice,
/// matching [`core::str::from_utf8`], even when malformed bytes appear beyond
/// `max_escaped_bytes` or `max_escaped_bytes` is zero.
///
/// # Examples
///
/// ```
/// use strfence::xml::clamp_utf8_xml_escaped;
///
/// let ok = clamp_utf8_xml_escaped(b"a<b", 5).unwrap();
/// assert_eq!(ok.text(), "a<");
/// assert_eq!(ok.escaped_len(), 5);
/// assert!(ok.was_truncated());
///
/// let err = clamp_utf8_xml_escaped(b"a&b\xff", 1).unwrap_err();
/// assert_eq!(err.valid_up_to(), 3);
/// assert_eq!(err.error_len(), Some(1));
/// ```
#[inline]
pub fn clamp_utf8_xml_escaped(
    input: &[u8],
    max_escaped_bytes: usize,
) -> Result<XmlClampResult<'_>, Utf8Error> {
    clamp_utf8_xml_escaped_for_suffix(input, max_escaped_bytes, 0)
}

/// Validates `input` as full-slice strict UTF-8 and clamps by XML/HTML-escaped
/// byte budget, reserving `suffix_escaped_bytes` only when truncation occurs.
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice,
/// matching [`core::str::from_utf8`], even when malformed bytes appear beyond
/// `max_escaped_bytes` or `max_escaped_bytes` is zero.
///
/// # Examples
///
/// ```
/// use strfence::xml::clamp_utf8_xml_escaped_for_suffix;
///
/// let res = clamp_utf8_xml_escaped_for_suffix(b"a&bc", 6, 3).unwrap();
/// assert_eq!(res.text(), "a");
/// assert_eq!(res.escaped_len(), 1);
/// assert!(res.was_truncated());
/// ```
pub fn clamp_utf8_xml_escaped_for_suffix(
    input: &[u8],
    max_escaped_bytes: usize,
    suffix_escaped_bytes: usize,
) -> Result<XmlClampResult<'_>, Utf8Error> {
    // Every valid UTF-8 byte produces at least 1 escaped byte (multi-byte
    // scalars are 1:1; ASCII bytes expand to 1..=6 bytes), so clamping the raw
    // slice to `max_escaped_bytes` validates the full slice via Strfence's SIMD
    // tail validator while borrowing every byte that could possibly fit.
    let validated = crate::clamp_utf8(input, max_escaped_bytes)?;
    let prefix = validated.text();
    if validated.was_truncated() {
        // The input already exceeds `max_escaped_bytes` even unescaped, so
        // truncation is guaranteed and we clamp strictly to the suffix budget.
        let suffix_budget = max_escaped_bytes.saturating_sub(suffix_escaped_bytes);
        let plan = clamp_str_xml_escaped(prefix, suffix_budget);
        Ok(XmlClampResult {
            raw_prefix: plan.text(),
            escaped_len: plan.escaped_len(),
            original_len: input.len(),
        })
    } else {
        Ok(clamp_str_xml_escaped_for_suffix(
            prefix,
            max_escaped_bytes,
            suffix_escaped_bytes,
        ))
    }
}

/// Writes the XML/HTML-escaped form of `input` directly into `writer` without
/// allocating, batching contiguous plain runs into single `write_str` calls.
///
/// The number of bytes written equals [`xml_escaped_len(input)`](xml_escaped_len).
///
/// # Errors
///
/// Propagates any [`core::fmt::Error`] returned by `writer`.
///
/// # Examples
///
/// ```
/// use strfence::xml::write_xml_escaped;
///
/// let mut out = String::new();
/// write_xml_escaped(&mut out, "<tag attr=\"a&'b'\">").unwrap();
/// assert_eq!(out, "&lt;tag attr=&quot;a&amp;&#39;b&#39;&quot;&gt;");
/// ```
pub fn write_xml_escaped<W: fmt::Write>(writer: &mut W, input: &str) -> fmt::Result {
    encode::write::<Xml>(writer, input)
}

/// Writes the longest XML/HTML-escaped UTF-8 prefix of `input` that fits within
/// `dst` without allocating.
///
/// All bytes written to `dst[..result.written_bytes()]` are valid UTF-8 and
/// valid XML/HTML-escaped text without half-emitted entity references or split
/// Unicode scalar values. Bytes in `dst[result.written_bytes()..]` are left
/// untouched.
///
/// # Examples
///
/// ```
/// use strfence::xml::write_xml_escaped_into;
///
/// let mut buf = [0_u8; 8];
/// let res = write_xml_escaped_into(&mut buf, "a&🦀");
/// // 'a' (1 B) + `&amp;` (5 B) = 6 B; '🦀' needs 4 B (total 10 > 8).
/// assert_eq!(&buf[..res.written_bytes()], b"a&amp;");
/// assert_eq!(res.raw_prefix_len(), 2);
/// assert!(res.was_truncated());
/// ```
#[must_use]
pub fn write_xml_escaped_into(dst: &mut [u8], input: &str) -> XmlWriteResult {
    let (prefix, len) = encode::clamp::<Xml>(input, dst.len(), 0);
    encode::fill::<Xml>(&mut dst[..len], prefix);
    XmlWriteResult {
        written_bytes: len,
        raw_prefix_len: prefix.len(),
        original_len: input.len(),
    }
}

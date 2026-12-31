//! RFC 3986 percent-encoding byte-budget clamping and zero-allocation encoding.
//!
//! Percent-encoding expands every byte outside the RFC 3986 §2.3 unreserved set
//! (`A-Z`, `a-z`, `0-9`, `-`, `.`, `_`, `~`) to a 3-byte uppercase `%XX` triplet
//! (RFC 3986 §2.1 / §6.2.2.1). A multi-byte UTF-8 scalar of width `k` (`2..=4`)
//! expands to `3 * k` encoded bytes (`6`, `9`, or `12`). Clamping raw UTF-8
//! before encoding can exceed URL query, path, header, or wire byte caps by up
//! to 3x, while slicing already-encoded bytes can cut through a `%XX` triplet
//! or split a multi-byte UTF-8 scalar.
//!
//! This `#![no_std]`, `#![forbid(unsafe_code)]`, zero-allocation module finds
//! the exact tightest Unicode scalar prefix whose RFC 3986 percent-encoded
//! representation fits within `max_encoded_bytes` in a single
//! `O(max_encoded_bytes)` pass, and writes the encoded bytes directly to a
//! [`core::fmt::Write`] sink or fixed byte slice.
//!
//! A 2-byte UTF-8 scalar like `'é'` (`%C3%A9`) needs 6 encoded bytes, so a
//! 6-byte budget after `'a'` leaves out the entire scalar rather than splitting
//! it:
//!
//! ```
//! use strfence::url::{clamp_str_percent_encoded, write_percent_encoded};
//!
//! let clamped = clamp_str_percent_encoded("aé", 6);
//! assert_eq!(clamped.text(), "a");
//! assert_eq!(clamped.encoded_len(), 1);
//! assert!(clamped.was_truncated());
//!
//! let mut out = String::new();
//! write_percent_encoded(&mut out, clamped.text()).unwrap();
//! assert_eq!(out, "a");
//! assert_eq!(out.len(), clamped.encoded_len());
//! ```
//!
//! # Logging
//!
//! [`core::fmt::Debug`] for [`UrlClampResult`] formats metadata byte counts
//! without printing borrowed input text. Use [`UrlClampResult::text`] or
//! [`core::fmt::Display`] only when the retained text is appropriate for the
//! destination.

use core::fmt;
use core::str::Utf8Error;

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

/// The result of clamping a UTF-8 string against an RFC 3986 percent-encoded
/// byte cap.
///
/// The result borrows the input and cannot outlive the slice it references.
///
/// ```compile_fail
/// use strfence::url::clamp_utf8_percent_encoded;
///
/// let result = {
///     let bytes = Vec::from(b"diagnostic");
///     clamp_utf8_percent_encoded(&bytes, 4).unwrap()
/// };
/// assert_eq!(result.text(), "diag");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct UrlClampResult<'a> {
    raw_prefix: &'a str,
    encoded_len: usize,
    original_len: usize,
}

impl fmt::Debug for UrlClampResult<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UrlClampResult")
            .field("raw_prefix_len", &self.raw_prefix.len())
            .field("encoded_len", &self.encoded_len)
            .field("original_len", &self.original_len)
            .finish_non_exhaustive()
    }
}

impl<'a> UrlClampResult<'a> {
    /// Returns the unencoded UTF-8 prefix whose RFC 3986 percent-encoded form
    /// fits within the cap.
    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.raw_prefix
    }

    /// Returns the exact ASCII byte length of [`Self::text`] after RFC 3986
    /// percent-encoding.
    #[must_use]
    pub const fn encoded_len(&self) -> usize {
        self.encoded_len
    }

    /// Returns the original unencoded input length in UTF-8 bytes.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether clamping removed any original input bytes.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.raw_prefix.len() < self.original_len
    }

    /// Returns the number of original unencoded input bytes omitted from
    /// [`Self::text`].
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len - self.raw_prefix.len()
    }
}

impl AsRef<str> for UrlClampResult<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.raw_prefix
    }
}

impl AsRef<[u8]> for UrlClampResult<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.raw_prefix.as_bytes()
    }
}

impl fmt::Display for UrlClampResult<'_> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.raw_prefix)
    }
}

/// The result of writing an RFC 3986 percent-encoded prefix into a fixed byte
/// slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UrlWriteResult {
    written_bytes: usize,
    raw_prefix_len: usize,
    original_len: usize,
}

impl UrlWriteResult {
    /// Returns the number of percent-encoded ASCII bytes written into the
    /// destination slice.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    /// Returns the byte length of the unencoded UTF-8 prefix represented by the
    /// written bytes.
    #[must_use]
    pub const fn raw_prefix_len(&self) -> usize {
        self.raw_prefix_len
    }

    /// Returns the original unencoded input length in UTF-8 bytes.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether clamping removed any original input bytes.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.raw_prefix_len < self.original_len
    }

    /// Returns the number of original unencoded input bytes omitted.
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len - self.raw_prefix_len
    }
}

/// Returns whether `byte` is an RFC 3986 §2.3 unreserved character:
/// `ALPHA / DIGIT / "-" / "." / "_" / "~"`.
#[inline]
const fn is_unreserved(byte: u8) -> bool {
    matches!(
        byte,
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~'
    )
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
const fn percent_encode_byte(byte: u8) -> [u8; 3] {
    [
        b'%',
        HEX_UPPER[(byte >> 4) as usize],
        HEX_UPPER[(byte & 0x0F) as usize],
    ]
}

/// Returns the exact byte length of `input` after RFC 3986 percent-encoding,
/// saturating at `usize::MAX`.
///
/// Unreserved bytes (`A-Z`, `a-z`, `0-9`, `-`, `.`, `_`, `~`) take 1 byte; all
/// other bytes (including every byte of multi-byte UTF-8 scalars) take 3 bytes
/// (`%XX`).
///
/// # Examples
///
/// ```
/// use strfence::url::percent_encoded_len;
///
/// assert_eq!(percent_encoded_len("hello-world_1.2~"), 16);
/// assert_eq!(percent_encoded_len("a b"), 5);
/// assert_eq!(percent_encoded_len("é"), 6);
/// assert_eq!(percent_encoded_len("€"), 9);
/// assert_eq!(percent_encoded_len("🦀"), 12);
/// ```
#[must_use]
pub fn percent_encoded_len(input: &str) -> usize {
    let bytes = input.as_bytes();
    let mut total = 0_usize;
    let chunks = bytes.chunks_exact(64);
    let remainder = chunks.remainder();

    for chunk in chunks {
        let mut chunk_len = 0_u8;
        for &b in chunk {
            chunk_len += if is_unreserved(b) { 1 } else { 3 };
        }
        total = total.saturating_add(usize::from(chunk_len));
    }

    let mut rem_len = 0_u8;
    for &b in remainder {
        rem_len += if is_unreserved(b) { 1 } else { 3 };
    }
    total.saturating_add(usize::from(rem_len))
}

/// Returns the longest UTF-8 prefix of `input` whose RFC 3986 percent-encoded
/// representation fits within `max_encoded_bytes`.
///
/// Never splits a UTF-8 scalar or a `%XX` triplet. Runs in a single
/// `O(max_encoded_bytes)` pass without scanning the discarded tail or
/// allocating.
///
/// # Examples
///
/// ```
/// use strfence::url::clamp_str_percent_encoded;
///
/// // "a" (1 B) + "🦀" (12 B) = 13 B; a 12-byte cap retains only "a".
/// let clamped = clamp_str_percent_encoded("a🦀", 12);
/// assert_eq!(clamped.text(), "a");
/// assert_eq!(clamped.encoded_len(), 1);
/// assert_eq!(clamped.original_len(), 5);
/// assert_eq!(clamped.dropped_bytes(), 4);
/// assert!(clamped.was_truncated());
/// ```
#[must_use]
#[inline]
pub fn clamp_str_percent_encoded(input: &str, max_encoded_bytes: usize) -> UrlClampResult<'_> {
    clamp_str_percent_encoded_for_suffix(input, max_encoded_bytes, 0)
}

/// Returns a UTF-8 prefix of `input` fitting within `max_encoded_bytes` after
/// RFC 3986 percent-encoding, reserving `suffix_encoded_bytes` only when
/// truncation is required.
///
/// Runs in a single `O(max_encoded_bytes)` pass without scanning past the
/// budget or allocating.
///
/// - When [`percent_encoded_len(input)`](percent_encoded_len) `<= max_encoded_bytes`,
///   returns all of `input` with [`UrlClampResult::was_truncated`] equal to
///   `false` so the caller omits the suffix.
/// - When `input` exceeds `max_encoded_bytes` after percent-encoding, returns
///   the longest scalar-boundary prefix fitting within
///   `max_encoded_bytes.saturating_sub(suffix_encoded_bytes)` with
///   [`UrlClampResult::was_truncated`] equal to `true`.
///
/// If `suffix_encoded_bytes > max_encoded_bytes` and truncation occurs, the
/// retained prefix is empty (`""`) without panicking; callers enforcing a hard
/// total ceiling should ensure `suffix_encoded_bytes <= max_encoded_bytes` or
/// fall back when the suffix alone cannot fit.
///
/// # Examples
///
/// ```
/// use strfence::url::clamp_str_percent_encoded_for_suffix;
///
/// // "a b" encodes to "a%20b" (5 bytes), fitting cap 5 without truncation.
/// let fit = clamp_str_percent_encoded_for_suffix("a b", 5, 3);
/// assert_eq!(fit.text(), "a b");
/// assert_eq!(fit.encoded_len(), 5);
/// assert!(!fit.was_truncated());
///
/// // "a bc" encodes to 6 bytes (> 5), reserving 3 bytes for a suffix
/// // (2 bytes left for prefix): "a" (1 B) fits, while " " needs 3 B.
/// let cut = clamp_str_percent_encoded_for_suffix("a bc", 5, 3);
/// assert_eq!(cut.text(), "a");
/// assert_eq!(cut.encoded_len(), 1);
/// assert!(cut.was_truncated());
/// assert!(cut.encoded_len() + 3 <= 5);
///
/// // Does not panic when `suffix_encoded_bytes > max_encoded_bytes`.
/// let tiny = clamp_str_percent_encoded_for_suffix("hello", 2, 5);
/// assert_eq!(tiny.text(), "");
/// assert_eq!(tiny.encoded_len(), 0);
/// assert!(tiny.was_truncated());
/// ```
#[must_use]
pub fn clamp_str_percent_encoded_for_suffix(
    input: &str,
    max_encoded_bytes: usize,
    suffix_encoded_bytes: usize,
) -> UrlClampResult<'_> {
    let bytes = input.as_bytes();
    let suffix_budget = max_encoded_bytes.saturating_sub(suffix_encoded_bytes);
    let mut i = 0_usize;
    let mut enc_len = 0_usize;
    let mut suffix_raw_end = 0_usize;
    let mut suffix_enc_len = 0_usize;

    while i < bytes.len() {
        let b = bytes[i];
        let (raw_cost, enc_cost) = if b < 0x80 {
            (1, if is_unreserved(b) { 1 } else { 3 })
        } else {
            let len = utf8_scalar_len(b);
            (len, len * 3)
        };
        let Some(next_enc) = enc_len.checked_add(enc_cost) else {
            return UrlClampResult {
                raw_prefix: &input[..suffix_raw_end],
                encoded_len: suffix_enc_len,
                original_len: bytes.len(),
            };
        };
        if next_enc > max_encoded_bytes {
            return UrlClampResult {
                raw_prefix: &input[..suffix_raw_end],
                encoded_len: suffix_enc_len,
                original_len: bytes.len(),
            };
        }
        i += raw_cost;
        enc_len = next_enc;
        if enc_len <= suffix_budget {
            suffix_raw_end = i;
            suffix_enc_len = enc_len;
        }
    }

    UrlClampResult {
        raw_prefix: input,
        encoded_len: enc_len,
        original_len: bytes.len(),
    }
}

/// Validates `input` as full-slice strict UTF-8 and clamps by an RFC 3986
/// percent-encoded byte budget.
///
/// Validates the entire slice before returning, reusing Strfence's SIMD tail
/// validator on large inputs.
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
/// use strfence::url::clamp_utf8_percent_encoded;
///
/// let ok = clamp_utf8_percent_encoded("café".as_bytes(), 8).unwrap();
/// assert_eq!(ok.text(), "caf");
/// assert_eq!(ok.encoded_len(), 3);
/// assert!(ok.was_truncated());
///
/// let err = clamp_utf8_percent_encoded(b"okay\xff", 2).unwrap_err();
/// assert_eq!(err.valid_up_to(), 4);
/// assert_eq!(err.error_len(), Some(1));
/// ```
#[inline]
pub fn clamp_utf8_percent_encoded(
    input: &[u8],
    max_encoded_bytes: usize,
) -> Result<UrlClampResult<'_>, Utf8Error> {
    clamp_utf8_percent_encoded_for_suffix(input, max_encoded_bytes, 0)
}

/// Validates `input` as full-slice strict UTF-8 and clamps by an RFC 3986
/// percent-encoded byte budget, reserving `suffix_encoded_bytes` only on
/// truncation.
///
/// Validates the entire slice before returning, reusing Strfence's SIMD tail
/// validator on large inputs.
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
/// use strfence::url::clamp_utf8_percent_encoded_for_suffix;
///
/// let cut = clamp_utf8_percent_encoded_for_suffix("café!".as_bytes(), 9, 3).unwrap();
/// // "café" = 9 B, plus "!" = 12 B > 9 -> reserve 3 B (budget 6 B).
/// // "caf" (3 B) fits; "é" needs 6 B (total 9 > 6), so only "caf" is retained.
/// assert_eq!(cut.text(), "caf");
/// assert_eq!(cut.encoded_len(), 3);
/// assert!(cut.was_truncated());
/// ```
pub fn clamp_utf8_percent_encoded_for_suffix(
    input: &[u8],
    max_encoded_bytes: usize,
    suffix_encoded_bytes: usize,
) -> Result<UrlClampResult<'_>, Utf8Error> {
    // Every raw byte encodes to 1 (unreserved ASCII) or 3 (`%XX`) bytes, so
    // `encoded_len >= raw_len` always holds. Clamping the raw slice to
    // `max_encoded_bytes` validates the full slice via Strfence's SIMD tail
    // validator while borrowing every byte that could possibly fit.
    let validated = crate::clamp_utf8(input, max_encoded_bytes)?;
    let prefix = validated.text();
    if validated.was_truncated() {
        // The input already exceeds `max_encoded_bytes` even unencoded, so
        // truncation is guaranteed and we clamp strictly to
        // `max_encoded_bytes.saturating_sub(suffix_encoded_bytes)`.
        let suffix_budget = max_encoded_bytes.saturating_sub(suffix_encoded_bytes);
        let plan = clamp_str_percent_encoded(prefix, suffix_budget);
        Ok(UrlClampResult {
            raw_prefix: plan.text(),
            encoded_len: plan.encoded_len(),
            original_len: input.len(),
        })
    } else {
        Ok(clamp_str_percent_encoded_for_suffix(
            prefix,
            max_encoded_bytes,
            suffix_encoded_bytes,
        ))
    }
}

/// Writes the RFC 3986 percent-encoded form of `input` directly into `writer`
/// without allocating.
///
/// Contiguous runs of RFC 3986 unreserved bytes are written in batched
/// [`core::fmt::Write::write_str`] calls, and all other bytes are emitted as
/// uppercase `%XX` triplets. The total bytes written equal
/// [`percent_encoded_len(input)`](percent_encoded_len).
///
/// # Errors
///
/// Propagates any [`core::fmt::Error`] returned by `writer`.
///
/// # Examples
///
/// ```
/// use strfence::url::write_percent_encoded;
///
/// let mut out = String::new();
/// write_percent_encoded(&mut out, "café 100%~_-.").unwrap();
/// assert_eq!(out, "caf%C3%A9%20100%25~_-.");
/// ```
pub fn write_percent_encoded<W: fmt::Write>(writer: &mut W, input: &str) -> fmt::Result {
    let bytes = input.as_bytes();
    let mut plain_start = 0_usize;

    for (i, &b) in bytes.iter().enumerate() {
        if is_unreserved(b) {
            continue;
        }
        if i > plain_start {
            writer.write_str(&input[plain_start..i])?;
        }
        let enc = percent_encode_byte(b);
        if let Ok(text) = core::str::from_utf8(&enc) {
            writer.write_str(text)?;
        }
        plain_start = i + 1;
    }

    if plain_start < bytes.len() {
        writer.write_str(&input[plain_start..])?;
    }
    Ok(())
}

/// Writes the longest RFC 3986 percent-encoded UTF-8 prefix of `input` that
/// fits within `dst` without allocating.
///
/// All bytes written to `dst[..result.written_bytes()]` are valid ASCII
/// (therefore valid UTF-8) and valid RFC 3986 percent-encoded output whose
/// decoded form ends on a Unicode scalar value boundary. Bytes in
/// `dst[result.written_bytes()..]` are left untouched.
///
/// # Examples
///
/// ```
/// use strfence::url::write_percent_encoded_into;
///
/// let mut buf = [0_u8; 8];
/// let res = write_percent_encoded_into(&mut buf, "a é");
/// // 'a' (1 B) + "%20" (3 B) = 4 B; 'é' needs 6 B (total 10 > 8).
/// assert_eq!(&buf[..res.written_bytes()], b"a%20");
/// assert_eq!(res.raw_prefix_len(), 2);
/// assert_eq!(res.original_len(), 4);
/// assert_eq!(res.dropped_bytes(), 2);
/// assert!(res.was_truncated());
/// ```
#[must_use]
pub fn write_percent_encoded_into(dst: &mut [u8], input: &str) -> UrlWriteResult {
    let plan = clamp_str_percent_encoded(input, dst.len());
    let src = plan.text().as_bytes();
    let mut out_pos = 0_usize;
    let mut plain_start = 0_usize;

    for (i, &b) in src.iter().enumerate() {
        if is_unreserved(b) {
            continue;
        }
        if i > plain_start {
            let run = &src[plain_start..i];
            dst[out_pos..out_pos + run.len()].copy_from_slice(run);
            out_pos += run.len();
        }
        let enc = percent_encode_byte(b);
        dst[out_pos..out_pos + 3].copy_from_slice(&enc);
        out_pos += 3;
        plain_start = i + 1;
    }

    if plain_start < src.len() {
        let run = &src[plain_start..];
        dst[out_pos..out_pos + run.len()].copy_from_slice(run);
        out_pos += run.len();
    }

    UrlWriteResult {
        written_bytes: out_pos,
        raw_prefix_len: src.len(),
        original_len: input.len(),
    }
}

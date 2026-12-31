//! UTF-16 code-unit budget clamping and measurement for UTF-8 strings and byte slices.
//!
//! APIs that enforce UTF-16 code-unit limits (such as Language Server Protocol
//! offsets, JavaScript/WebIDL/DOM string caps, JVM/Win32/SQL buffers, and
//! cross-language RPC limits) count Unicode Basic Multilingual Plane scalars
//! (`U+0000..=U+FFFF`) as 1 code unit and supplementary scalars
//! (`U+10000..=U+10FFFF`, encoded as 4-byte UTF-8) as 2 code units (a UTF-16
//! surrogate pair).
//!
//! This `#![no_std]`, `#![forbid(unsafe_code)]`, zero-allocation module counts
//! exact UTF-16 code units directly on UTF-8 input and clamps to a UTF-16
//! code-unit budget without ever splitting a UTF-8 scalar or a UTF-16 surrogate
//! pair.
//!
//! A 4-byte emoji takes 2 UTF-16 code units, so a 2-unit cap after `'a'` leaves
//! out the entire emoji rather than splitting its surrogate pair:
//!
//! ```
//! use strfence::utf16::clamp_str_utf16;
//!
//! let clamped = clamp_str_utf16("a🦀b", 2);
//! assert_eq!(clamped.text(), "a");
//! assert_eq!(clamped.utf16_len(), 1);
//! assert!(clamped.was_truncated());
//! ```

use core::fmt;
use core::str::Utf8Error;

/// The result of clamping UTF-8 text against a UTF-16 code-unit budget.
///
/// The result borrows the input and cannot outlive the slice it references.
///
/// ```compile_fail
/// use strfence::utf16::clamp_utf8_utf16;
///
/// let result = {
///     let bytes = Vec::from(b"diagnostic");
///     clamp_utf8_utf16(&bytes, 4).unwrap()
/// };
/// assert_eq!(result.text(), "diag");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Utf16ClampResult<'a> {
    text: &'a str,
    utf16_len: usize,
    original_len: usize,
}

impl fmt::Debug for Utf16ClampResult<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Utf16ClampResult")
            .field("retained_bytes", &self.text.len())
            .field("utf16_len", &self.utf16_len)
            .field("original_len", &self.original_len)
            .finish_non_exhaustive()
    }
}

impl<'a> Utf16ClampResult<'a> {
    /// Returns the retained UTF-8 prefix, borrowed from the original input.
    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.text
    }

    /// Returns the exact UTF-16 code-unit length of [`Self::text`].
    #[must_use]
    pub const fn utf16_len(&self) -> usize {
        self.utf16_len
    }

    /// Returns the original input length in UTF-8 bytes.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether clamping omitted any original input bytes.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.text.len() < self.original_len
    }

    /// Returns the number of original UTF-8 bytes omitted from [`Self::text`].
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len - self.text.len()
    }
}

impl AsRef<str> for Utf16ClampResult<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.text
    }
}

impl AsRef<[u8]> for Utf16ClampResult<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.text.as_bytes()
    }
}

impl fmt::Display for Utf16ClampResult<'_> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text)
    }
}

/// Returns `(utf8_byte_len, utf16_code_units)` for the lead byte of a valid UTF-8 scalar.
#[inline]
const fn utf8_lead_costs(lead: u8) -> (usize, usize) {
    if lead < 0x80 {
        (1, 1)
    } else if lead < 0xE0 {
        (2, 1)
    } else if lead < 0xF0 {
        (3, 1)
    } else {
        (4, 2)
    }
}

/// Returns the exact number of UTF-16 code units needed to encode `input`,
/// without allocating.
///
/// Uses a fast chunked ASCII path and counts non-ASCII chunks in a branchless
/// byte pass (each UTF-8 lead byte contributes 1 code unit, and each 4-byte
/// supplementary lead byte `0xF0..=0xF4` contributes 1 additional code unit).
///
/// # Examples
///
/// ```
/// use strfence::utf16::utf16_len;
///
/// assert_eq!(utf16_len("hello"), 5);
/// assert_eq!(utf16_len("café"), 4);
/// assert_eq!(utf16_len("日本語"), 3);
/// assert_eq!(utf16_len("🦀"), 2);
/// assert_eq!(utf16_len("aé€🦀"), 5);
/// ```
#[must_use]
pub fn utf16_len(input: &str) -> usize {
    let bytes = input.as_bytes();
    let mut units = 0_usize;
    let chunks = bytes.chunks_exact(64);
    let remainder = chunks.remainder();

    for chunk in chunks {
        if chunk.is_ascii() {
            units += 64;
        } else {
            let mut chunk_units = 0_u8;
            for &b in chunk {
                chunk_units += u8::from((b & 0xC0) != 0x80) + u8::from(b >= 0xF0);
            }
            units += usize::from(chunk_units);
        }
    }

    if remainder.is_ascii() {
        units += remainder.len();
    } else {
        let mut rem_units = 0_u8;
        for &b in remainder {
            rem_units += u8::from((b & 0xC0) != 0x80) + u8::from(b >= 0xF0);
        }
        units += usize::from(rem_units);
    }

    units
}

/// Borrows the longest UTF-8 prefix of `input` whose UTF-16 encoding uses at
/// most `max_units` code units.
///
/// Never splits a UTF-8 scalar value or a UTF-16 surrogate pair. Runs in a
/// single `O(max_units)` pass without scanning the discarded tail or allocating.
///
/// # Examples
///
/// ```
/// use strfence::utf16::clamp_str_utf16;
///
/// // "🦀" requires 2 UTF-16 code units, so a 2-unit cap after "a" retains "a".
/// let res = clamp_str_utf16("a🦀b", 2);
/// assert_eq!(res.text(), "a");
/// assert_eq!(res.utf16_len(), 1);
/// assert_eq!(res.original_len(), 6);
/// assert_eq!(res.dropped_bytes(), 5);
/// assert!(res.was_truncated());
/// ```
#[must_use]
#[inline]
pub fn clamp_str_utf16(input: &str, max_units: usize) -> Utf16ClampResult<'_> {
    clamp_str_utf16_for_suffix(input, max_units, 0)
}

/// Borrows a UTF-8 prefix of `input` fitting within `max_units` UTF-16 code
/// units, reserving `suffix_units` code units only when truncation is required.
///
/// Runs in a single `O(max_units)` pass without scanning past the budget or
/// allocating.
///
/// - When `utf16_len(input) <= max_units`, returns all of `input` with
///   [`Utf16ClampResult::was_truncated`] equal to `false` so the caller omits
///   the suffix.
/// - When `utf16_len(input) > max_units`, returns the longest prefix fitting
///   within `max_units.saturating_sub(suffix_units)` UTF-16 code units with
///   [`Utf16ClampResult::was_truncated`] equal to `true`.
///
/// If `suffix_units > max_units` and truncation occurs, the retained prefix is
/// empty (`""`) without panicking; callers enforcing a hard total ceiling
/// should ensure `suffix_units <= max_units` or fall back when the suffix alone
/// cannot fit.
///
/// # Examples
///
/// ```
/// use strfence::utf16::clamp_str_utf16_for_suffix;
///
/// // Fits within 3 UTF-16 code units ("日本語" = 9 UTF-8 bytes, 3 UTF-16 units).
/// let fit = clamp_str_utf16_for_suffix("日本語", 3, 1);
/// assert_eq!(fit.text(), "日本語");
/// assert_eq!(fit.utf16_len(), 3);
/// assert!(!fit.was_truncated());
///
/// // Exceeds 3 UTF-16 code units: reserve 1 unit for "…", leaving 2 units ("日本").
/// let cut = clamp_str_utf16_for_suffix("日本語!", 3, 1);
/// assert_eq!(cut.text(), "日本");
/// assert_eq!(cut.utf16_len(), 2);
/// assert!(cut.was_truncated());
/// assert!(cut.utf16_len() + 1 <= 3);
///
/// // Does not panic when `suffix_units > max_units`.
/// let tiny = clamp_str_utf16_for_suffix("hello", 2, 5);
/// assert_eq!(tiny.text(), "");
/// assert_eq!(tiny.utf16_len(), 0);
/// assert!(tiny.was_truncated());
/// ```
#[must_use]
pub fn clamp_str_utf16_for_suffix(
    input: &str,
    max_units: usize,
    suffix_units: usize,
) -> Utf16ClampResult<'_> {
    let bytes = input.as_bytes();
    // Every valid UTF-8 scalar has `utf8_bytes >= utf16_units`, so `bytes.len() <= max_units`
    // guarantees the entire string fits without truncation.
    if bytes.len() <= max_units {
        return Utf16ClampResult {
            text: input,
            utf16_len: utf16_len(input),
            original_len: bytes.len(),
        };
    }

    let suffix_budget = max_units.saturating_sub(suffix_units);
    // Fast ASCII prefix path: if the first `max_units` bytes are ASCII, they already
    // consume `max_units` UTF-16 code units and at least one more scalar follows
    // (`bytes.len() > max_units`), so truncation is guaranteed and `suffix_budget`
    // lies on an ASCII boundary.
    if bytes[..max_units].is_ascii() {
        return Utf16ClampResult {
            text: &input[..suffix_budget],
            utf16_len: suffix_budget,
            original_len: bytes.len(),
        };
    }

    let mut i = 0_usize;
    let mut units = 0_usize;
    let mut suffix_end = 0_usize;
    let mut suffix_utf16_len = 0_usize;

    while i < bytes.len() {
        let (raw_cost, unit_cost) = utf8_lead_costs(bytes[i]);
        let next_units = units + unit_cost;
        if next_units > max_units {
            return Utf16ClampResult {
                text: &input[..suffix_end],
                utf16_len: suffix_utf16_len,
                original_len: bytes.len(),
            };
        }
        i += raw_cost;
        units = next_units;
        if units <= suffix_budget {
            suffix_end = i;
            suffix_utf16_len = units;
        }
    }

    Utf16ClampResult {
        text: input,
        utf16_len: units,
        original_len: bytes.len(),
    }
}

/// Validates `input` as full-slice strict UTF-8 and borrows the longest prefix
/// whose UTF-16 encoding uses at most `max_units` code units.
///
/// Never splits a UTF-8 scalar or a UTF-16 surrogate pair. Validates the entire
/// slice before returning, reusing Strfence's SIMD tail validator on large
/// inputs while retaining up to `max_units.saturating_mul(3)` UTF-8 bytes (the
/// maximum UTF-8 byte expansion per UTF-16 code unit, achieved by 3-byte BMP
/// scalars).
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice,
/// matching [`core::str::from_utf8`], even when malformed bytes appear beyond
/// `max_units` or `max_units` is zero.
///
/// # Examples
///
/// ```
/// use strfence::utf16::clamp_utf8_utf16;
///
/// let ok = clamp_utf8_utf16("日本語!".as_bytes(), 3).unwrap();
/// assert_eq!(ok.text(), "日本語");
/// assert_eq!(ok.utf16_len(), 3);
/// assert!(ok.was_truncated());
///
/// let err = clamp_utf8_utf16(b"okay\xff", 2).unwrap_err();
/// assert_eq!(err.valid_up_to(), 4);
/// assert_eq!(err.error_len(), Some(1));
/// ```
#[inline]
pub fn clamp_utf8_utf16(input: &[u8], max_units: usize) -> Result<Utf16ClampResult<'_>, Utf8Error> {
    clamp_utf8_utf16_for_suffix(input, max_units, 0)
}

/// Validates `input` as full-slice strict UTF-8 and borrows a prefix fitting
/// within `max_units` UTF-16 code units, reserving `suffix_units` code units
/// only when truncation occurs.
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice,
/// matching [`core::str::from_utf8`], even when malformed bytes appear beyond
/// `max_units` or `max_units` is zero.
///
/// # Examples
///
/// ```
/// use strfence::utf16::clamp_utf8_utf16_for_suffix;
///
/// let res = clamp_utf8_utf16_for_suffix("a🦀bc".as_bytes(), 3, 1).unwrap();
/// // "a" (1) + "🦀" (2) = 3, plus "bc" exceeds 3 -> reserve 1 unit (budget 2).
/// // "a" (1) fits; "🦀" needs 2 more (total 3 > 2), so only "a" is retained.
/// assert_eq!(res.text(), "a");
/// assert_eq!(res.utf16_len(), 1);
/// assert!(res.was_truncated());
/// ```
pub fn clamp_utf8_utf16_for_suffix(
    input: &[u8],
    max_units: usize,
    suffix_units: usize,
) -> Result<Utf16ClampResult<'_>, Utf8Error> {
    // Every valid UTF-8 scalar uses at most 3 UTF-8 bytes per UTF-16 code unit:
    // 1-byte ASCII = 1 unit (ratio 1), 2-byte BMP = 1 unit (ratio 2),
    // 3-byte BMP = 1 unit (ratio 3), 4-byte supplementary = 2 units (ratio 2).
    // Therefore any valid UTF-8 prefix fitting in `max_units` UTF-16 code units
    // occupies at most `max_units.saturating_mul(3)` UTF-8 bytes, and if
    // `input.len()` exceeds that bound, `utf16_len(input) > max_units` is
    // mathematically guaranteed.
    let raw_cap = max_units.saturating_mul(3);
    let validated = crate::clamp_utf8(input, raw_cap)?;
    let prefix = validated.text();
    if validated.was_truncated() {
        let suffix_budget = max_units.saturating_sub(suffix_units);
        let plan = clamp_str_utf16(prefix, suffix_budget);
        Ok(Utf16ClampResult {
            text: plan.text(),
            utf16_len: plan.utf16_len(),
            original_len: input.len(),
        })
    } else {
        Ok(clamp_str_utf16_for_suffix(prefix, max_units, suffix_units))
    }
}

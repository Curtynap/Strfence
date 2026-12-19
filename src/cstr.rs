//! NUL-safe and fixed-buffer UTF-8 clamping for C-FFI boundaries.
//!
//! C strings cannot contain interior NUL (`\0`) bytes, and caller-provided FFI
//! diagnostic buffers require both a trailing `\0` terminator and a valid UTF-8
//! scalar boundary. This `#![no_std]`, `#![forbid(unsafe_code)]`, zero-allocation
//! module supports both standard FFI policies:
//!
//! - **Truncate before `\0`:** [`clamp_str_until_nul`], [`clamp_utf8_until_nul`],
//!   and [`write_cstr_prefix`].
//! - **Replace `\0` with U+FFFD (`\u{FFFD}`):** [`clamp_str_nul_sanitized`],
//!   [`clamp_str_nul_sanitized_for_suffix`], [`write_nul_sanitized`], and
//!   [`write_nul_sanitized_fmt`].
//!
//! A five-byte C buffer leaves four bytes for text. The two-byte `é` cannot fit.
//!
//! ```
//! use strfence::cstr::write_cstr_prefix;
//! let mut buf = [0; 5];
//! let result = write_cstr_prefix(&mut buf, "café");
//! assert_eq!(&buf[..=result.written_bytes()], b"caf\0");
//! ```

use core::fmt;
use core::str::Utf8Error;

use crate::{ClampResult, clamp_utf8, floor_char_boundary};

const REPLACEMENT_UTF8: [u8; 3] = [0xEF, 0xBF, 0xBD];

/// Result of writing a NUL-terminated UTF-8 prefix via [`write_cstr_prefix`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CStrWriteResult {
    written_bytes: usize,
    original_len: usize,
    nul_terminated: bool,
    truncated_at_nul: bool,
}

impl CStrWriteResult {
    /// Returns the number of UTF-8 payload bytes written (excluding the trailing `\0`).
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    /// Returns the original input length in bytes.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether a trailing `\0` terminator was written (`false` only when `dst` is empty).
    #[must_use]
    pub const fn nul_terminated(&self) -> bool {
        self.nul_terminated
    }

    /// Returns whether the written prefix stopped immediately before an interior `\0` byte.
    #[must_use]
    pub const fn truncated_at_nul(&self) -> bool {
        self.truncated_at_nul
    }

    /// Returns whether clamping or NUL termination omitted any input bytes.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.written_bytes < self.original_len
    }

    /// Returns the number of original input bytes omitted.
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len - self.written_bytes
    }
}

/// Plan describing the longest UTF-8 prefix whose `\0`-to-U+FFFD sanitized output
/// fits within a byte budget.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct NulSanitizedPlan<'a> {
    raw_prefix: &'a str,
    sanitized_len: usize,
    original_len: usize,
    had_nul: bool,
}

impl fmt::Debug for NulSanitizedPlan<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NulSanitizedPlan")
            .field("raw_prefix_len", &self.raw_prefix.len())
            .field("sanitized_len", &self.sanitized_len)
            .field("original_len", &self.original_len)
            .field("had_nul", &self.had_nul)
            .finish_non_exhaustive()
    }
}

impl<'a> NulSanitizedPlan<'a> {
    /// Returns the raw input prefix whose sanitized output fits within the cap.
    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.raw_prefix
    }

    /// Returns the exact UTF-8 byte length after replacing each `\0` in [`Self::text`]
    /// with U+FFFD (3 bytes).
    #[must_use]
    pub const fn sanitized_len(&self) -> usize {
        self.sanitized_len
    }

    /// Returns the original input length in bytes.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether [`Self::text`] contains at least one `\0` that will be replaced.
    #[must_use]
    pub const fn had_nul(&self) -> bool {
        self.had_nul
    }

    /// Returns whether clamping omitted any original input bytes.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.raw_prefix.len() < self.original_len
    }

    /// Returns the number of original input bytes omitted.
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len - self.raw_prefix.len()
    }
}

/// Result of writing a `\0`-to-U+FFFD sanitized prefix into a fixed byte slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NulSanitizedWriteResult {
    written_bytes: usize,
    raw_prefix_len: usize,
    original_len: usize,
    had_nul: bool,
    nul_terminated: bool,
}

impl NulSanitizedWriteResult {
    /// Returns the number of sanitized UTF-8 payload bytes written (excluding any trailing `\0`).
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    /// Returns the byte length of the raw input prefix represented by the written output.
    #[must_use]
    pub const fn raw_prefix_len(&self) -> usize {
        self.raw_prefix_len
    }

    /// Returns the original input length in bytes.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether any interior `\0` in the written prefix was replaced with U+FFFD.
    #[must_use]
    pub const fn had_nul(&self) -> bool {
        self.had_nul
    }

    /// Returns whether a trailing `\0` byte was written after the payload.
    #[must_use]
    pub const fn nul_terminated(&self) -> bool {
        self.nul_terminated
    }

    /// Returns whether clamping omitted any original input bytes.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.raw_prefix_len < self.original_len
    }

    /// Returns the number of original input bytes omitted.
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len - self.raw_prefix_len
    }
}

#[inline]
fn find_first_nul(bytes: &[u8]) -> Option<usize> {
    bytes.iter().position(|&b| b == 0)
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

/// Borrows the longest NUL-free UTF-8 prefix of `input` fitting within `max_bytes`.
///
/// Stops before the first `\0` byte or at `max_bytes` (backed off to a Unicode
/// scalar boundary), whichever comes first. Runs in `O(max_bytes)` time without
/// scanning past `max_bytes`.
///
/// # Examples
///
/// ```
/// use strfence::cstr::clamp_str_until_nul;
///
/// let res = clamp_str_until_nul("café\0tail", 16);
/// assert_eq!(res.text(), "café");
/// assert_eq!(res.original_len(), 10);
/// assert!(res.was_truncated());
/// ```
#[must_use]
pub fn clamp_str_until_nul(input: &str, max_bytes: usize) -> ClampResult<'_> {
    let scan_end = input.len().min(max_bytes);
    let end = match find_first_nul(&input.as_bytes()[..scan_end]) {
        Some(nul_pos) => nul_pos,
        None => floor_char_boundary(input, scan_end),
    };
    ClampResult {
        text: &input[..end],
        original_len: input.len(),
    }
}

/// Validates `input` as full-slice strict UTF-8 and borrows the longest NUL-free
/// prefix fitting within `max_bytes`.
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice even
/// if malformed UTF-8 occurs after an interior `\0` or beyond `max_bytes`.
pub fn clamp_utf8_until_nul(input: &[u8], max_bytes: usize) -> Result<ClampResult<'_>, Utf8Error> {
    let scan_end = input.len().min(max_bytes);
    let effective_cap = match find_first_nul(&input[..scan_end]) {
        Some(nul_pos) => nul_pos,
        None => max_bytes,
    };
    clamp_utf8(input, effective_cap)
}

/// Writes a NUL-free, scalar-boundary-clamped prefix of `input` plus a trailing
/// `\0` byte into `dst`.
///
/// - If `dst.is_empty()`, writes nothing and reports `nul_terminated() == false`.
/// - Otherwise writes at most `dst.len() - 1` valid UTF-8 payload bytes containing
///   no interior `\0`, followed by `dst[written] = 0`.
///
/// # Examples
///
/// ```
/// use strfence::cstr::write_cstr_prefix;
///
/// let mut buf = [0xAA_u8; 5];
/// let res = write_cstr_prefix(&mut buf, "café");
/// // Capacity for payload is 4 bytes; "é" starts at byte 3 and needs 2 bytes,
/// // so "caf" + '\0' is written.
/// assert_eq!(&buf[..=res.written_bytes()], b"caf\0");
/// assert!(res.nul_terminated());
/// assert!(res.was_truncated());
/// ```
#[must_use]
pub fn write_cstr_prefix(dst: &mut [u8], input: &str) -> CStrWriteResult {
    if dst.is_empty() {
        return CStrWriteResult {
            written_bytes: 0,
            original_len: input.len(),
            nul_terminated: false,
            truncated_at_nul: false,
        };
    }
    let cap = dst.len() - 1;
    let clamped = clamp_str_until_nul(input, cap);
    let prefix = clamped.text().as_bytes();
    let len = prefix.len();
    dst[..len].copy_from_slice(prefix);
    dst[len] = 0;
    let truncated_at_nul = input.as_bytes().get(len) == Some(&0);
    CStrWriteResult {
        written_bytes: len,
        original_len: input.len(),
        nul_terminated: true,
        truncated_at_nul,
    }
}

/// Plans the longest prefix of `input` whose `\0`-to-U+FFFD sanitized output fits
/// within `max_bytes`.
///
/// Runs in `O(max_bytes)` time without allocating.
#[must_use]
#[inline]
pub fn clamp_str_nul_sanitized(input: &str, max_bytes: usize) -> NulSanitizedPlan<'_> {
    clamp_str_nul_sanitized_for_suffix(input, max_bytes, 0)
}

/// Plans a prefix of `input` whose `\0`-to-U+FFFD sanitized output fits within
/// `max_bytes`, reserving `suffix_bytes` only when truncation is required.
///
/// Runs in a single `O(max_bytes)` pass without allocating.
///
/// # Examples
///
/// ```
/// use strfence::cstr::{clamp_str_nul_sanitized_for_suffix, write_nul_sanitized_fmt};
///
/// let plan = clamp_str_nul_sanitized_for_suffix("a\0b", 8, 3);
/// // "a" (1) + U+FFFD (3) + "b" (1) = 5 <= 8, so nothing is truncated.
/// assert!(!plan.was_truncated());
/// assert!(plan.had_nul());
/// assert_eq!(plan.sanitized_len(), 5);
///
/// let mut out = String::new();
/// write_nul_sanitized_fmt(&mut out, plan.text()).unwrap();
/// assert_eq!(out, "a\u{FFFD}b");
/// assert_eq!(out.len(), plan.sanitized_len());
/// ```
#[must_use]
pub fn clamp_str_nul_sanitized_for_suffix(
    input: &str,
    max_bytes: usize,
    suffix_bytes: usize,
) -> NulSanitizedPlan<'_> {
    let bytes = input.as_bytes();
    let suffix_budget = max_bytes.saturating_sub(suffix_bytes);
    let mut i = 0_usize;
    let mut out_len = 0_usize;
    let mut had_nul = false;
    let mut suffix_raw_end = 0_usize;
    let mut suffix_out_len = 0_usize;
    let mut suffix_had_nul = false;

    while i < bytes.len() {
        let b = bytes[i];
        let (raw_cost, out_cost, is_nul) = if b == 0 {
            (1, 3, true)
        } else if b < 0x80 {
            (1, 1, false)
        } else {
            let len = utf8_scalar_len(b);
            (len, len, false)
        };
        let Some(next_out) = out_len.checked_add(out_cost) else {
            return NulSanitizedPlan {
                raw_prefix: &input[..suffix_raw_end],
                sanitized_len: suffix_out_len,
                original_len: bytes.len(),
                had_nul: suffix_had_nul,
            };
        };
        if next_out > max_bytes {
            return NulSanitizedPlan {
                raw_prefix: &input[..suffix_raw_end],
                sanitized_len: suffix_out_len,
                original_len: bytes.len(),
                had_nul: suffix_had_nul,
            };
        }
        i += raw_cost;
        out_len = next_out;
        had_nul |= is_nul;
        if out_len <= suffix_budget {
            suffix_raw_end = i;
            suffix_out_len = out_len;
            suffix_had_nul = had_nul;
        }
    }

    NulSanitizedPlan {
        raw_prefix: input,
        sanitized_len: out_len,
        original_len: bytes.len(),
        had_nul,
    }
}

/// Validates `input` as full-slice strict UTF-8 and plans the longest prefix
/// whose `\0`-to-U+FFFD sanitized output fits within `max_bytes`.
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice even
/// if malformed UTF-8 appears past `max_bytes`.
pub fn clamp_utf8_nul_sanitized(
    input: &[u8],
    max_bytes: usize,
) -> Result<NulSanitizedPlan<'_>, Utf8Error> {
    clamp_utf8_nul_sanitized_for_suffix(input, max_bytes, 0)
}

/// Validates `input` as full-slice strict UTF-8 and plans a `\0`-to-U+FFFD
/// sanitized prefix fitting within `max_bytes`, reserving `suffix_bytes` only
/// when truncation occurs.
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice even
/// if malformed UTF-8 appears past `max_bytes`.
pub fn clamp_utf8_nul_sanitized_for_suffix(
    input: &[u8],
    max_bytes: usize,
    suffix_bytes: usize,
) -> Result<NulSanitizedPlan<'_>, Utf8Error> {
    let validated = clamp_utf8(input, max_bytes)?;
    let prefix = validated.text();
    if validated.was_truncated() {
        let suffix_budget = max_bytes.saturating_sub(suffix_bytes);
        let plan = clamp_str_nul_sanitized(prefix, suffix_budget);
        Ok(NulSanitizedPlan {
            raw_prefix: plan.text(),
            sanitized_len: plan.sanitized_len(),
            original_len: input.len(),
            had_nul: plan.had_nul(),
        })
    } else {
        Ok(clamp_str_nul_sanitized_for_suffix(
            prefix,
            max_bytes,
            suffix_bytes,
        ))
    }
}

/// Writes `input` into `dst` replacing each interior `\0` with U+FFFD (`\xEF\xBF\xBD`),
/// clamping to a valid Unicode scalar boundary within `dst`.
///
/// When `nul_terminate` is `true`, reserves 1 byte for a trailing `\0` terminator
/// (unless `dst.is_empty()`, in which case nothing is written and
/// `nul_terminated() == false`).
///
/// # Examples
///
/// ```
/// use strfence::cstr::write_nul_sanitized;
///
/// let mut buf = [0_u8; 6];
/// let res = write_nul_sanitized(&mut buf, "a\0bc", true);
/// // Payload cap is 5 bytes: 'a' (1) + U+FFFD (3) + 'b' (1) = 5 bytes, then '\0'.
/// assert_eq!(&buf[..res.written_bytes()], "a\u{FFFD}b".as_bytes());
/// assert_eq!(buf[res.written_bytes()], 0);
/// assert!(res.had_nul());
/// assert!(res.nul_terminated());
/// assert!(res.was_truncated());
/// ```
#[must_use]
pub fn write_nul_sanitized(
    dst: &mut [u8],
    input: &str,
    nul_terminate: bool,
) -> NulSanitizedWriteResult {
    if nul_terminate && dst.is_empty() {
        return NulSanitizedWriteResult {
            written_bytes: 0,
            raw_prefix_len: 0,
            original_len: input.len(),
            had_nul: false,
            nul_terminated: false,
        };
    }

    let payload_cap = if nul_terminate {
        dst.len() - 1
    } else {
        dst.len()
    };
    let plan = clamp_str_nul_sanitized(input, payload_cap);
    let src = plan.text().as_bytes();
    let mut out_pos = 0_usize;
    let mut plain_start = 0_usize;

    for (i, &b) in src.iter().enumerate() {
        if b != 0 {
            continue;
        }
        if i > plain_start {
            let run = &src[plain_start..i];
            dst[out_pos..out_pos + run.len()].copy_from_slice(run);
            out_pos += run.len();
        }
        dst[out_pos..out_pos + 3].copy_from_slice(&REPLACEMENT_UTF8);
        out_pos += 3;
        plain_start = i + 1;
    }

    if plain_start < src.len() {
        let run = &src[plain_start..];
        dst[out_pos..out_pos + run.len()].copy_from_slice(run);
        out_pos += run.len();
    }

    if nul_terminate {
        dst[out_pos] = 0;
    }

    NulSanitizedWriteResult {
        written_bytes: out_pos,
        raw_prefix_len: src.len(),
        original_len: input.len(),
        had_nul: plan.had_nul(),
        nul_terminated: nul_terminate,
    }
}

/// Writes `input` into `writer`, replacing every interior `\0` with U+FFFD
/// (`\u{FFFD}`) without allocating.
///
/// # Errors
///
/// Propagates any [`core::fmt::Error`] returned by `writer`.
pub fn write_nul_sanitized_fmt<W: fmt::Write>(writer: &mut W, input: &str) -> fmt::Result {
    let bytes = input.as_bytes();
    let mut plain_start = 0_usize;

    for (i, &b) in bytes.iter().enumerate() {
        if b != 0 {
            continue;
        }
        if i > plain_start {
            writer.write_str(&input[plain_start..i])?;
        }
        writer.write_str("\u{FFFD}")?;
        plain_start = i + 1;
    }

    if plain_start < bytes.len() {
        writer.write_str(&input[plain_start..])?;
    }
    Ok(())
}

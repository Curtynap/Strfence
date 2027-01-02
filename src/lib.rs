//! Safe, zero-allocation UTF-8 byte budgets for Rust.
//!
//! Truncate UTF-8 text to a byte limit ([`truncate_str`], [`truncate_utf8`]) or
//! split it into lossless chunks ([`chunk_str`], [`chunk_utf8`]) across strings,
//! raw bytes, and live fragmented streams ([`stream::StreamChunker`],
//! [`stream::StreamClamper`]).
//!
//! While `str::floor_char_boundary` (Rust 1.91+) finds a scalar boundary in an
//! already-validated `&str`, Strfence covers the full boundary surface in one
//! dependency-free, `#![no_std]`, `#![forbid(unsafe_code)]` crate targeting
//! Rust 1.85+:
//!
//! - **Truncation & lossless chunking:** Borrowed slices on Unicode scalar
//!   boundaries; `chunk_*` rejects zero limits and oversized scalars before
//!   emitting any chunk, and joining chunks reproduces the input verbatim.
//! - **Safe SIMD raw-byte validation:** [`truncate_utf8`] validates the whole
//!   slice (matching [`core::str::from_utf8`] errors even past the cap) with
//!   zero heap allocations.
//! - **Live streaming:** [`stream`] handles arbitrary read splits inside a
//!   caller-supplied buffer with `flush()`, `u64` error offsets, fail-closed
//!   latching, and one-time `recover()`.
//! - **Line- & word-boundary previews:** [`preview`] clamps to whole LF/CRLF
//!   lines (never leaving an orphan bare `\r`), caps combined line and byte
//!   budgets (`clamp_str_max_lines`), and breaks on Unicode whitespace word
//!   boundaries with clean scalar fallback, each with optional suffix
//!   reservation.
//! - **Markdown previews, chunks & code blocks:** [`markdown`] breaks at block or
//!   line boundaries, closes an open fenced code block within the byte budget, can
//!   split a whole document into chunks that reopen it, and can separate prose from
//!   fenced code and report each block's language tag.
//! - **Wire & FFI byte budgets:** [`json`] fits RFC 8259 JSON-escaped output
//!   within an escaped byte cap; [`csv`] fits RFC 4180 CSV fields (tracking
//!   surrounding `"..."` transitions and doubled `""` quotes) within an encoded
//!   byte cap; [`url`] fits RFC 3986 percent-encoded output within an encoded
//!   byte cap; [`xml`] fits XML/HTML-escaped output within an escaped byte cap;
//!   [`cstr`] handles NUL-fenced and `\0`-to-U+FFFD C-FFI buffers; [`utf16`]
//!   measures and clamps to UTF-16 code-unit limits (LSP, JavaScript, JVM,
//!   Win32, SQL) without splitting UTF-8 scalars or UTF-16 surrogate pairs;
//!   [`clamp_str_for_suffix`], [`clamp_str_chars_for_suffix`], and their
//!   `clamp_utf8_*` forms reserve marker room only on truncation.
//! - **Bounded & streaming encoded formatting:** [`writer::BoundedWriter`]
//!   implements infallible [`core::fmt::Write`] into a caller-supplied
//!   `&mut [u8]` on Unicode scalar boundaries with optional truncation-suffix
//!   reservation; [`stream_encode`] provides infallible streaming
//!   [`core::fmt::Write`] writers emitting JSON-escaped
//!   ([`stream_encode::BoundedJsonWriter`]), percent-encoded
//!   ([`stream_encode::BoundedUrlWriter`]), XML/HTML-escaped
//!   ([`stream_encode::BoundedXmlWriter`]), and NUL-terminated C-FFI
//!   ([`stream_encode::BoundedCStrWriter`]) output directly into `&mut [u8]`
//!   with zero heap allocations and the same optional truncation suffix.
//! - **Display hygiene:** [`hygiene`] detects Trojan Source bidirectional
//!   controls (`CVE-2021-42574`), terminal escapes, `U+2028`/`U+2029`, and
//!   bare-`\r` overwrite spoofing.
//! - **Optional `std` adapters:** Enable the `std` feature for the
//!   `std::io::Write` chunking adapter (`stream::ChunkWriter`) and allocating
//!   `std::io::Read` adapters (`stream::clamp_reader`,
//!   `stream::read_utf8_stream`).
//!
//! ```
//! use strfence::{chunk_str, truncate_str};
//!
//! let preview = truncate_str("café!", 4);
//! assert_eq!(preview.text(), "caf");
//! assert_eq!(preview.dropped_bytes(), 3);
//! assert!(chunk_str("café!", 4).unwrap().eq(["caf", "é!"]));
//! ```
//!
//! # Logging
//!
//! [`Debug`](core::fmt::Debug) for Strfence results, iterators, and stream
//! state reports metadata such as byte counts without printing input text
//! or caller buffers. Use [`ClampResult::text`] or [`Display`](core::fmt::Display)
//! only when the retained text is appropriate for the destination.
#![no_std]
#![forbid(unsafe_code)]

#[cfg(any(test, feature = "std"))]
extern crate std;

use core::fmt;
use core::str::Utf8Error;

mod chunk;
pub use chunk::{ChunkError, Chunks, chunk_str, chunk_utf8};

/// Compatibility name for [`truncate_str`].
pub use truncate_str as clamp_str;
/// Compatibility name for [`truncate_utf8`].
pub use truncate_utf8 as clamp_utf8;

/// The `truncate_*` name of [`clamp_str_for_suffix`]; both are the same function.
pub use clamp_str_for_suffix as truncate_str_for_suffix;
/// The `truncate_*` name of [`clamp_utf8_for_suffix`]; both are the same function.
pub use clamp_utf8_for_suffix as truncate_utf8_for_suffix;

/// The `truncate_*` name of [`clamp_str_chars`]; both are the same function.
pub use clamp_str_chars as truncate_str_chars;
/// The `truncate_*` name of [`clamp_str_chars_for_suffix`]; both are the same function.
pub use clamp_str_chars_for_suffix as truncate_str_chars_for_suffix;
/// The `truncate_*` name of [`clamp_utf8_chars`]; both are the same function.
pub use clamp_utf8_chars as truncate_utf8_chars;
/// The `truncate_*` name of [`clamp_utf8_chars_for_suffix`]; both are the same function.
pub use clamp_utf8_chars_for_suffix as truncate_utf8_chars_for_suffix;

pub mod cstr;
pub mod csv;
pub mod hygiene;
pub mod json;
pub mod markdown;
pub mod preview;
pub mod stream;
pub mod stream_encode;
pub mod url;
pub mod utf16;
pub mod writer;
pub mod xml;

/// The result of successfully capping a UTF-8 string.
///
/// The result borrows the input. It cannot outlive the bytes it references.
///
/// ```compile_fail
/// use strfence::truncate_utf8;
///
/// let result = {
///     let bytes = Vec::from(b"diagnostic");
///     truncate_utf8(&bytes, 4).unwrap()
/// };
/// assert_eq!(result.text(), "diag");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClampResult<'a> {
    text: &'a str,
    original_len: usize,
}

impl fmt::Debug for ClampResult<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClampResult")
            .field("retained_bytes", &self.text.len())
            .field("original_len", &self.original_len)
            .finish_non_exhaustive()
    }
}

impl<'a> ClampResult<'a> {
    /// Returns the retained prefix, borrowed from the original input.
    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.text
    }

    /// Returns the original input length in bytes.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether the cap removed any input bytes.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.text.len() < self.original_len
    }

    /// Returns the number of original input bytes removed by clamping.
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len - self.text.len()
    }
}

impl AsRef<str> for ClampResult<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.text
    }
}

impl AsRef<[u8]> for ClampResult<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.text.as_bytes()
    }
}

impl fmt::Display for ClampResult<'_> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text)
    }
}

#[cfg(any(not(debug_assertions), test))]
const SIMD_ERROR_CHECK_STRIDE: usize = 2048;

#[cfg(any(not(debug_assertions), test))]
const PREFIX_FIRST_MIN_INPUT_BYTES: usize = 65_536;

#[cfg(any(not(debug_assertions), test))]
const PREFIX_FIRST_MAX_PREFIX_BYTES: usize = 4096;

#[cfg(any(not(debug_assertions), test))]
#[cfg_attr(not(debug_assertions), inline(always))]
#[allow(
    clippy::inline_always,
    clippy::needless_bitwise_bool,
    clippy::cast_possible_wrap,
    clippy::similar_names
)]
fn validate_window_19(w: &[u8; 19], acc_err: &mut [u8; 16]) {
    for i in 0..16 {
        let c = w[i + 3];
        let b1 = w[i + 2];
        let b2 = w[i + 1];
        let b3 = w[i];

        let expect_cont = (b1 >= 0xC0) | (b2 >= 0xE0) | (b3 >= 0xF0);
        let is_cont = (c as i8) < -64;
        let bad_cont = is_cont ^ expect_cont;

        let bad_byte = ((c & 0xFE) == 0xC0) | (c >= 0xF5);

        let ge_a0 = c >= 0xA0;
        let bad_3 = ((b1 == 0xE0) & !ge_a0) | ((b1 == 0xED) & ge_a0);
        let ge_90 = c >= 0x90;
        let bad_4 = ((b1 == 0xF0) & !ge_90) | ((b1 == 0xF4) & ge_90);

        acc_err[i] |= u8::from(bad_cont | bad_byte | bad_3 | bad_4);
    }
}

#[cfg(any(not(debug_assertions), test))]
#[cfg_attr(not(debug_assertions), inline(always))]
fn is_ascii_64(block: &[u8; 64]) -> bool {
    const ASCII128: u128 = 0x8080_8080_8080_8080_8080_8080_8080_8080;
    let a0 = u128::from_ne_bytes(block[0..16].try_into().unwrap());
    let a1 = u128::from_ne_bytes(block[16..32].try_into().unwrap());
    let a2 = u128::from_ne_bytes(block[32..48].try_into().unwrap());
    let a3 = u128::from_ne_bytes(block[48..64].try_into().unwrap());
    ((a0 | a1 | a2 | a3) & ASCII128) == 0
}

#[cfg(any(not(debug_assertions), test))]
#[cfg_attr(not(debug_assertions), inline(always))]
fn is_ascii_16(chunk: &[u8; 16]) -> bool {
    const ASCII128: u128 = 0x8080_8080_8080_8080_8080_8080_8080_8080;
    (u128::from_ne_bytes(*chunk) & ASCII128) == 0
}

#[cfg(any(not(debug_assertions), test))]
#[inline(never)]
#[allow(
    clippy::needless_bitwise_bool,
    clippy::cast_possible_wrap,
    clippy::similar_names
)]
fn is_valid_utf8_simd_non_ascii(bytes: &[u8], i: usize) -> bool {
    let mut acc_err = [0_u8; 16];

    // Obtain the overlapping slice starting 3 bytes before the next unvalidated byte.
    // Invariant after initialization: `rest.len() >= 3`, where `rest[..3]` are the
    // 3 already-validated preceding bytes and `rest[3..]` remain to be validated.
    let mut rest = if i < 3 {
        if let Some(first16) = bytes.first_chunk::<16>() {
            let mut first = [0_u8; 19];
            first[3..19].copy_from_slice(first16);
            validate_window_19(&first, &mut acc_err);
            if u128::from_ne_bytes(acc_err) != 0 {
                return false;
            }
            match bytes.get(13..) {
                Some(r) => r,
                None => return false,
            }
        } else {
            let mut first = [0_u8; 19];
            for (dst, &src) in first[3..].iter_mut().zip(bytes) {
                *dst = src;
            }
            validate_window_19(&first, &mut acc_err);
            return u128::from_ne_bytes(acc_err) == 0;
        }
    } else {
        match bytes.get(i - 3..) {
            Some(r) if r.len() >= 3 => r,
            _ => return false,
        }
    };

    // Main 64-byte loop with outer 2 KiB error checkpoints (`rest.len() >= 67` invariant).
    // Advancing a bounded stride slice via `first_chunk::<67>()` / `get(64..)` proves all
    // bounds statically so the inner loop compiles with zero bounds checks or panic pads.
    while rest.len() >= 67 {
        let stride_len = rest.len().min(SIMD_ERROR_CHECK_STRIDE + 3);
        let Some(mut stride) = rest.get(..stride_len) else {
            break;
        };
        let mut consumed = 0_usize;
        while let Some(blk) = stride.first_chunk::<67>() {
            let data: &[u8; 64] = blk[3..67].try_into().unwrap();
            if is_ascii_64(data) {
                if (blk[2] >= 0xC0) | (blk[1] >= 0xE0) | (blk[0] >= 0xF0) {
                    return false;
                }
            } else {
                validate_window_19(blk[0..19].try_into().unwrap(), &mut acc_err);
                validate_window_19(blk[16..35].try_into().unwrap(), &mut acc_err);
                validate_window_19(blk[32..51].try_into().unwrap(), &mut acc_err);
                validate_window_19(blk[48..67].try_into().unwrap(), &mut acc_err);
            }
            let Some(next) = stride.get(64..) else {
                break;
            };
            stride = next;
            consumed += 64;
        }
        if u128::from_ne_bytes(acc_err) != 0 {
            return false;
        }
        let Some(next_rest) = rest.get(consumed..) else {
            break;
        };
        rest = next_rest;
    }

    while let Some(win) = rest.first_chunk::<19>() {
        validate_window_19(win, &mut acc_err);
        let Some(next) = rest.get(16..) else {
            break;
        };
        rest = next;
    }

    if let [b3, b2, b1] = *rest {
        if (b1 >= 0xC0) | (b2 >= 0xE0) | (b3 >= 0xF0) {
            return false;
        }
        return u128::from_ne_bytes(acc_err) == 0;
    }

    let mut last = [0_u8; 19];
    for (dst, &src) in last.iter_mut().zip(rest) {
        *dst = src;
    }
    validate_window_19(&last, &mut acc_err);

    u128::from_ne_bytes(acc_err) == 0
}

#[cfg(any(not(debug_assertions), test))]
#[cfg_attr(not(debug_assertions), inline(always))]
#[allow(clippy::inline_always)]
pub(crate) fn is_valid_utf8_tail(bytes: &[u8]) -> bool {
    let len = bytes.len();
    if len >= 64 {
        let mut i = 0;
        for block in bytes.chunks_exact(64) {
            if !is_ascii_64(block.try_into().unwrap()) {
                return is_valid_utf8_simd_non_ascii(bytes, i);
            }
            i += 64;
        }
        if i == len {
            return true;
        }
        if let Some(tail64) = bytes.last_chunk::<64>() {
            if is_ascii_64(tail64) {
                return true;
            }
        }
        return is_valid_utf8_simd_non_ascii(bytes, i);
    }

    if len >= 16 {
        let mut i = 0;
        for chunk in bytes.chunks_exact(16) {
            if !is_ascii_16(chunk.try_into().unwrap()) {
                return is_valid_utf8_simd_non_ascii(bytes, i);
            }
            i += 16;
        }
        if i == len {
            return true;
        }
        if let Some(tail16) = bytes.last_chunk::<16>() {
            if is_ascii_16(tail16) {
                return true;
            }
        }
        return is_valid_utf8_simd_non_ascii(bytes, i);
    }

    if let Some(head8) = bytes.first_chunk::<8>() {
        let a = u64::from_ne_bytes(*head8);
        let b = bytes
            .last_chunk::<8>()
            .map_or(0, |c| u64::from_ne_bytes(*c));
        if ((a | b) & 0x8080_8080_8080_8080) == 0 {
            return true;
        }
        return is_valid_utf8_simd_non_ascii(bytes, 0);
    }

    let mut or_all = 0_u8;
    for &b in bytes {
        or_all |= b;
    }
    if or_all < 0x80 {
        return true;
    }
    is_valid_utf8_simd_non_ascii(bytes, 0)
}

#[cfg(any(not(debug_assertions), test))]
#[cold]
#[inline(never)]
fn clamp_fallback(input: &[u8], max_bytes: usize) -> Result<ClampResult<'_>, Utf8Error> {
    let text = core::str::from_utf8(input)?;
    let mut end = max_bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Ok(ClampResult {
        text: &text[..end],
        original_len: input.len(),
    })
}

#[cfg(any(not(debug_assertions), test))]
#[cold]
#[inline(never)]
fn clamp_prefix_err(
    input: &[u8],
    max_bytes: usize,
    err: Utf8Error,
) -> Result<ClampResult<'_>, Utf8Error> {
    if err.error_len().is_some() {
        return Err(err);
    }
    clamp_fallback(input, max_bytes)
}

#[cfg(any(not(debug_assertions), test))]
#[inline(never)]
fn clamp_prefix_first<'a>(
    input: &'a [u8],
    prefix: &'a [u8],
    tail: &'a [u8],
    max_bytes: usize,
) -> Result<ClampResult<'a>, Utf8Error> {
    let text = match core::str::from_utf8(prefix) {
        Ok(text) => text,
        Err(err) => return clamp_prefix_err(input, max_bytes, err),
    };
    if !is_valid_utf8_tail(tail) {
        return clamp_fallback(input, max_bytes);
    }
    Ok(ClampResult {
        text,
        original_len: input.len(),
    })
}

/// Validates `input` and borrows its longest UTF-8 prefix of at most `max_bytes` bytes.
///
/// The prefix ends at a Unicode scalar value boundary. The function preserves
/// its bytes, including control and bidirectional characters, and performs no
/// allocation or copying. The cap can split a grapheme cluster.
///
/// Validation takes time proportional to the input length in the worst case,
/// even when `max_bytes` is zero. Limit the input length before calling if you
/// need to bound the validation work.
///
/// # Errors
///
/// Returns the UTF-8 error for the entire input slice, even if the malformed
/// bytes lie after the cap or the cap is zero.
///
/// # Examples
///
/// Backing off to a UTF-8 scalar boundary:
///
/// ```
/// use strfence::truncate_utf8;
///
/// // "é" takes 2 bytes, so a 4-byte cap retains "caf".
/// let clamped = truncate_utf8("café".as_bytes(), 4).unwrap();
/// assert_eq!(clamped.text(), "caf");
/// assert_eq!(clamped.original_len(), 5);
/// assert!(clamped.was_truncated());
/// ```
///
/// Malformed UTF-8 beyond the cap still returns an error:
///
/// ```
/// use strfence::truncate_utf8;
///
/// let err = truncate_utf8(b"okay\xff", 2).unwrap_err();
/// assert_eq!(err.valid_up_to(), 4);
/// assert_eq!(err.error_len(), Some(1));
/// ```
pub fn truncate_utf8(input: &[u8], max_bytes: usize) -> Result<ClampResult<'_>, Utf8Error> {
    #[cfg(any(not(debug_assertions), test))]
    {
        if max_bytes >= input.len() {
            let text = core::str::from_utf8(input)?;
            return Ok(ClampResult {
                text,
                original_len: input.len(),
            });
        }

        // Check at `max_bytes` once; back off up to 3 continuation bytes only if needed.
        let mut end = max_bytes;
        let Some(&initial) = input.get(end) else {
            return clamp_fallback(input, max_bytes);
        };
        if (initial & 0xC0) == 0x80 {
            let mut b = initial;
            let mut backoff = 0_usize;
            while end > 0 && backoff < 3 {
                end -= 1;
                backoff += 1;
                match input.get(end) {
                    Some(&byte) => {
                        b = byte;
                        if (b & 0xC0) != 0x80 {
                            break;
                        }
                    }
                    None => return clamp_fallback(input, max_bytes),
                }
            }
            if (b & 0xC0) == 0x80 {
                return clamp_fallback(input, max_bytes);
            }
        }

        let Some((prefix, tail)) = input.split_at_checked(end) else {
            return clamp_fallback(input, max_bytes);
        };

        // For large slices with a small retained prefix, validate the prefix first so an
        // early UTF-8 error fails immediately without scanning the entire discarded tail.
        if input.len() >= PREFIX_FIRST_MIN_INPUT_BYTES
            && end > 0
            && end <= PREFIX_FIRST_MAX_PREFIX_BYTES
        {
            return clamp_prefix_first(input, prefix, tail, max_bytes);
        }

        if !is_valid_utf8_tail(tail) {
            return clamp_fallback(input, max_bytes);
        }
        let text = match core::str::from_utf8(prefix) {
            Ok(text) => text,
            Err(err) => return clamp_prefix_err(input, max_bytes, err),
        };

        Ok(ClampResult {
            text,
            original_len: input.len(),
        })
    }
    // Non-test debug builds delegate directly to `core::str::from_utf8` to avoid
    // compiling unoptimized SIMD MIR/LLVM IR while keeping identical semantics.
    // The SIMD validator is exhaustively exercised in both `cargo test` (via
    // `#[cfg(test)]` unit tests below) and release builds.
    #[cfg(all(debug_assertions, not(test)))]
    {
        let text = core::str::from_utf8(input)?;
        let mut end = max_bytes.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        Ok(ClampResult {
            text: &text[..end],
            original_len: input.len(),
        })
    }
}

/// Returns the largest byte offset `<= index.min(input.len())` that lies on a
/// Unicode scalar value boundary in `input`.
///
/// Mirrors `str::floor_char_boundary` (stable and `const` since Rust 1.91) and
/// is available on Rust 1.85+. Runs in O(1) time (backing up at most 3 bytes)
/// without allocating. Use [`floor_char_boundary_utf8`] for bytes already known
/// to be valid UTF-8.
///
/// # Examples
///
/// ```
/// use strfence::floor_char_boundary;
///
/// assert_eq!(floor_char_boundary("café", 4), 3);
/// assert_eq!(floor_char_boundary("café", 5), 5);
/// assert_eq!(floor_char_boundary("🦀", 2), 0);
/// assert_eq!(floor_char_boundary("abc", usize::MAX), 3);
/// ```
#[must_use]
#[inline]
pub const fn floor_char_boundary(input: &str, index: usize) -> usize {
    floor_char_boundary_utf8(input.as_bytes(), index)
}

/// Returns the largest byte offset `<= index.min(valid_utf8.len())` that lies on
/// a Unicode scalar value boundary in `valid_utf8`.
///
/// The byte-slice form of [`floor_char_boundary`], for callers holding bytes they
/// already validated, such as a filled buffer prefix, that should not pay for a
/// second [`core::str::from_utf8`] scan. For valid UTF-8 it runs in O(1) time
/// (backing up at most 3 bytes).
///
/// Validity is the caller's responsibility and is not checked: on malformed input
/// the function still returns an offset `<= index.min(valid_utf8.len())` and never
/// panics, but that offset need not be a boundary and the back-up is not limited to
/// 3 bytes. Use [`truncate_utf8`] for untrusted bytes.
///
/// # Examples
///
/// ```
/// use strfence::floor_char_boundary_utf8;
///
/// assert_eq!(floor_char_boundary_utf8("café".as_bytes(), 4), 3);
/// assert_eq!(floor_char_boundary_utf8("café".as_bytes(), 5), 5);
/// assert_eq!(floor_char_boundary_utf8("🦀".as_bytes(), 2), 0);
/// assert_eq!(floor_char_boundary_utf8(b"abc", usize::MAX), 3);
/// ```
#[must_use]
#[inline]
pub const fn floor_char_boundary_utf8(valid_utf8: &[u8], index: usize) -> usize {
    if index >= valid_utf8.len() {
        return valid_utf8.len();
    }
    let mut end = index;
    while end > 0 && (valid_utf8[end] & 0xC0) == 0x80 {
        end -= 1;
    }
    end
}

/// Borrows the longest UTF-8 prefix of an already-validated `&str` of at most
/// `max_bytes` bytes.
///
/// Runs in O(1) time without re-validating `input`, allocating, or copying.
/// The prefix always ends at a Unicode scalar value boundary and preserves its
/// original bytes verbatim.
///
/// # Examples
///
/// ```
/// use strfence::truncate_str;
///
/// let clamped = truncate_str("error: café", 10);
/// assert_eq!(clamped.text(), "error: caf");
/// assert_eq!(clamped.original_len(), 12);
/// assert_eq!(clamped.dropped_bytes(), 2);
/// assert!(clamped.was_truncated());
/// ```
#[must_use]
#[inline]
pub fn truncate_str(input: &str, max_bytes: usize) -> ClampResult<'_> {
    let end = floor_char_boundary(input, max_bytes);
    ClampResult {
        text: &input[..end],
        original_len: input.len(),
    }
}

/// Borrows a UTF-8 prefix of `input` fitting within `max_bytes`, reserving
/// `suffix_bytes` only when truncation is required.
///
/// - When `input.len() <= max_bytes`, returns all of `input` with
///   [`ClampResult::was_truncated`] equal to `false` so the caller omits the
///   suffix.
/// - When `input.len() > max_bytes`, returns the longest scalar-boundary prefix
///   fitting within `max_bytes.saturating_sub(suffix_bytes)` with
///   [`ClampResult::was_truncated`] equal to `true`.
///
/// If `suffix_bytes > max_bytes` and `input.len() > max_bytes`, the retained
/// prefix is empty (`""`); callers enforcing a hard total ceiling should ensure
/// `suffix_bytes <= max_bytes` or fall back when the suffix alone cannot fit.
///
/// # Examples
///
/// ```
/// use strfence::clamp_str_for_suffix;
///
/// let suffix = "...";
/// // Fits without truncation: keep the whole string and omit the suffix.
/// let fit = clamp_str_for_suffix("hello", 5, suffix.len());
/// assert_eq!(fit.text(), "hello");
/// assert!(!fit.was_truncated());
///
/// // Exceeds the cap: reserve 3 bytes for "..." (4 bytes left for prefix),
/// // backing off before the 2-byte "é" so `prefix + suffix <= 7`.
/// let cut = clamp_str_for_suffix("café world", 7, suffix.len());
/// assert_eq!(cut.text(), "caf");
/// assert!(cut.was_truncated());
/// assert!(cut.text().len() + suffix.len() <= 7);
/// ```
#[must_use]
#[inline]
pub fn clamp_str_for_suffix(input: &str, max_bytes: usize, suffix_bytes: usize) -> ClampResult<'_> {
    if input.len() <= max_bytes {
        ClampResult {
            text: input,
            original_len: input.len(),
        }
    } else {
        clamp_str(input, max_bytes.saturating_sub(suffix_bytes))
    }
}

/// Validates `input` as strict UTF-8 and borrows a prefix fitting within
/// `max_bytes`, reserving `suffix_bytes` only when truncation occurs.
///
/// Like [`clamp_utf8`], this validates the entire input slice before returning.
///
/// # Errors
///
/// Returns the standard [`core::str::Utf8Error`] for the entire input slice,
/// even if invalid bytes appear beyond `max_bytes` or `max_bytes` is zero.
///
/// # Examples
///
/// ```
/// use strfence::clamp_utf8_for_suffix;
///
/// let res = clamp_utf8_for_suffix("café world".as_bytes(), 7, 3).unwrap();
/// assert_eq!(res.text(), "caf");
/// assert!(res.was_truncated());
///
/// let err = clamp_utf8_for_suffix(b"ok\xff", 1, 3).unwrap_err();
/// assert_eq!(err.valid_up_to(), 2);
/// ```
#[inline]
pub fn clamp_utf8_for_suffix(
    input: &[u8],
    max_bytes: usize,
    suffix_bytes: usize,
) -> Result<ClampResult<'_>, Utf8Error> {
    if input.len() <= max_bytes {
        clamp_utf8(input, max_bytes)
    } else {
        clamp_utf8(input, max_bytes.saturating_sub(suffix_bytes))
    }
}

/// Borrows the longest prefix of `input` containing at most `max_chars` Unicode
/// scalar values.
///
/// Runs in a single pass stopping at `max_chars` scalars without scanning the
/// discarded tail or allocating.
///
/// # Examples
///
/// ```
/// use strfence::clamp_str_chars;
///
/// let clamped = clamp_str_chars("aé€🦀z", 3);
/// assert_eq!(clamped.text(), "aé€");
/// assert_eq!(clamped.original_len(), 11);
/// assert!(clamped.was_truncated());
/// ```
#[must_use]
#[inline]
pub fn clamp_str_chars(input: &str, max_chars: usize) -> ClampResult<'_> {
    if input.len() <= max_chars {
        return ClampResult {
            text: input,
            original_len: input.len(),
        };
    }
    let end = match input.char_indices().nth(max_chars) {
        Some((idx, _)) => idx,
        None => input.len(),
    };
    ClampResult {
        text: &input[..end],
        original_len: input.len(),
    }
}

/// Borrows a UTF-8 prefix of `input` containing at most `max_chars` Unicode
/// scalar values, reserving `suffix_chars` scalars only when truncation is
/// required.
///
/// Runs in a single pass visiting at most `max_chars + 1` Unicode scalar values
/// (or in `O(1)` when `input.len() <= max_chars`) without scanning the
/// discarded tail or allocating.
///
/// - When `input` has at most `max_chars` Unicode scalar values, returns all of
///   `input` with [`ClampResult::was_truncated`] equal to `false` so the caller
///   omits the suffix.
/// - When `input` has more than `max_chars` Unicode scalar values, returns the
///   longest prefix containing at most `max_chars.saturating_sub(suffix_chars)`
///   Unicode scalar values with [`ClampResult::was_truncated`] equal to `true`.
///
/// If `suffix_chars > max_chars` and `input` exceeds `max_chars` scalars, the
/// retained prefix is empty (`""`) without panicking; callers enforcing a hard
/// total scalar ceiling should ensure `suffix_chars <= max_chars` or fall back
/// when the suffix alone cannot fit.
///
/// # Examples
///
/// ```
/// use strfence::clamp_str_chars_for_suffix;
///
/// // Fits within 5 scalars: keep the whole string and omit "...".
/// let fit = clamp_str_chars_for_suffix("aé€🦀z", 5, 3);
/// assert_eq!(fit.text(), "aé€🦀z");
/// assert!(!fit.was_truncated());
///
/// // Exceeds 4 scalars: reserve 3 scalars for "...", leaving 1 scalar.
/// let cut = clamp_str_chars_for_suffix("aé€🦀z", 4, 3);
/// assert_eq!(cut.text(), "a");
/// assert!(cut.was_truncated());
/// assert_eq!(cut.text().chars().count() + 3, 4);
///
/// // Does not panic when `suffix_chars > max_chars`.
/// let tiny = clamp_str_chars_for_suffix("hello", 2, 5);
/// assert_eq!(tiny.text(), "");
/// assert!(tiny.was_truncated());
/// ```
#[must_use]
#[inline]
pub fn clamp_str_chars_for_suffix(
    input: &str,
    max_chars: usize,
    suffix_chars: usize,
) -> ClampResult<'_> {
    if input.len() <= max_chars {
        return ClampResult {
            text: input,
            original_len: input.len(),
        };
    }
    let prefix_chars = max_chars.saturating_sub(suffix_chars);
    let mut prefix_end = 0_usize;
    for (seen, (idx, _)) in input.char_indices().enumerate() {
        if seen == prefix_chars {
            prefix_end = idx;
        }
        if seen == max_chars {
            return ClampResult {
                text: &input[..prefix_end],
                original_len: input.len(),
            };
        }
    }
    ClampResult {
        text: input,
        original_len: input.len(),
    }
}

/// Validates `input` as strict UTF-8 and borrows its longest prefix containing
/// at most `max_chars` Unicode scalar values.
///
/// Produces the exact same result as [`clamp_str_chars`] after validating the
/// entire input slice via [`clamp_utf8`], so the cost is proportional to
/// `input.len()` even when `max_chars` is small or zero.
///
/// # Errors
///
/// Returns the standard [`core::str::Utf8Error`] for the entire input slice,
/// even if invalid bytes appear beyond the `max_chars`-th scalar or `max_chars`
/// is zero.
///
/// # Examples
///
/// ```
/// use strfence::clamp_utf8_chars;
///
/// let clamped = clamp_utf8_chars("aé€🦀z".as_bytes(), 3).unwrap();
/// assert_eq!(clamped.text(), "aé€");
/// assert_eq!(clamped.original_len(), 11);
/// assert!(clamped.was_truncated());
///
/// let err = clamp_utf8_chars(b"ok\xff", 1).unwrap_err();
/// assert_eq!(err.valid_up_to(), 2);
/// ```
#[inline]
pub fn clamp_utf8_chars(input: &[u8], max_chars: usize) -> Result<ClampResult<'_>, Utf8Error> {
    clamp_utf8_chars_for_suffix(input, max_chars, 0)
}

/// Validates `input` as strict UTF-8 and borrows a prefix containing at most
/// `max_chars` Unicode scalar values, reserving `suffix_chars` scalars only when
/// truncation occurs.
///
/// Produces the exact same result as [`clamp_str_chars_for_suffix`] after
/// validating the entire input slice via [`clamp_utf8`], so the cost is
/// proportional to `input.len()` even when `max_chars` is small or zero.
///
/// # Errors
///
/// Returns the standard [`core::str::Utf8Error`] for the entire input slice,
/// even if invalid bytes appear beyond the `max_chars`-th scalar or `max_chars`
/// is zero.
///
/// # Examples
///
/// ```
/// use strfence::clamp_utf8_chars_for_suffix;
///
/// // Exceeds 4 scalars: reserve 3 scalars for "...", leaving 1 scalar.
/// let cut = clamp_utf8_chars_for_suffix("aé€🦀z".as_bytes(), 4, 3).unwrap();
/// assert_eq!(cut.text(), "a");
/// assert!(cut.was_truncated());
///
/// let err = clamp_utf8_chars_for_suffix(b"ok\xff", 1, 3).unwrap_err();
/// assert_eq!(err.valid_up_to(), 2);
/// ```
pub fn clamp_utf8_chars_for_suffix(
    input: &[u8],
    max_chars: usize,
    suffix_chars: usize,
) -> Result<ClampResult<'_>, Utf8Error> {
    // A UTF-8 scalar takes at most 4 bytes, so the first `max_chars` scalars lie within
    // `max_chars * 4` bytes, and an input longer than that holds more than `max_chars`
    // scalars, which makes truncation certain.
    let validated = clamp_utf8(input, max_chars.saturating_mul(4))?;
    let prefix = validated.text();
    let plan = if validated.was_truncated() {
        clamp_str_chars(prefix, max_chars.saturating_sub(suffix_chars))
    } else {
        clamp_str_chars_for_suffix(prefix, max_chars, suffix_chars)
    };
    Ok(ClampResult {
        text: plan.text(),
        original_len: input.len(),
    })
}

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

#[cfg(test)]
mod tests {
    use std::vec;
    use std::vec::Vec;

    use super::{
        PREFIX_FIRST_MAX_PREFIX_BYTES, PREFIX_FIRST_MIN_INPUT_BYTES, SIMD_ERROR_CHECK_STRIDE,
        clamp_utf8, is_valid_utf8_simd_non_ascii, is_valid_utf8_tail,
    };

    fn assert_simd_matches_std(input: &[u8], cap: usize) {
        let std_res = std::str::from_utf8(input);
        assert_eq!(
            is_valid_utf8_tail(input),
            std_res.is_ok(),
            "is_valid_utf8_tail mismatch for len={}",
            input.len()
        );
        assert_eq!(
            is_valid_utf8_simd_non_ascii(input, 0),
            std_res.is_ok(),
            "is_valid_utf8_simd_non_ascii mismatch for len={}",
            input.len()
        );
        match std_res {
            Ok(expected_text) => {
                let mut expected_end = cap.min(expected_text.len());
                while !expected_text.is_char_boundary(expected_end) {
                    expected_end -= 1;
                }
                let result = clamp_utf8(input, cap).unwrap();
                assert_eq!(result.text(), &expected_text[..expected_end], "cap {cap}");
                assert_eq!(result.text().as_ptr(), input.as_ptr(), "cap {cap}");
                assert_eq!(result.original_len(), input.len(), "cap {cap}");
                assert_eq!(
                    result.was_truncated(),
                    expected_end < input.len(),
                    "cap {cap}"
                );
            }
            Err(expected_err) => {
                let actual_err = clamp_utf8(input, cap).unwrap_err();
                assert_eq!(actual_err, expected_err, "cap {cap}, len {}", input.len());
                assert_eq!(actual_err.valid_up_to(), expected_err.valid_up_to());
                assert_eq!(actual_err.error_len(), expected_err.error_len());
            }
        }
    }

    #[test]
    fn simd_matches_std_on_boundary_unicode_scalars_and_alignments() {
        let mut boundary_scalars = Vec::new();
        let mut buf = [0_u8; 4];
        for range in [
            0x0000_u32..=0x00FF,
            0x07F0..=0x0810,
            0xD7F0..=0xD7FF,
            0xE000..=0xE010,
            0xFFF0..=0x1_0010,
            0x3_FFF0..=0x4_0010,
            0xF_FFF0..=0x10_0010,
            0x10_FFF0..=0x10_FFFF,
        ] {
            for code in range {
                if let Some(ch) = char::from_u32(code) {
                    boundary_scalars.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
            }
        }
        for pad in 0..=16 {
            let mut shifted = vec![b'a'; pad];
            shifted.extend_from_slice(&boundary_scalars);
            for cap in [0, pad, pad + 1, 16, 64, shifted.len() - 1, shifted.len()] {
                assert_simd_matches_std(&shifted, cap);
            }
        }
    }

    #[test]
    fn simd_matches_std_on_all_1byte_and_2byte_sequences() {
        for b0 in 0_u8..=255 {
            let one = [b0];
            assert_simd_matches_std(&one, 0);
            assert_simd_matches_std(&one, 1);
            for b1 in 0_u8..=255 {
                let two = [b0, b1];
                assert_simd_matches_std(&two, 0);
                assert_simd_matches_std(&two, 1);
                assert_simd_matches_std(&two, 2);
            }
        }
    }

    #[test]
    fn simd_rejects_overlongs_surrogates_out_of_range_and_truncated_tails() {
        let mut scratch = vec![b'a'; 64];

        for b0 in 0xC0_u8..=0xC1 {
            for b1 in 0x80_u8..=0xBF {
                let seq = [b0, b1];
                assert_simd_matches_std(&seq, 0);
                scratch.truncate(64);
                scratch.extend_from_slice(&seq);
                assert_simd_matches_std(&scratch, 0);
            }
        }
        for b1 in 0x80_u8..=0x9F {
            for b2 in 0x80_u8..=0xBF {
                let seq = [0xE0, b1, b2];
                assert_simd_matches_std(&seq, 0);
                scratch.truncate(64);
                scratch.extend_from_slice(&seq);
                assert_simd_matches_std(&scratch, 0);
            }
        }
        for b1 in 0xA0_u8..=0xBF {
            for b2 in 0x80_u8..=0xBF {
                let seq = [0xED, b1, b2];
                assert_simd_matches_std(&seq, 0);
                scratch.truncate(64);
                scratch.extend_from_slice(&seq);
                assert_simd_matches_std(&scratch, 0);
            }
        }
        for b1 in 0x80_u8..=0x8F {
            for b2 in [0x80_u8, 0x9F, 0xBF] {
                for b3 in [0x80_u8, 0x9F, 0xBF] {
                    let seq = [0xF0, b1, b2, b3];
                    assert_simd_matches_std(&seq, 0);
                    scratch.truncate(64);
                    scratch.extend_from_slice(&seq);
                    assert_simd_matches_std(&scratch, 0);
                }
            }
        }
        for b1 in 0x90_u8..=0xBF {
            for b2 in [0x80_u8, 0x9F, 0xBF] {
                for b3 in [0x80_u8, 0xBF] {
                    let seq = [0xF4, b1, b2, b3];
                    assert_simd_matches_std(&seq, 0);
                    scratch.truncate(64);
                    scratch.extend_from_slice(&seq);
                    assert_simd_matches_std(&scratch, 0);
                }
            }
        }
        for b0 in 0xF5_u8..=0xFF {
            for b1 in [0x00_u8, 0x80, 0xBF, 0xFF] {
                let seq = [b0, b1, 0x80, 0x80];
                assert_simd_matches_std(&seq, 0);
                scratch.truncate(64);
                scratch.extend_from_slice(&seq);
                assert_simd_matches_std(&scratch, 0);
            }
        }
        for b0 in 0xC2_u8..=0xF4 {
            scratch.truncate(64);
            scratch.push(b0);
            assert_simd_matches_std(&scratch, 0);
            assert_simd_matches_std(&scratch, 64);
        }
        for (b0_range, b1_range) in [
            (0xE0_u8..=0xE0, 0xA0_u8..=0xBF),
            (0xE1..=0xEC, 0x80..=0xBF),
            (0xED..=0xED, 0x80..=0x9F),
            (0xEE..=0xEF, 0x80..=0xBF),
            (0xF0..=0xF0, 0x90..=0xBF),
            (0xF1..=0xF3, 0x80..=0xBF),
            (0xF4..=0xF4, 0x80..=0x8F),
        ] {
            for b0 in b0_range {
                for b1 in b1_range.clone() {
                    scratch.truncate(64);
                    scratch.extend_from_slice(&[b0, b1]);
                    assert_simd_matches_std(&scratch, 0);
                    if b0 >= 0xF0 {
                        scratch.truncate(64);
                        scratch.extend_from_slice(&[b0, b1, 0x80]);
                        assert_simd_matches_std(&scratch, 0);
                    }
                }
            }
        }
    }

    #[test]
    fn simd_matches_std_across_chunk_and_error_checkpoint_boundaries() {
        let invalid_patterns: &[&[u8]] = &[
            b"\x80",
            b"\xC0\x80",
            b"\xE0\x80\x80",
            b"\xED\xA0\x80",
            b"\xF0\x80\x80\x80",
            b"\xF4\x90\x80\x80",
            b"\xFF",
            b"\xE2\x82",
            b"\xF0\x9F\xA6",
        ];

        // 1. Small chunk boundaries (0..=72) with ASCII and multi-byte prefixes.
        let mut input = Vec::with_capacity(256);
        for &bad in invalid_patterns {
            for offset in [0_usize, 1, 2, 3, 14, 15, 16, 17, 31, 32, 62, 63, 64, 65, 72] {
                for suffix_len in [0_usize, 1, 16, 64] {
                    input.clear();
                    input.resize(offset, b'a');
                    input.extend_from_slice(bad);
                    input.resize(input.len() + suffix_len, b'z');
                    assert_simd_matches_std(&input, 0);
                    assert_simd_matches_std(&input, offset);
                }
            }
        }

        // 2. Outer error-checkpoint stride boundaries (2 KiB, 4 KiB) with both ASCII and
        // dense multi-byte payloads, testing exact `rem == 0` and `rem > 0` endings.
        let diag_block = "error: café 日本語 🦀 │─╭╰ € β\n";
        let mut mb_buf = Vec::new();
        while mb_buf.len() < SIMD_ERROR_CHECK_STRIDE * 3 + 128 {
            mb_buf.extend_from_slice(diag_block.as_bytes());
        }
        assert_simd_matches_std(&mb_buf, 0);
        assert_simd_matches_std(&mb_buf, 4096);

        let stride = SIMD_ERROR_CHECK_STRIDE;
        let check_offsets = [
            0,
            1,
            15,
            16,
            17,
            63,
            64,
            65,
            stride - 64,
            stride - 3,
            stride - 1,
            stride,
            stride + 1,
            stride + 16,
            stride + 64,
            stride * 2 - 1,
            stride * 2,
            stride * 2 + 17,
            mb_buf.len() - 4,
            mb_buf.len() - 1,
        ];
        for &off in &check_offsets {
            let mut corrupted_mb = mb_buf.clone();
            corrupted_mb[off] = 0xFF;
            for cap in [0, 64, 2039, 4091] {
                assert_simd_matches_std(&corrupted_mb, cap);
            }

            let mut corrupted_ascii = vec![b'a'; stride * 3];
            let ascii_off = off.min(corrupted_ascii.len() - 1);
            corrupted_ascii[ascii_off] = 0xFF;
            for cap in [0, 2039, 4091] {
                assert_simd_matches_std(&corrupted_ascii, cap);
            }
        }
    }

    #[test]
    fn prefix_first_and_truncated_split_boundary_match_std_exact_error() {
        // Every valid 1..=3 byte incomplete UTF-8 prefix placed immediately before `end`
        // (so `std::str::from_utf8(prefix)` yields `error_len() == None`), followed by every
        // non-continuation byte `next_b` at `input[end]`, must still report the exact
        // `Some(k)` error length from `std::str::from_utf8(input)` on both small and large inputs.
        let incomplete_prefixes: &[&[u8]] = &[
            b"\xC2",
            b"\xDF",
            b"\xE0",
            b"\xE0\xA0",
            b"\xE2",
            b"\xE2\x82",
            b"\xED",
            b"\xED\x9F",
            b"\xF0",
            b"\xF0\x90",
            b"\xF0\x90\x80",
            b"\xF4",
            b"\xF4\x8F",
            b"\xF4\x8F\xBF",
        ];

        let mut small = Vec::with_capacity(64);
        for &incomplete in incomplete_prefixes {
            for next_b in [0x00_u8, b'A', 0x7F, 0xC0, 0xC2, 0xE0, 0xF0, 0xFF] {
                small.clear();
                small.extend_from_slice(b"abc");
                small.extend_from_slice(incomplete);
                let split_at = small.len();
                small.push(next_b);
                small.extend_from_slice(b"tail");
                assert_simd_matches_std(&small, split_at);
                assert_simd_matches_std(&small, split_at + 1);
                assert_simd_matches_std(&small, 0);
            }
        }

        // Large-slice threshold (`PREFIX_FIRST_MIN_INPUT_BYTES` +/- 1) with `end` around
        // `PREFIX_FIRST_MAX_PREFIX_BYTES` +/- 1, covering valid, early-invalid, split-truncated,
        // mid-invalid, and late-invalid cases.
        for total_len in [
            PREFIX_FIRST_MIN_INPUT_BYTES - 1,
            PREFIX_FIRST_MIN_INPUT_BYTES,
            PREFIX_FIRST_MIN_INPUT_BYTES + 1,
        ] {
            let valid = vec![b'a'; total_len];
            for cap in [
                0,
                1,
                2,
                3,
                PREFIX_FIRST_MAX_PREFIX_BYTES - 1,
                PREFIX_FIRST_MAX_PREFIX_BYTES,
                PREFIX_FIRST_MAX_PREFIX_BYTES + 1,
                total_len,
                usize::MAX,
            ] {
                assert_simd_matches_std(&valid, cap);
            }

            // Truncated 3-byte sequence ending right at `cap` (followed by ASCII at `cap`).
            for cap in [
                2,
                3,
                PREFIX_FIRST_MAX_PREFIX_BYTES - 1,
                PREFIX_FIRST_MAX_PREFIX_BYTES,
                PREFIX_FIRST_MAX_PREFIX_BYTES + 1,
            ] {
                let mut split_bad = valid.clone();
                split_bad[cap - 2] = 0xE2;
                split_bad[cap - 1] = 0x82;
                assert_simd_matches_std(&split_bad, cap);
            }

            // Invalid byte at start, inside prefix, right at boundary, mid, and end.
            for bad_off in [
                0,
                1,
                64,
                PREFIX_FIRST_MAX_PREFIX_BYTES - 1,
                PREFIX_FIRST_MAX_PREFIX_BYTES,
                PREFIX_FIRST_MAX_PREFIX_BYTES + 1,
                total_len / 2,
                total_len - 1,
            ] {
                let mut bad = valid.clone();
                bad[bad_off] = 0xFF;
                for cap in [
                    0,
                    1,
                    PREFIX_FIRST_MAX_PREFIX_BYTES - 1,
                    PREFIX_FIRST_MAX_PREFIX_BYTES,
                    PREFIX_FIRST_MAX_PREFIX_BYTES + 1,
                ] {
                    assert_simd_matches_std(&bad, cap);
                }
            }
        }

        // Direct defensive check: `is_valid_utf8_simd_non_ascii` never panics even if
        // invoked with boundary or out-of-range starting indices.
        assert!(!is_valid_utf8_simd_non_ascii(b"", 3));
        assert!(!is_valid_utf8_simd_non_ascii(b"ab", 3));
        assert!(is_valid_utf8_simd_non_ascii(b"abc", 3));
        assert!(!is_valid_utf8_simd_non_ascii(b"abc", 4));
        assert!(!is_valid_utf8_simd_non_ascii(b"abc", usize::MAX));
    }
}

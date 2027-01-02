//! Zero-allocation line- and word-boundary preview clamping for UTF-8 strings and byte slices.
//!
//! Raw byte truncation ([`crate::truncate_str`], [`crate::truncate_utf8`])
//! guarantees valid Unicode scalar boundaries, but human-readable diagnostics,
//! logs, and UI previews often read better when they stop cleanly at a line or
//! word boundary instead of cutting mid-line or mid-word.
//!
//! This `#![no_std]`, `#![forbid(unsafe_code)]`, zero-allocation module
//! provides two boundary-aware preview families returning [`crate::ClampResult`]:
//!
//! - **Line-boundary previews:** [`clamp_str_lines`],
//!   [`clamp_str_lines_for_suffix`], [`clamp_utf8_lines`],
//!   [`clamp_utf8_lines_for_suffix`], [`clamp_str_max_lines`],
//!   [`clamp_str_max_lines_for_suffix`], [`clamp_utf8_max_lines`], and
//!   [`clamp_utf8_max_lines_for_suffix`] recognize both LF (`\n`) and CRLF
//!   (`\r\n`) endings without ever leaving an orphan `\r` when a byte budget
//!   lands between `\r` and `\n`.
//! - **Word-boundary previews:** [`clamp_str_words`],
//!   [`clamp_str_words_for_suffix`], [`clamp_utf8_words`], and
//!   [`clamp_utf8_words_for_suffix`] break cleanly on Unicode whitespace
//!   ([`char::is_whitespace`]), trim trailing whitespace at the break, and fall
//!   back to a Unicode scalar boundary when a single token exceeds the budget.
//!
//! All `clamp_utf8_*` functions validate the entire input slice via
//! [`crate::clamp_utf8`], matching [`core::str::from_utf8`] errors even beyond
//! the byte cap.
//!
//! # Line separators
//!
//! The line family ends a line only at LF or CRLF, exactly like
//! [`str::lines`]. `U+2028`, `U+2029`, NEL (`U+0085`), and a bare `\r` are
//! ordinary characters to it: they stay inside a kept line and do not count
//! towards `max_lines`, although some terminals, editors, and JavaScript
//! parsers break or overwrite the line there. Before untrusted text goes to a
//! single-line log, check the preview with [`crate::hygiene`]:
//! [`contains_line_separator_control`](crate::hygiene::contains_line_separator_control)
//! finds `U+2028` and `U+2029`, [`contains_bare_cr`](crate::hygiene::contains_bare_cr)
//! a bare `\r`, and
//! [`contains_unsafe_display_control`](crate::hygiene::contains_unsafe_display_control)
//! NEL among other terminal controls.
//!
//! The word family does break on all four, because they are Unicode whitespace.
//!
//! # Examples
//!
//! ```
//! use strfence::preview::{clamp_str_lines, clamp_str_words};
//!
//! let lines = clamp_str_lines("line 1\r\nline 2\r\nline 3", 12);
//! assert_eq!(lines.text(), "line 1");
//! assert!(lines.was_truncated());
//!
//! let words = clamp_str_words("zero allocation utf8 preview", 18);
//! assert_eq!(words.text(), "zero allocation");
//! assert!(words.was_truncated());
//! ```

use core::str::Utf8Error;

use crate::{ClampResult, clamp_utf8, floor_char_boundary};

#[inline]
const fn strip_preceding_cr(bytes: &[u8], nl_pos: usize) -> usize {
    if nl_pos > 0 && bytes[nl_pos - 1] == b'\r' {
        nl_pos - 1
    } else {
        nl_pos
    }
}

#[inline]
const fn line_end_or_limit(bytes: &[u8], limit: usize, last_nl: Option<usize>) -> usize {
    if let Some(pos) = last_nl {
        let line_end = strip_preceding_cr(bytes, pos);
        if line_end > 0 {
            return line_end;
        }
    }
    limit
}

#[inline]
fn finish_line_clamp(bytes: &[u8], limit: usize, last_nl: Option<usize>) -> usize {
    let rest = &bytes[limit..];
    if rest.first() == Some(&b'\n') {
        return strip_preceding_cr(bytes, limit);
    }
    if rest.starts_with(b"\r\n") {
        return limit;
    }
    line_end_or_limit(bytes, limit, last_nl)
}

/// Returns the byte cap that validates a line-capped input while keeping every
/// byte its clamp can look at: one scalar past `max_bytes` decides both whether
/// the input is longer and whether a line terminator follows the cut.
#[inline]
const fn max_lines_raw_cap(max_lines: usize, max_bytes: usize) -> usize {
    if max_lines == 0 || max_bytes == 0 {
        0
    } else {
        max_bytes.saturating_add(4)
    }
}

/// Borrows the longest whole-line UTF-8 prefix of `input` fitting within
/// `max_bytes`.
///
/// Recognizes both LF (`\n`) and CRLF (`\r\n`) line endings in a single
/// `O(max_bytes)` pass without allocating:
///
/// - When `input.len() <= max_bytes`, returns all of `input` verbatim with
///   [`ClampResult::was_truncated`] equal to `false`.
/// - When `max_bytes == 0` or the first Unicode scalar exceeds `max_bytes`,
///   returns an empty slice (`""`).
/// - When the byte cap lands immediately before `\n` or `\r\n`, keeps the
///   complete line(s) up to that terminator. If the cap lands directly between
///   `\r` and `\n` of a `\r\n` terminator, backs up by one byte so no orphan
///   bare `\r` is left behind.
/// - Otherwise backs up to the last `\n` within the cap (also stripping an
///   immediately preceding `\r` for `\r\n`). If that boundary yields a
///   non-empty prefix, returns it; otherwise (when the first line alone exceeds
///   `max_bytes`, or when the only newline within the cap is a leading empty
///   line) falls back cleanly to [`floor_char_boundary`].
///
/// Only LF and CRLF end a line: other separators such as `U+2028` are kept
/// verbatim (see [`crate::preview`](self#line-separators)).
///
/// # Examples
///
/// ```
/// use strfence::preview::clamp_str_lines;
///
/// // Cap lands mid-line on line 2 -> backs up to the end of line 1.
/// let res = clamp_str_lines("alpha\r\nbeta\r\ngamma", 9);
/// assert_eq!(res.text(), "alpha");
/// assert!(res.was_truncated());
///
/// // Cap lands between `\r` and `\n` -> backs up before `\r` (no orphan CR).
/// let crlf = clamp_str_lines("alpha\r\nbeta", 6);
/// assert_eq!(crlf.text(), "alpha");
/// assert!(crlf.was_truncated());
///
/// // Oversized first line falls back to a Unicode scalar boundary.
/// let fallback = clamp_str_lines("café-long-line", 4);
/// assert_eq!(fallback.text(), "caf");
/// assert!(fallback.was_truncated());
/// ```
#[must_use]
pub fn clamp_str_lines(input: &str, max_bytes: usize) -> ClampResult<'_> {
    if input.len() <= max_bytes {
        return ClampResult {
            text: input,
            original_len: input.len(),
        };
    }

    let limit = floor_char_boundary(input, max_bytes);
    if limit == 0 {
        return ClampResult {
            text: &input[..0],
            original_len: input.len(),
        };
    }

    let bytes = input.as_bytes();
    let rest = &bytes[limit..];
    if rest.first() == Some(&b'\n') {
        let end = strip_preceding_cr(bytes, limit);
        return ClampResult {
            text: &input[..end],
            original_len: input.len(),
        };
    }
    if rest.starts_with(b"\r\n") {
        return ClampResult {
            text: &input[..limit],
            original_len: input.len(),
        };
    }

    let last_nl = bytes[..limit].iter().rposition(|&b| b == b'\n');
    let end = line_end_or_limit(bytes, limit, last_nl);
    ClampResult {
        text: &input[..end],
        original_len: input.len(),
    }
}

/// Borrows a line-boundary UTF-8 prefix of `input` fitting within `max_bytes`,
/// reserving `suffix_bytes` only when truncation is required.
///
/// - When `input.len() <= max_bytes`, returns all of `input` verbatim with
///   [`ClampResult::was_truncated`] equal to `false` so the caller omits the
///   suffix.
/// - When `input.len() > max_bytes`, delegates to [`clamp_str_lines`] with
///   budget `max_bytes.saturating_sub(suffix_bytes)` while preserving
///   [`ClampResult::original_len`] as `input.len()`.
///
/// If `suffix_bytes > max_bytes` and truncation occurs, returns an empty slice
/// (`""`) without panicking.
///
/// Only LF and CRLF end a line: other separators such as `U+2028` are kept
/// verbatim (see [`crate::preview`](self#line-separators)).
///
/// # Examples
///
/// ```
/// use strfence::preview::clamp_str_lines_for_suffix;
///
/// let suffix = "\n...";
/// // Fits without truncation: keep input verbatim and omit the suffix.
/// let fit = clamp_str_lines_for_suffix("one\ntwo", 7, suffix.len());
/// assert_eq!(fit.text(), "one\ntwo");
/// assert!(!fit.was_truncated());
///
/// // Truncation required: reserve 4 bytes for suffix, leaving 6 bytes -> "one".
/// let cut = clamp_str_lines_for_suffix("one\ntwo\nthree", 10, suffix.len());
/// assert_eq!(cut.text(), "one");
/// assert!(cut.was_truncated());
/// assert!(cut.text().len() + suffix.len() <= 10);
/// ```
#[must_use]
#[inline]
pub fn clamp_str_lines_for_suffix(
    input: &str,
    max_bytes: usize,
    suffix_bytes: usize,
) -> ClampResult<'_> {
    if input.len() <= max_bytes {
        ClampResult {
            text: input,
            original_len: input.len(),
        }
    } else {
        clamp_str_lines(input, max_bytes.saturating_sub(suffix_bytes))
    }
}

/// Validates `input` as full-slice strict UTF-8 and borrows a line-boundary
/// prefix fitting within `max_bytes`.
///
/// Produces the exact same result as [`clamp_str_lines`] after validating the
/// full byte slice via [`crate::clamp_utf8`].
///
/// Only LF and CRLF end a line: other separators such as `U+2028` are kept
/// verbatim (see [`crate::preview`](self#line-separators)).
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice,
/// matching [`core::str::from_utf8`], even when malformed bytes appear beyond
/// `max_bytes` or `max_bytes` is zero.
///
/// # Examples
///
/// ```
/// use strfence::preview::clamp_utf8_lines;
///
/// let ok = clamp_utf8_lines(b"first\r\nsecond\r\nthird", 10).unwrap();
/// assert_eq!(ok.text(), "first");
/// assert!(ok.was_truncated());
///
/// let err = clamp_utf8_lines(b"first\nsecond\xff", 5).unwrap_err();
/// assert_eq!(err.valid_up_to(), 12);
/// assert_eq!(err.error_len(), Some(1));
/// ```
pub fn clamp_utf8_lines(input: &[u8], max_bytes: usize) -> Result<ClampResult<'_>, Utf8Error> {
    if max_bytes == 0 {
        let empty = clamp_utf8(input, 0)?;
        return Ok(ClampResult {
            text: empty.text(),
            original_len: input.len(),
        });
    }
    let validated = clamp_utf8(input, max_bytes.saturating_add(4))?;
    let res = clamp_str_lines(validated.text(), max_bytes);
    Ok(ClampResult {
        text: res.text(),
        original_len: input.len(),
    })
}

/// Validates `input` as full-slice strict UTF-8 and borrows a line-boundary
/// prefix fitting within `max_bytes`, reserving `suffix_bytes` only when
/// truncation occurs.
///
/// Only LF and CRLF end a line: other separators such as `U+2028` are kept
/// verbatim (see [`crate::preview`](self#line-separators)).
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice,
/// matching [`core::str::from_utf8`], even when malformed bytes appear beyond
/// `max_bytes` or `max_bytes` is zero.
///
/// # Examples
///
/// ```
/// use strfence::preview::clamp_utf8_lines_for_suffix;
///
/// let res = clamp_utf8_lines_for_suffix(b"one\ntwo\nthree", 10, 4).unwrap();
/// assert_eq!(res.text(), "one");
/// assert!(res.was_truncated());
/// ```
#[inline]
pub fn clamp_utf8_lines_for_suffix(
    input: &[u8],
    max_bytes: usize,
    suffix_bytes: usize,
) -> Result<ClampResult<'_>, Utf8Error> {
    if input.len() <= max_bytes {
        clamp_utf8(input, max_bytes)
    } else {
        clamp_utf8_lines(input, max_bytes.saturating_sub(suffix_bytes))
    }
}

/// Borrows a UTF-8 prefix of `input` bounded by both line count (`<= max_lines`)
/// and byte count (`<= max_bytes`) in a single pass.
///
/// Recognizes both LF (`\n`) and CRLF (`\r\n`) line endings without
/// allocating:
///
/// - When `max_lines == 0`, `max_bytes == 0`, or the first Unicode scalar
///   exceeds `max_bytes`, returns an empty slice (`""`).
/// - When `input` contains at most `max_lines` lines (matching
///   `str::lines().count()`, where a final trailing `\n` or `\r\n` terminates
///   the last line rather than starting an extra line) and at most `max_bytes`
///   bytes, returns all of `input` verbatim with [`ClampResult::was_truncated`]
///   equal to `false`.
/// - When the line count exceeds `max_lines` within `max_bytes`, cuts
///   immediately before the `max_lines`-th `\n` (and its preceding `\r` for
///   `\r\n`).
/// - When `max_bytes` is exceeded before `max_lines` lines complete, applies
///   the same whole-line boundary and scalar fallback rules as
///   [`clamp_str_lines`].
///
/// Only LF and CRLF end a line: other separators such as `U+2028` are kept
/// verbatim (see [`crate::preview`](self#line-separators)).
///
/// # Examples
///
/// ```
/// use strfence::preview::clamp_str_max_lines;
///
/// // Line cap wins over byte cap.
/// let by_lines = clamp_str_max_lines("a\r\nb\r\nc", 2, 100);
/// assert_eq!(by_lines.text(), "a\r\nb");
/// assert!(by_lines.was_truncated());
///
/// // Byte cap wins over line cap.
/// let by_bytes = clamp_str_max_lines("alpha\nbeta\ngamma", 10, 8);
/// assert_eq!(by_bytes.text(), "alpha");
/// assert!(by_bytes.was_truncated());
/// ```
#[must_use]
pub fn clamp_str_max_lines(input: &str, max_lines: usize, max_bytes: usize) -> ClampResult<'_> {
    if max_lines == 0 || max_bytes == 0 {
        return ClampResult {
            text: &input[..0],
            original_len: input.len(),
        };
    }

    let limit = floor_char_boundary(input, max_bytes);
    if limit == 0 {
        return ClampResult {
            text: &input[..0],
            original_len: input.len(),
        };
    }

    let bytes = input.as_bytes();
    let mut lines = 0_usize;
    let mut last_nl: Option<usize> = None;

    for (pos, &b) in bytes[..limit].iter().enumerate() {
        if b == b'\n' {
            lines += 1;
            if lines == max_lines {
                if pos + 1 < bytes.len() {
                    let end = strip_preceding_cr(bytes, pos);
                    return ClampResult {
                        text: &input[..end],
                        original_len: input.len(),
                    };
                }
                return ClampResult {
                    text: input,
                    original_len: input.len(),
                };
            }
            last_nl = Some(pos);
        }
    }

    if bytes.len() <= max_bytes {
        return ClampResult {
            text: input,
            original_len: input.len(),
        };
    }

    let end = finish_line_clamp(bytes, limit, last_nl);
    ClampResult {
        text: &input[..end],
        original_len: input.len(),
    }
}

/// Validates `input` as full-slice strict UTF-8 and borrows a prefix bounded by
/// both line count (`<= max_lines`) and byte count (`<= max_bytes`).
///
/// Produces the exact same result as [`clamp_str_max_lines`] after validating
/// the entire byte slice via [`crate::clamp_utf8`].
///
/// Only LF and CRLF end a line: other separators such as `U+2028` are kept
/// verbatim (see [`crate::preview`](self#line-separators)).
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice,
/// matching [`core::str::from_utf8`], even when malformed bytes appear beyond
/// `max_lines` or `max_bytes`, or when either limit is zero.
///
/// # Examples
///
/// ```
/// use strfence::preview::clamp_utf8_max_lines;
///
/// let ok = clamp_utf8_max_lines(b"one\ntwo\nthree", 2, 64).unwrap();
/// assert_eq!(ok.text(), "one\ntwo");
/// assert!(ok.was_truncated());
///
/// let err = clamp_utf8_max_lines(b"one\ntwo\xff", 0, 0).unwrap_err();
/// assert_eq!(err.valid_up_to(), 7);
/// assert_eq!(err.error_len(), Some(1));
/// ```
pub fn clamp_utf8_max_lines(
    input: &[u8],
    max_lines: usize,
    max_bytes: usize,
) -> Result<ClampResult<'_>, Utf8Error> {
    let validated = clamp_utf8(input, max_lines_raw_cap(max_lines, max_bytes))?;
    let res = clamp_str_max_lines(validated.text(), max_lines, max_bytes);
    Ok(ClampResult {
        text: res.text(),
        original_len: input.len(),
    })
}

/// Borrows a UTF-8 prefix of `input` bounded by both line count (`<= max_lines`)
/// and byte count (`<= max_bytes`), reserving `suffix_bytes` only when
/// truncation is required.
///
/// Whether `input` fits is decided by the line cap as well as the byte cap:
///
/// - When `input` is empty, or has at most `max_lines` lines and at most
///   `max_bytes` bytes, returns all of `input` verbatim with
///   [`ClampResult::was_truncated`] equal to `false` so the caller omits the
///   suffix.
/// - Otherwise delegates to [`clamp_str_max_lines`] with the same `max_lines`
///   and budget `max_bytes.saturating_sub(suffix_bytes)`, so
///   `text().len() + suffix_bytes <= max_bytes` whenever
///   `suffix_bytes <= max_bytes`. This includes input that fits the byte cap but
///   has too many lines.
///
/// If `suffix_bytes > max_bytes` and truncation occurs, returns an empty slice
/// (`""`) without panicking. The suffix is not counted against `max_lines`: a
/// suffix such as `"\n..."` adds a line of its own.
///
/// Only LF and CRLF end a line: other separators such as `U+2028` are kept
/// verbatim (see [`crate::preview`](self#line-separators)).
///
/// # Examples
///
/// ```
/// use strfence::preview::clamp_str_max_lines_for_suffix;
///
/// let suffix = "...";
/// // Two lines and 7 bytes both fit: keep input verbatim and omit "...".
/// let fit = clamp_str_max_lines_for_suffix("one\ntwo", 2, 7, suffix.len());
/// assert_eq!(fit.text(), "one\ntwo");
/// assert!(!fit.was_truncated());
///
/// // The third line exceeds the line cap although all 13 bytes fit the byte cap.
/// let by_lines = clamp_str_max_lines_for_suffix("one\ntwo\nthree", 2, 13, suffix.len());
/// assert_eq!(by_lines.text(), "one\ntwo");
/// assert!(by_lines.was_truncated());
///
/// // Reserving 3 of 8 bytes leaves 5, which only the first line fits whole.
/// let by_bytes = clamp_str_max_lines_for_suffix("one\ntwo\nthree", 2, 8, suffix.len());
/// assert_eq!(by_bytes.text(), "one");
/// assert!(by_bytes.text().len() + suffix.len() <= 8);
/// ```
#[must_use]
#[inline]
pub fn clamp_str_max_lines_for_suffix(
    input: &str,
    max_lines: usize,
    max_bytes: usize,
    suffix_bytes: usize,
) -> ClampResult<'_> {
    let plain = clamp_str_max_lines(input, max_lines, max_bytes);
    if plain.was_truncated() {
        clamp_str_max_lines(input, max_lines, max_bytes.saturating_sub(suffix_bytes))
    } else {
        plain
    }
}

/// Validates `input` as full-slice strict UTF-8 and borrows a prefix bounded by
/// both line count (`<= max_lines`) and byte count (`<= max_bytes`), reserving
/// `suffix_bytes` only when truncation occurs.
///
/// Produces the exact same result as [`clamp_str_max_lines_for_suffix`] after
/// validating the entire byte slice once via [`crate::clamp_utf8`].
///
/// Only LF and CRLF end a line: other separators such as `U+2028` are kept
/// verbatim (see [`crate::preview`](self#line-separators)).
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice,
/// matching [`core::str::from_utf8`], even when malformed bytes appear beyond
/// `max_lines` or `max_bytes`, or when either limit is zero.
///
/// # Examples
///
/// ```
/// use strfence::preview::clamp_utf8_max_lines_for_suffix;
///
/// let cut = clamp_utf8_max_lines_for_suffix(b"one\ntwo\nthree", 2, 64, 3).unwrap();
/// assert_eq!(cut.text(), "one\ntwo");
/// assert_eq!(cut.original_len(), 13);
/// assert!(cut.was_truncated());
///
/// let err = clamp_utf8_max_lines_for_suffix(b"one\ntwo\xff", 1, 2, 3).unwrap_err();
/// assert_eq!(err.valid_up_to(), 7);
/// ```
pub fn clamp_utf8_max_lines_for_suffix(
    input: &[u8],
    max_lines: usize,
    max_bytes: usize,
    suffix_bytes: usize,
) -> Result<ClampResult<'_>, Utf8Error> {
    let validated = clamp_utf8(input, max_lines_raw_cap(max_lines, max_bytes))?;
    let res = clamp_str_max_lines_for_suffix(validated.text(), max_lines, max_bytes, suffix_bytes);
    Ok(ClampResult {
        text: res.text(),
        original_len: input.len(),
    })
}

/// Borrows the longest word-boundary UTF-8 prefix of `input` fitting within
/// `max_bytes`.
///
/// Uses Unicode whitespace ([`char::is_whitespace`]) to locate word boundaries
/// in a single `O(max_bytes)` pass without allocating:
///
/// - When `input.len() <= max_bytes`, returns all of `input` verbatim with
///   [`ClampResult::was_truncated`] equal to `false`.
/// - When `max_bytes == 0` or the first Unicode scalar exceeds `max_bytes`,
///   returns an empty slice (`""`).
/// - When the scalar-clamped prefix ends immediately before whitespace, trims
///   any trailing whitespace from the prefix and returns it if non-empty.
/// - Otherwise (when the cap lands inside a word), scans backward for the last
///   whitespace scalar within the cap and trims any contiguous whitespace
///   preceding it; if the resulting prefix is non-empty, returns it.
/// - When no non-empty word boundary exists within the cap (for example, a
///   single token exceeding `max_bytes` or only leading whitespace before a
///   long token), falls back cleanly to [`floor_char_boundary`].
///
/// # Examples
///
/// ```
/// use strfence::preview::clamp_str_words;
///
/// let res = clamp_str_words("café latte espresso", 10);
/// assert_eq!(res.text(), "café");
/// assert!(res.was_truncated());
///
/// // Single oversized token falls back to a Unicode scalar boundary.
/// let token = clamp_str_words("café-token", 4);
/// assert_eq!(token.text(), "caf");
/// assert!(token.was_truncated());
/// ```
#[must_use]
pub fn clamp_str_words(input: &str, max_bytes: usize) -> ClampResult<'_> {
    if input.len() <= max_bytes {
        return ClampResult {
            text: input,
            original_len: input.len(),
        };
    }

    let limit = floor_char_boundary(input, max_bytes);
    if limit == 0 {
        return ClampResult {
            text: &input[..0],
            original_len: input.len(),
        };
    }

    let prefix = &input[..limit];
    let next_is_ws = input[limit..]
        .chars()
        .next()
        .is_some_and(char::is_whitespace);

    let text = if next_is_ws {
        let trimmed = prefix.trim_end();
        if trimmed.is_empty() { prefix } else { trimmed }
    } else if let Some(ws_idx) = prefix.rfind(char::is_whitespace) {
        let trimmed = prefix[..ws_idx].trim_end();
        if trimmed.is_empty() { prefix } else { trimmed }
    } else {
        prefix
    };

    ClampResult {
        text,
        original_len: input.len(),
    }
}

/// Borrows a word-boundary UTF-8 prefix of `input` fitting within `max_bytes`,
/// reserving `suffix_bytes` only when truncation is required.
///
/// - When `input.len() <= max_bytes`, returns all of `input` verbatim with
///   [`ClampResult::was_truncated`] equal to `false` so the caller omits the
///   suffix.
/// - When `input.len() > max_bytes`, delegates to [`clamp_str_words`] with
///   budget `max_bytes.saturating_sub(suffix_bytes)` while preserving
///   [`ClampResult::original_len`] as `input.len()`.
///
/// If `suffix_bytes > max_bytes` and truncation occurs, returns an empty slice
/// (`""`) without panicking.
///
/// # Examples
///
/// ```
/// use strfence::preview::clamp_str_words_for_suffix;
///
/// let suffix = "...";
/// // Fits without truncation: keep input verbatim and omit "...".
/// let fit = clamp_str_words_for_suffix("hello world", 11, suffix.len());
/// assert_eq!(fit.text(), "hello world");
/// assert!(!fit.was_truncated());
///
/// // Truncation required: reserve 3 bytes (budget 7) -> "hello".
/// let cut = clamp_str_words_for_suffix("hello world!", 10, suffix.len());
/// assert_eq!(cut.text(), "hello");
/// assert!(cut.was_truncated());
/// assert!(cut.text().len() + suffix.len() <= 10);
/// ```
#[must_use]
#[inline]
pub fn clamp_str_words_for_suffix(
    input: &str,
    max_bytes: usize,
    suffix_bytes: usize,
) -> ClampResult<'_> {
    if input.len() <= max_bytes {
        ClampResult {
            text: input,
            original_len: input.len(),
        }
    } else {
        clamp_str_words(input, max_bytes.saturating_sub(suffix_bytes))
    }
}

/// Validates `input` as full-slice strict UTF-8 and borrows a word-boundary
/// prefix fitting within `max_bytes`.
///
/// Produces the exact same result as [`clamp_str_words`] after validating the
/// full byte slice via [`crate::clamp_utf8`].
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice,
/// matching [`core::str::from_utf8`], even when malformed bytes appear beyond
/// `max_bytes` or `max_bytes` is zero.
///
/// # Examples
///
/// ```
/// use strfence::preview::clamp_utf8_words;
///
/// let ok = clamp_utf8_words("café\u{00A0}latte".as_bytes(), 8).unwrap();
/// assert_eq!(ok.text(), "café");
/// assert!(ok.was_truncated());
///
/// let err = clamp_utf8_words(b"hello world\xff", 5).unwrap_err();
/// assert_eq!(err.valid_up_to(), 11);
/// assert_eq!(err.error_len(), Some(1));
/// ```
pub fn clamp_utf8_words(input: &[u8], max_bytes: usize) -> Result<ClampResult<'_>, Utf8Error> {
    if max_bytes == 0 {
        let empty = clamp_utf8(input, 0)?;
        return Ok(ClampResult {
            text: empty.text(),
            original_len: input.len(),
        });
    }
    let validated = clamp_utf8(input, max_bytes.saturating_add(4))?;
    let res = clamp_str_words(validated.text(), max_bytes);
    Ok(ClampResult {
        text: res.text(),
        original_len: input.len(),
    })
}

/// Validates `input` as full-slice strict UTF-8 and borrows a word-boundary
/// prefix fitting within `max_bytes`, reserving `suffix_bytes` only when
/// truncation occurs.
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice,
/// matching [`core::str::from_utf8`], even when malformed bytes appear beyond
/// `max_bytes` or `max_bytes` is zero.
///
/// # Examples
///
/// ```
/// use strfence::preview::clamp_utf8_words_for_suffix;
///
/// let res = clamp_utf8_words_for_suffix(b"hello world!", 10, 3).unwrap();
/// assert_eq!(res.text(), "hello");
/// assert!(res.was_truncated());
/// ```
#[inline]
pub fn clamp_utf8_words_for_suffix(
    input: &[u8],
    max_bytes: usize,
    suffix_bytes: usize,
) -> Result<ClampResult<'_>, Utf8Error> {
    if input.len() <= max_bytes {
        clamp_utf8(input, max_bytes)
    } else {
        clamp_utf8_words(input, max_bytes.saturating_sub(suffix_bytes))
    }
}

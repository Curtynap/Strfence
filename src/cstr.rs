//! NUL-safe and fixed-buffer UTF-8 clamping for C-FFI boundaries.
//!
//! C strings cannot contain interior NUL (`\0`) bytes, and caller-provided FFI
//! diagnostic buffers require both a trailing `\0` terminator and a valid UTF-8
//! scalar boundary. This `#![no_std]`, `#![forbid(unsafe_code)]`, zero-allocation
//! module supports both standard FFI policies:
//!
//! - **Truncate before `\0`:** [`clamp_str_until_nul`], [`clamp_utf8_until_nul`],
//!   and [`write_cstr_prefix`]. The [`UntilNulPlan`] planners
//!   ([`clamp_str_until_nul_plan`], [`clamp_utf8_until_nul_plan`]) also report
//!   whether an interior `\0` or the byte cap stopped the prefix, and
//!   [`clamp_str_until_nul_for_suffix`], [`clamp_utf8_until_nul_for_suffix`],
//!   and [`write_cstr_prefix_for_suffix`] reserve room for a truncation marker
//!   only when the byte cap did.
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
//!
//! [`write_cstr_prefix_for_suffix`] fits the same text with a `"..."` marker in one
//! call:
//!
//! ```
//! use strfence::cstr::write_cstr_prefix_for_suffix;
//! let mut buf = [0; 5];
//! let result = write_cstr_prefix_for_suffix(&mut buf, "café", "...");
//! // "caf" + "..." would need 6 payload bytes, so the prefix backs off to "c".
//! assert_eq!(&buf[..=result.written_bytes()], b"c...\0");
//! assert_eq!(result.retained_prefix_bytes(), 1);
//! assert!(result.suffix_applied());
//! ```

use core::fmt;
use core::str::Utf8Error;

use crate::{ClampResult, clamp_utf8, floor_char_boundary};

const REPLACEMENT_UTF8: [u8; 3] = [0xEF, 0xBF, 0xBD];

/// Result of writing a NUL-terminated UTF-8 prefix via [`write_cstr_prefix`] or
/// [`write_cstr_prefix_for_suffix`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CStrWriteResult {
    written_bytes: usize,
    retained_prefix_bytes: usize,
    original_len: usize,
    nul_terminated: bool,
    truncated_at_nul: bool,
    suffix_applied: bool,
}

impl CStrWriteResult {
    /// Result of a call into an empty `dst`: nothing is written.
    const fn unterminated(original_len: usize) -> Self {
        Self {
            written_bytes: 0,
            retained_prefix_bytes: 0,
            original_len,
            nul_terminated: false,
            truncated_at_nul: false,
            suffix_applied: false,
        }
    }

    /// Returns the number of UTF-8 payload bytes written (excluding the trailing `\0`),
    /// including the truncation suffix when [`Self::suffix_applied`] is `true`.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    /// Returns the number of input bytes retained in the written payload, excluding
    /// any truncation suffix. Equals [`Self::written_bytes`] unless
    /// [`Self::suffix_applied`] is `true`.
    #[must_use]
    pub const fn retained_prefix_bytes(&self) -> usize {
        self.retained_prefix_bytes
    }

    /// Returns the same count as [`Self::retained_prefix_bytes`], under the name
    /// every write and streaming result shares.
    #[must_use]
    pub const fn raw_prefix_len(&self) -> usize {
        self.retained_prefix_bytes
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
        self.retained_prefix_bytes < self.original_len
    }

    /// Returns the number of original input bytes omitted.
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len - self.retained_prefix_bytes
    }

    /// Returns whether a truncation suffix was appended after the retained prefix,
    /// which happens only when the payload cap (never an interior `\0`) truncated
    /// the input and the suffix is non-empty and fits within that cap.
    #[must_use]
    pub const fn suffix_applied(&self) -> bool {
        self.suffix_applied
    }
}

/// Plan describing the longest UTF-8 prefix whose `\0`-to-U+FFFD sanitized output
/// fits within a byte budget.
///
/// `AsRef<str>`, `AsRef<[u8]>`, and [`core::fmt::Display`] view [`Self::text`]
/// (the raw, **unsanitized** prefix, embedded `\0` included); use
/// [`write_nul_sanitized`] or [`write_nul_sanitized_fmt`] to emit sanitized output.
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

impl AsRef<str> for NulSanitizedPlan<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.raw_prefix
    }
}

impl AsRef<[u8]> for NulSanitizedPlan<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.raw_prefix.as_bytes()
    }
}

impl fmt::Display for NulSanitizedPlan<'_> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.raw_prefix)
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

/// Plan describing the longest NUL-free UTF-8 prefix of an input that fits within
/// a byte budget, and whether an interior `\0` or the byte cap ended it.
///
/// Produced by [`clamp_str_until_nul_plan`] and [`clamp_utf8_until_nul_plan`]
/// (also through their `*_for_suffix` forms). `was_truncated()` covers both stop
/// reasons; `stopped_at_nul()` tells them apart with the rule [`write_cstr_prefix`]
/// applies to `truncated_at_nul()`: the byte at `text().len()` is `\0`, including a
/// `\0` sitting exactly at the byte cap.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct UntilNulPlan<'a> {
    text: &'a str,
    original_len: usize,
    stopped_at_nul: bool,
}

impl fmt::Debug for UntilNulPlan<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UntilNulPlan")
            .field("retained_bytes", &self.text.len())
            .field("original_len", &self.original_len)
            .field("stopped_at_nul", &self.stopped_at_nul)
            .finish_non_exhaustive()
    }
}

impl<'a> UntilNulPlan<'a> {
    /// Returns the retained NUL-free prefix, borrowed from the original input.
    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.text
    }

    /// Returns the original input length in bytes.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether an interior `\0` stopped the prefix, meaning the byte at
    /// `text().len()` is `\0`. A `\0` exactly at the byte cap also reports `true`.
    /// `false` means the byte cap or the end of the input ended the prefix.
    #[must_use]
    pub const fn stopped_at_nul(&self) -> bool {
        self.stopped_at_nul
    }

    /// Returns whether the `\0` or the byte cap removed any input bytes.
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

impl AsRef<str> for UntilNulPlan<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.text
    }
}

impl AsRef<[u8]> for UntilNulPlan<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.text.as_bytes()
    }
}

impl fmt::Display for UntilNulPlan<'_> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text)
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

/// Plans the longest NUL-free UTF-8 prefix of `input` fitting within `max_bytes`.
///
/// Stops before the first `\0` byte or at `max_bytes` (backed off to a Unicode
/// scalar boundary), whichever comes first, and reports which of the two applied
/// through [`UntilNulPlan::stopped_at_nul`]. Runs in `O(max_bytes)` time without
/// scanning past `max_bytes`; the stop reason is one indexed byte read at the cut.
///
/// # Examples
///
/// ```
/// use strfence::cstr::clamp_str_until_nul_plan;
///
/// let stopped = clamp_str_until_nul_plan("ab\0c", 10);
/// assert_eq!(stopped.text(), "ab");
/// assert!(stopped.stopped_at_nul());
///
/// let capped = clamp_str_until_nul_plan("abcdef", 2);
/// assert_eq!(capped.text(), "ab");
/// assert!(!capped.stopped_at_nul());
/// assert!(capped.was_truncated());
///
/// // A `\0` exactly at the cap counts as a NUL stop.
/// assert!(clamp_str_until_nul_plan("ab\0c", 2).stopped_at_nul());
/// ```
#[must_use]
pub fn clamp_str_until_nul_plan(input: &str, max_bytes: usize) -> UntilNulPlan<'_> {
    let scan_end = input.len().min(max_bytes);
    let end = match find_first_nul(&input.as_bytes()[..scan_end]) {
        Some(nul_pos) => nul_pos,
        None => floor_char_boundary(input, scan_end),
    };
    UntilNulPlan {
        text: &input[..end],
        original_len: input.len(),
        stopped_at_nul: input.as_bytes().get(end) == Some(&0),
    }
}

/// Borrows the longest NUL-free UTF-8 prefix of `input` fitting within `max_bytes`.
///
/// Stops before the first `\0` byte or at `max_bytes` (backed off to a Unicode
/// scalar boundary), whichever comes first. Runs in `O(max_bytes)` time without
/// scanning past `max_bytes`. Use [`clamp_str_until_nul_plan`] to also learn
/// which of the two stopped the prefix.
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
    let plan = clamp_str_until_nul_plan(input, max_bytes);
    ClampResult {
        text: plan.text(),
        original_len: plan.original_len(),
    }
}

/// Validates `input` as full-slice strict UTF-8 and plans the longest NUL-free
/// prefix fitting within `max_bytes`.
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice even
/// if malformed UTF-8 occurs after an interior `\0` or beyond `max_bytes`.
pub fn clamp_utf8_until_nul_plan(
    input: &[u8],
    max_bytes: usize,
) -> Result<UntilNulPlan<'_>, Utf8Error> {
    let scan_end = input.len().min(max_bytes);
    let effective_cap = match find_first_nul(&input[..scan_end]) {
        Some(nul_pos) => nul_pos,
        None => max_bytes,
    };
    let validated = clamp_utf8(input, effective_cap)?;
    let text = validated.text();
    Ok(UntilNulPlan {
        text,
        original_len: input.len(),
        stopped_at_nul: input.get(text.len()) == Some(&0),
    })
}

/// Validates `input` as full-slice strict UTF-8 and borrows the longest NUL-free
/// prefix fitting within `max_bytes`.
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice even
/// if malformed UTF-8 occurs after an interior `\0` or beyond `max_bytes`.
pub fn clamp_utf8_until_nul(input: &[u8], max_bytes: usize) -> Result<ClampResult<'_>, Utf8Error> {
    let plan = clamp_utf8_until_nul_plan(input, max_bytes)?;
    Ok(ClampResult {
        text: plan.text(),
        original_len: plan.original_len(),
    })
}

/// Plans a NUL-free UTF-8 prefix of `input` fitting within `max_bytes`, reserving
/// `suffix_bytes` only when the byte cap truncates the prefix.
///
/// The unreserved plan is returned unchanged unless the byte cap shortened it:
/// a prefix that an interior `\0` stopped ([`UntilNulPlan::stopped_at_nul`]) is
/// the complete NUL-fenced string and never shortened for a marker. A
/// capacity-truncated plan is re-planned for `max_bytes.saturating_sub(suffix_bytes)`,
/// so `text().len() + suffix_bytes <= max_bytes` whenever `suffix_bytes <= max_bytes`.
/// Append `suffix_bytes` only when `was_truncated() && !stopped_at_nul()`.
///
/// Runs in `O(max_bytes)` time without allocating.
///
/// # Examples
///
/// ```
/// use strfence::cstr::clamp_str_until_nul_for_suffix;
///
/// // The byte cap truncated the prefix: three bytes stay free for a marker.
/// let cut = clamp_str_until_nul_for_suffix("abcdefghij", 8, 3);
/// assert_eq!(cut.text(), "abcde");
/// assert!(cut.was_truncated() && !cut.stopped_at_nul());
/// assert_eq!(cut.text().len() + 3, 8);
///
/// // An interior `\0` stopped this prefix: it is kept whole and no room is reserved.
/// let stopped = clamp_str_until_nul_for_suffix("abcdef\0gh", 8, 3);
/// assert_eq!(stopped.text(), "abcdef");
/// assert!(stopped.stopped_at_nul());
///
/// // A `\0` exactly at the cap is a NUL stop too.
/// assert_eq!(clamp_str_until_nul_for_suffix("ab\0c", 2, 3).text(), "ab");
/// ```
#[must_use]
pub fn clamp_str_until_nul_for_suffix(
    input: &str,
    max_bytes: usize,
    suffix_bytes: usize,
) -> UntilNulPlan<'_> {
    let plan = clamp_str_until_nul_plan(input, max_bytes);
    if plan.was_truncated() && !plan.stopped_at_nul() {
        clamp_str_until_nul_plan(input, max_bytes.saturating_sub(suffix_bytes))
    } else {
        plan
    }
}

/// Validates `input` as full-slice strict UTF-8 and plans a NUL-free prefix
/// fitting within `max_bytes`, reserving `suffix_bytes` only when the byte cap
/// truncates the prefix. See [`clamp_str_until_nul_for_suffix`].
///
/// # Errors
///
/// Returns the exact [`core::str::Utf8Error`] for the entire `input` slice even
/// if malformed UTF-8 occurs after an interior `\0` or beyond `max_bytes`.
pub fn clamp_utf8_until_nul_for_suffix(
    input: &[u8],
    max_bytes: usize,
    suffix_bytes: usize,
) -> Result<UntilNulPlan<'_>, Utf8Error> {
    let plan = clamp_utf8_until_nul_plan(input, max_bytes)?;
    if plan.was_truncated() && !plan.stopped_at_nul() {
        // The byte cap truncated the prefix, so `plan.text()` is the validated,
        // NUL-free input prefix ending at `max_bytes` on a scalar boundary. The
        // reduced cap can retain nothing beyond it, and a `\0`-free region cannot
        // turn into a NUL stop, so re-planning that prefix equals re-planning the
        // whole input.
        let replanned =
            clamp_str_until_nul_plan(plan.text(), max_bytes.saturating_sub(suffix_bytes));
        return Ok(UntilNulPlan {
            text: replanned.text(),
            original_len: input.len(),
            stopped_at_nul: replanned.stopped_at_nul(),
        });
    }
    Ok(plan)
}

/// Copies `prefix`, then `suffix` when given, into the non-empty `dst` and writes
/// the trailing `\0` after them.
///
/// `prefix.len()` plus the suffix length must not exceed `dst.len() - 1`.
fn write_cstr_payload(
    dst: &mut [u8],
    original_len: usize,
    prefix: &str,
    suffix: Option<&str>,
    truncated_at_nul: bool,
) -> CStrWriteResult {
    let len = prefix.len();
    dst[..len].copy_from_slice(prefix.as_bytes());
    let mut written = len;
    let suffix_applied = match suffix {
        Some(suffix) => {
            let end = written + suffix.len();
            dst[written..end].copy_from_slice(suffix.as_bytes());
            written = end;
            true
        }
        None => false,
    };
    dst[written] = 0;
    CStrWriteResult {
        written_bytes: written,
        retained_prefix_bytes: len,
        original_len,
        nul_terminated: true,
        truncated_at_nul,
        suffix_applied,
    }
}

/// Writes a NUL-free, scalar-boundary-clamped prefix of `input` plus a trailing
/// `\0` byte into `dst`.
///
/// - If `dst.is_empty()`, writes nothing and reports `nul_terminated() == false`.
/// - Otherwise writes at most `dst.len() - 1` valid UTF-8 payload bytes containing
///   no interior `\0`, followed by `dst[written] = 0`.
///
/// Use [`write_cstr_prefix_for_suffix`] to append a truncation marker such as
/// `"..."` when the payload cap, as opposed to an interior `\0`, cut the input.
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
        return CStrWriteResult::unterminated(input.len());
    }
    let plan = clamp_str_until_nul_plan(input, dst.len() - 1);
    write_cstr_payload(dst, input.len(), plan.text(), None, plan.stopped_at_nul())
}

/// Writes a NUL-free, scalar-boundary-clamped prefix of `input`, then `suffix`
/// when the payload cap truncated it, then a trailing `\0` byte into `dst`.
///
/// - If `dst.is_empty()`, writes nothing and reports `nul_terminated() == false`.
/// - Otherwise the payload cap is `dst.len() - 1`. A prefix that an interior `\0`
///   stopped is the complete NUL-fenced string: it is written as is with
///   `truncated_at_nul() == true` and `suffix_applied() == false`.
/// - When the payload cap truncated the prefix, the prefix is re-clamped to
///   `cap.saturating_sub(suffix.len())` and `suffix` is appended
///   (`suffix_applied() == true`) only when it is non-empty and
///   `suffix.len() <= cap`. A longer suffix leaves an empty prefix and is omitted,
///   exactly as [`crate::writer::BoundedWriter::finish`] does.
/// - [`CStrWriteResult::written_bytes`] counts the prefix plus the suffix,
///   [`CStrWriteResult::retained_prefix_bytes`] the prefix alone, and
///   [`CStrWriteResult::dropped_bytes`] the input bytes beyond that prefix.
/// - `suffix` is copied verbatim and must not contain `\0`.
///
/// `write_cstr_prefix_for_suffix(dst, input, "")` equals [`write_cstr_prefix`].
/// Performs no allocation.
///
/// # Examples
///
/// ```
/// use strfence::cstr::write_cstr_prefix_for_suffix;
///
/// let mut buf = [0xAA_u8; 5];
/// let res = write_cstr_prefix_for_suffix(&mut buf, "a🦀b", "...");
/// // Payload cap is 4 bytes: "a" plus the reserved "..." (the 4-byte scalar cannot fit).
/// assert_eq!(&buf[..=res.written_bytes()], b"a...\0");
/// assert_eq!(res.written_bytes(), 4);
/// assert_eq!(res.retained_prefix_bytes(), 1);
/// assert_eq!(res.dropped_bytes(), 5);
/// assert!(res.suffix_applied());
/// assert!(!res.truncated_at_nul());
///
/// let mut buf = [0xAA_u8; 8];
/// let res = write_cstr_prefix_for_suffix(&mut buf, "ab\0cd", "...");
/// // An interior `\0` ended the prefix; no marker is reserved for a NUL stop.
/// assert_eq!(&buf[..=res.written_bytes()], b"ab\0");
/// assert!(res.truncated_at_nul());
/// assert!(!res.suffix_applied());
///
/// let mut buf = [0xAA_u8; 5];
/// let res = write_cstr_prefix_for_suffix(&mut buf, "abcdef", ".....");
/// // The 5-byte suffix cannot fit the 4-byte payload cap: the prefix is empty
/// // and the suffix is omitted.
/// assert_eq!(&buf[..=res.written_bytes()], b"\0");
/// assert!(!res.suffix_applied());
/// ```
#[must_use]
pub fn write_cstr_prefix_for_suffix(dst: &mut [u8], input: &str, suffix: &str) -> CStrWriteResult {
    if dst.is_empty() {
        return CStrWriteResult::unterminated(input.len());
    }
    let cap = dst.len() - 1;
    let plan = clamp_str_until_nul_for_suffix(input, cap, suffix.len());
    let truncated_at_nul = plan.stopped_at_nul();
    let suffix_applied =
        plan.was_truncated() && !truncated_at_nul && !suffix.is_empty() && suffix.len() <= cap;
    let suffix = if suffix_applied { Some(suffix) } else { None };
    write_cstr_payload(dst, input.len(), plan.text(), suffix, truncated_at_nul)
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

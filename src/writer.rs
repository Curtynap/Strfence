//! Zero-allocation bounded [`core::fmt::Write`] formatting into caller-owned buffers.
//!
//! Format structured diagnostics, logs, or FFI messages directly into a fixed
//! `&mut [u8]` slice using [`core::write!`], [`core::writeln!`], or
//! [`core::format_args!`] without heap allocation or partial UTF-8 writes.
//!
//! - [`BoundedWriter::new`] retains the longest valid UTF-8 prefix fitting in
//!   the buffer on a Unicode scalar value boundary.
//! - [`BoundedWriter::with_suffix`] omits the suffix when all formatted output
//!   fits within the buffer, and reserves room for the suffix only once output
//!   overflows the buffer (backing off already-buffered text on a scalar
//!   boundary if needed).
//! - [`BoundedWriter`] implements [`core::fmt::Write`] infallibly (always
//!   returning `Ok(())`) so formatting calls complete cleanly and
//!   [`BoundedWriteResult::original_len`] records the full formatted byte count.
//!
//! # Examples
//!
//! ```
//! use core::fmt::Write as _;
//! use strfence::writer::BoundedWriter;
//!
//! let mut buf = [0_u8; 7];
//! let mut writer = BoundedWriter::with_suffix(&mut buf, "...");
//! write!(writer, "café").unwrap();
//! write!(writer, " world").unwrap();
//!
//! let result = writer.finish();
//! assert_eq!(result.text(), "caf...");
//! assert_eq!(result.written_bytes(), 6);
//! assert_eq!(result.retained_prefix_bytes(), 3);
//! assert_eq!(result.original_len(), 11);
//! assert_eq!(result.dropped_bytes(), 8);
//! assert!(result.was_truncated());
//! assert!(result.suffix_applied());
//! ```
//!
//! # Logging
//!
//! [`core::fmt::Debug`] for [`BoundedWriter`] and [`BoundedWriteResult`]
//! formats metadata (capacities, byte counts, and flags) without printing
//! buffer contents or suffix text.

use core::fmt;

use crate::floor_char_boundary;

#[inline]
const fn floor_char_boundary_bytes(valid_utf8: &[u8], index: usize) -> usize {
    if index >= valid_utf8.len() {
        return valid_utf8.len();
    }
    let mut end = index;
    while end > 0 && (valid_utf8[end] & 0xC0) == 0x80 {
        end -= 1;
    }
    end
}

/// The finalized result of bounded UTF-8 formatting into a caller-owned buffer.
///
/// The result borrows the caller's byte buffer and cannot outlive it.
///
/// ```compile_fail
/// use core::fmt::Write as _;
/// use strfence::writer::BoundedWriter;
///
/// let result = {
///     let mut buf = [0_u8; 8];
///     let mut writer = BoundedWriter::new(&mut buf);
///     write!(writer, "hello").unwrap();
///     writer.finish()
/// };
/// assert_eq!(result.text(), "hello");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct BoundedWriteResult<'a> {
    text: &'a str,
    retained_prefix_bytes: usize,
    original_len: usize,
    was_truncated: bool,
    suffix_applied: bool,
}

impl fmt::Debug for BoundedWriteResult<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundedWriteResult")
            .field("written_bytes", &self.text.len())
            .field("retained_prefix_bytes", &self.retained_prefix_bytes)
            .field("original_len", &self.original_len)
            .field("was_truncated", &self.was_truncated)
            .field("suffix_applied", &self.suffix_applied)
            .finish_non_exhaustive()
    }
}

impl<'a> BoundedWriteResult<'a> {
    /// Returns the finalized UTF-8 text stored in the caller's buffer,
    /// including any appended truncation suffix.
    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.text
    }

    /// Returns the total number of UTF-8 bytes written into the caller's
    /// buffer, equal to `self.text().len()` (retained prefix plus any appended
    /// suffix).
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.text.len()
    }

    /// Returns the number of original formatted input bytes retained in
    /// [`Self::text`] before any appended truncation suffix.
    #[must_use]
    pub const fn retained_prefix_bytes(&self) -> usize {
        self.retained_prefix_bytes
    }

    /// Returns the total number of formatted UTF-8 bytes passed to the writer
    /// (including bytes received after truncation began), saturating at
    /// `usize::MAX`.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether any formatted bytes exceeded the buffer capacity.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.was_truncated
    }

    /// Returns the number of original formatted input bytes omitted from the
    /// retained prefix (`original_len() - retained_prefix_bytes()`).
    ///
    /// When a truncation suffix is appended, this reflects omitted input bytes
    /// rather than `original_len() - written_bytes()`.
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len.saturating_sub(self.retained_prefix_bytes)
    }

    /// Returns whether a non-empty truncation suffix was appended to
    /// [`Self::text`].
    ///
    /// This is `true` only when truncation occurred, the configured suffix is
    /// non-empty, and `suffix.len() <= capacity`.
    #[must_use]
    pub const fn suffix_applied(&self) -> bool {
        self.suffix_applied
    }
}

impl AsRef<str> for BoundedWriteResult<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.text
    }
}

impl AsRef<[u8]> for BoundedWriteResult<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.text.as_bytes()
    }
}

impl fmt::Display for BoundedWriteResult<'_> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text)
    }
}

/// Zero-allocation bounded [`core::fmt::Write`] adapter writing valid UTF-8
/// into a caller-supplied byte slice.
///
/// Output is always truncated on a Unicode scalar value boundary across any
/// number of `write!` or `write_str` calls. [`core::fmt::Write::write_str`]
/// always returns `Ok(())` so formatting never aborts early and
/// [`Self::original_len`] tracks the full formatted byte count.
///
/// When created with [`Self::with_suffix`], the suffix is omitted if all
/// formatted output fits within `buf.len()`. Once formatted output exceeds
/// `buf.len()`, the writer backs off or caps the retained prefix to
/// `buf.len().saturating_sub(suffix.len())` on a Unicode scalar boundary and
/// appends `suffix` in [`Self::finish`] if `suffix.len() <= buf.len()`.
///
/// # Examples
///
/// ```
/// use core::fmt::Write as _;
/// use strfence::writer::BoundedWriter;
///
/// let mut buf = [0_u8; 4];
/// let mut writer = BoundedWriter::new(&mut buf);
/// write!(writer, "café").unwrap();
///
/// let result = writer.finish();
/// assert_eq!(result.text(), "caf");
/// assert_eq!(result.original_len(), 5);
/// assert_eq!(result.dropped_bytes(), 2);
/// assert!(result.was_truncated());
/// ```
pub struct BoundedWriter<'buf, 'suf> {
    buf: &'buf mut [u8],
    suffix: &'suf str,
    filled: usize,
    original_len: usize,
    truncated: bool,
}

impl fmt::Debug for BoundedWriter<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundedWriter")
            .field("capacity", &self.buf.len())
            .field("filled", &self.filled)
            .field("original_len", &self.original_len)
            .field("was_truncated", &self.truncated)
            .field("suffix_len", &self.suffix.len())
            .finish_non_exhaustive()
    }
}

impl<'buf> BoundedWriter<'buf, 'static> {
    /// Creates a bounded writer targeting `buf` without a truncation suffix.
    ///
    /// Formatted UTF-8 bytes are written into `buf` up to `buf.len()` bytes on
    /// a Unicode scalar value boundary.
    #[must_use]
    pub fn new(buf: &'buf mut [u8]) -> Self {
        Self {
            buf,
            suffix: "",
            filled: 0,
            original_len: 0,
            truncated: false,
        }
    }
}

impl<'buf, 'suf> BoundedWriter<'buf, 'suf> {
    /// Creates a bounded writer targeting `buf` with an optional truncation
    /// `suffix`.
    ///
    /// - If all formatted output fits within `buf.len()` bytes, it is written
    ///   verbatim and `suffix` is omitted (`suffix_applied() == false`).
    /// - The moment formatted output exceeds `buf.len()` bytes, the writer
    ///   retains the longest Unicode scalar-boundary prefix fitting within
    ///   `buf.len().saturating_sub(suffix.len())` bytes and ignores subsequent
    ///   payload bytes while continuing to count [`Self::original_len`].
    /// - On [`Self::finish`], if truncation occurred, `suffix` is non-empty,
    ///   and `suffix.len() <= buf.len()`, `suffix` is appended directly after
    ///   the retained prefix (`suffix_applied() == true`).
    /// - If truncation occurred and `suffix.len() > buf.len()`, the retained
    ///   prefix is empty (`""`), `suffix` is omitted (`suffix_applied() ==
    ///   false`), and no panic or buffer overflow occurs.
    /// - Passing an empty suffix (`""`) behaves identically to [`Self::new`]
    ///   (`suffix_applied() == false`).
    #[must_use]
    pub fn with_suffix(buf: &'buf mut [u8], suffix: &'suf str) -> Self {
        Self {
            buf,
            suffix,
            filled: 0,
            original_len: 0,
            truncated: false,
        }
    }

    /// Returns the total byte capacity of the underlying buffer.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.buf.len()
    }

    /// Returns the total number of formatted UTF-8 bytes passed to this writer
    /// so far (including bytes discarded after truncation), saturating at
    /// `usize::MAX`.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether formatted output has exceeded [`Self::capacity`].
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.truncated
    }

    /// Finalizes the formatted output, appending the configured truncation
    /// suffix when applicable, and returns a [`BoundedWriteResult`] borrowing
    /// from `buf`.
    ///
    /// Performs no heap allocation and no copies beyond writing the truncation
    /// suffix (when applied) into `buf`.
    #[must_use]
    pub fn finish(self) -> BoundedWriteResult<'buf> {
        let retained_prefix_bytes = self.filled;
        let suffix_applied =
            self.truncated && !self.suffix.is_empty() && self.suffix.len() <= self.buf.len();
        let written = if suffix_applied {
            let end = retained_prefix_bytes + self.suffix.len();
            self.buf[retained_prefix_bytes..end].copy_from_slice(self.suffix.as_bytes());
            end
        } else {
            retained_prefix_bytes
        };
        let text = core::str::from_utf8(&self.buf[..written]).unwrap_or("");
        BoundedWriteResult {
            text,
            retained_prefix_bytes,
            original_len: self.original_len,
            was_truncated: self.truncated,
            suffix_applied,
        }
    }
}

impl fmt::Write for BoundedWriter<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.is_empty() {
            return Ok(());
        }
        self.original_len = self.original_len.saturating_add(s.len());
        if self.truncated {
            return Ok(());
        }

        let remaining = self.buf.len() - self.filled;
        if s.len() <= remaining {
            let end = self.filled + s.len();
            self.buf[self.filled..end].copy_from_slice(s.as_bytes());
            self.filled = end;
            return Ok(());
        }

        self.truncated = true;
        let prefix_cap = self.buf.len().saturating_sub(self.suffix.len());
        if self.filled > prefix_cap {
            self.filled = floor_char_boundary_bytes(&self.buf[..self.filled], prefix_cap);
        } else {
            let take = floor_char_boundary(s, prefix_cap - self.filled);
            if take > 0 {
                let end = self.filled + take;
                self.buf[self.filled..end].copy_from_slice(&s.as_bytes()[..take]);
                self.filled = end;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use core::fmt::Write as _;

    use super::{BoundedWriter, floor_char_boundary_bytes};

    #[test]
    fn original_len_saturates_without_overflow_or_underflow() {
        let mut buf = [0_u8; 7];
        let mut writer = BoundedWriter::with_suffix(&mut buf, "...");
        writer.write_str("café").unwrap();
        assert_eq!(writer.original_len(), 5);
        assert!(!writer.was_truncated());

        // Simulate a stream whose cumulative formatted length nears `usize::MAX`.
        writer.original_len = usize::MAX - 2;
        writer.write_str(" world").unwrap();
        assert_eq!(writer.original_len(), usize::MAX);
        assert!(writer.was_truncated());

        // Additional writes after saturation stay pinned at `usize::MAX`.
        writer.write_str("more bytes").unwrap();
        assert_eq!(writer.original_len(), usize::MAX);

        let result = writer.finish();
        assert_eq!(result.text(), "caf...");
        assert_eq!(result.written_bytes(), 6);
        assert_eq!(result.retained_prefix_bytes(), 3);
        assert_eq!(result.original_len(), usize::MAX);
        assert_eq!(result.dropped_bytes(), usize::MAX - 3);
        assert!(result.was_truncated());
        assert!(result.suffix_applied());
    }

    #[test]
    fn floor_char_boundary_bytes_matches_str_boundaries() {
        let sample = "aé€🦀";
        let bytes = sample.as_bytes();
        for idx in 0..=bytes.len() + 2 {
            let expected = crate::floor_char_boundary(sample, idx);
            assert_eq!(floor_char_boundary_bytes(bytes, idx), expected);
        }
        assert_eq!(floor_char_boundary_bytes(b"", 0), 0);
        assert_eq!(floor_char_boundary_bytes(b"", 5), 0);
    }
}

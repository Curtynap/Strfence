//! Zero-allocation streaming escaped and C-FFI [`core::fmt::Write`] writers into caller-owned buffers.
//!
//! Format structured diagnostics, JSON string fields, URL query/path segments,
//! XML/HTML text or attribute values, and NUL-terminated C-FFI strings directly
//! into a fixed `&mut [u8]` slice using [`core::write!`], [`core::writeln!`],
//! or [`core::format_args!`] with zero heap allocation.
//!
//! Unlike formatting into an intermediate buffer and slicing afterwards, each
//! writer enforces both UTF-8 scalar boundaries and wire/FFI escape atomicity
//! incrementally across arbitrary `write_str` calls:
//!
//! - [`BoundedJsonWriter`] encodes RFC 8259 JSON string content (`\"`, `\\`,
//!   `\b`, `\t`, `\n`, `\f`, `\r`, `\u00xx` for other `0x00..=0x1F`, verbatim
//!   UTF-8 otherwise) without splitting a Unicode scalar or escape sequence.
//! - [`BoundedUrlWriter`] encodes RFC 3986 percent-encoding (unreserved
//!   `A-Za-z0-9-._~` verbatim, uppercase `%XX` for all other bytes), treating
//!   multi-byte UTF-8 scalars atomically (6, 9, or 12 encoded bytes) without
//!   splitting a scalar or `%XX` triplet.
//! - [`BoundedXmlWriter`] encodes XML 1.0 / HTML4 / HTML5 markup characters
//!   (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&#39;`, verbatim UTF-8 otherwise)
//!   without half-emitting an entity reference or splitting a scalar.
//! - [`BoundedCStrWriter`] writes NUL-terminated UTF-8 C strings using either
//!   [`BoundedCStrWriter::until_nul`] (stop before interior `\0`) or
//!   [`BoundedCStrWriter::nul_sanitized`] (replace each interior `\0` with
//!   U+FFFD atomically), reserving 1 byte for the trailing `\0` terminator
//!   whenever the buffer is non-empty.
//!
//! Every writer implements [`core::fmt::Write`] infallibly (always returning
//! `Ok(())`). Once an encoded scalar cannot fit in the remaining capacity (or
//! an interior `\0` terminates [`BoundedCStrWriter::until_nul`]), the writer
//! latches truncation and ignores subsequent payload bytes while continuing to
//! accumulate the raw unencoded byte count in `original_len()` (saturating at
//! `usize::MAX`). Empty writes (`""`) never trigger truncation, even at exact
//! capacity.
//!
//! # Truncation suffix
//!
//! Every writer has a `with_suffix` constructor ([`BoundedCStrWriter`] has one
//! per policy) that marks truncated output with a suffix such as `"..."`. The
//! rule is the one of [`crate::writer::BoundedWriter::with_suffix`] and of the
//! `*_for_suffix` planners:
//!
//! - Output that fits the whole capacity is never shortened and gains no
//!   suffix. Room is reserved only once output overflows: the retained output
//!   then backs off to the last scalar or escape boundary within
//!   `capacity - suffix.len()` bytes.
//! - `finish` appends the suffix when capacity truncated the input, the suffix
//!   is non-empty, and it fits the capacity. An interior `\0` that stops
//!   [`BoundedCStrWriter::until_nul_with_suffix`] never gains one.
//! - A suffix longer than the capacity leaves the retained output empty and is
//!   omitted (`suffix_applied() == false`). An empty suffix changes nothing.
//! - The suffix is copied verbatim and **not** encoded, so pass text that is
//!   already valid in the target format (for a URL, `%E2%80%A6` rather than
//!   `\u{2026}`). Its `len()` is the `suffix_*_bytes` a planner takes.
//! - `text()` and `written_bytes()` include an appended suffix, while
//!   `retained_raw_bytes()`, `dropped_bytes()`, and `was_truncated()` describe
//!   the formatted input alone. Buffer bytes past the returned text may hold
//!   output written before the back-off.
//!
//! # Examples
//!
//! ```
//! use core::fmt::Write as _;
//! use strfence::stream_encode::BoundedJsonWriter;
//!
//! let mut buf = [0_u8; 16];
//! let mut writer = BoundedJsonWriter::new(&mut buf);
//! write!(writer, "msg=\"café\"\n").unwrap();
//!
//! let res = writer.finish();
//! assert_eq!(res.text(), "msg=\\\"café\\\"\\n");
//! assert_eq!(res.written_bytes(), 15);
//! assert_eq!(res.retained_raw_bytes(), 12);
//! assert_eq!(res.original_len(), 12);
//! assert!(!res.was_truncated());
//! ```
//!
//! # Logging
//!
//! [`core::fmt::Debug`] for all writers and results in this module formats
//! metadata (capacities, byte counts, policies, and flags) without printing
//! buffer contents or formatted input text. Use `text()`, `bytes_with_nul()`,
//! or [`core::fmt::Display`] only when the encoded output is appropriate for
//! the destination.

use core::fmt;

use crate::floor_char_boundary;

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";
const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";
const REPLACEMENT_UTF8: [u8; 3] = [0xEF, 0xBF, 0xBD];

#[inline]
const fn is_plain_json_byte(byte: u8) -> bool {
    byte >= 0x20 && byte != b'"' && byte != b'\\'
}

#[inline]
const fn json_short_escape(byte: u8) -> Option<&'static [u8]> {
    match byte {
        b'"' => Some(b"\\\""),
        b'\\' => Some(b"\\\\"),
        0x08 => Some(b"\\b"),
        b'\t' => Some(b"\\t"),
        b'\n' => Some(b"\\n"),
        0x0C => Some(b"\\f"),
        b'\r' => Some(b"\\r"),
        _ => None,
    }
}

#[inline]
const fn json_control_escape(byte: u8) -> [u8; 6] {
    [
        b'\\',
        b'u',
        b'0',
        b'0',
        HEX_LOWER[(byte >> 4) as usize],
        HEX_LOWER[(byte & 0x0F) as usize],
    ]
}

#[inline]
const fn is_unreserved_url_byte(byte: u8) -> bool {
    matches!(
        byte,
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~'
    )
}

#[inline]
const fn percent_encode_byte(byte: u8) -> [u8; 3] {
    [
        b'%',
        HEX_UPPER[(byte >> 4) as usize],
        HEX_UPPER[(byte & 0x0F) as usize],
    ]
}

#[inline]
const fn xml_escape_entity(byte: u8) -> Option<&'static [u8]> {
    match byte {
        b'&' => Some(b"&amp;"),
        b'<' => Some(b"&lt;"),
        b'>' => Some(b"&gt;"),
        b'"' => Some(b"&quot;"),
        b'\'' => Some(b"&#39;"),
        _ => None,
    }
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

/// Output cursor shared by every writer in this module: the caller's buffer, the
/// optional truncation suffix, and the mark that delays reserving the suffix until
/// output overflows.
///
/// `TERMINATOR` is the number of trailing buffer bytes kept free for a C-string
/// `\0`: 1 for [`BoundedCStrWriter`], 0 for the encoded writers.
struct Payload<'buf, 'suf, const TERMINATOR: usize> {
    buf: &'buf mut [u8],
    suffix: &'suf str,
    filled: usize,
    retained_raw_bytes: usize,
    /// Payload and raw position of the last scalar or escape boundary at or before
    /// `prefix_cap()`. Recorded when output first grows past that cap and restored if
    /// it later overflows; until then the current position is that boundary.
    mark_filled: usize,
    mark_raw: usize,
}

// The copy helpers are inlined into each writer's escape loop so that the position stays in
// registers there: one out-of-line call would reload it from memory for every escape.
#[allow(clippy::inline_always)]
impl<'buf, 'suf, const TERMINATOR: usize> Payload<'buf, 'suf, TERMINATOR> {
    const fn new(buf: &'buf mut [u8], suffix: &'suf str) -> Self {
        Self {
            buf,
            suffix,
            filled: 0,
            retained_raw_bytes: 0,
            mark_filled: 0,
            mark_raw: 0,
        }
    }

    /// Returns the buffer bytes usable for the payload and its suffix.
    const fn capacity(&self) -> usize {
        self.buf.len().saturating_sub(TERMINATOR)
    }

    /// Returns the payload boundary the truncation suffix keeps free: the prefix
    /// retained after a capacity overflow ends at or before it.
    const fn prefix_cap(&self) -> usize {
        self.capacity().saturating_sub(self.suffix.len())
    }

    /// Copies `run`, unescaped text whose scalars are the smallest units, and returns
    /// whether all of it fit before [`Self::capacity`].
    ///
    /// A run that does not fit is the capacity overflow: the payload then ends at the
    /// longest scalar boundary at or before [`Self::prefix_cap`], within `run` when it
    /// starts there and otherwise at the mark, so nothing beyond the retained prefix is
    /// written for it.
    #[inline(always)]
    fn push_run(&mut self, run: &str) -> bool {
        let start = self.filled;
        let prefix_cap = self.prefix_cap();
        if run.len() > self.capacity() - start {
            if start <= prefix_cap {
                let take = floor_char_boundary(run, prefix_cap - start);
                self.advance(take, take)
                    .copy_from_slice(&run.as_bytes()[..take]);
            } else {
                self.restore_mark();
            }
            return false;
        }
        if start <= prefix_cap && start + run.len() > prefix_cap {
            let take = floor_char_boundary(run, prefix_cap - start);
            self.mark_filled = start + take;
            self.mark_raw = self.retained_raw_bytes + take;
        }
        self.advance(run.len(), run.len())
            .copy_from_slice(run.as_bytes());
        true
    }

    /// Claims `len` payload bytes for the indivisible encoding of `raw_len` input bytes
    /// (an escape, an entity, a percent-encoded scalar, or a U+FFFD replacement), which
    /// the caller must fill. Returns `None` when it does not fit: that is the capacity
    /// overflow, and the payload has backed off to the suffix reservation.
    #[inline(always)]
    fn claim_unit(&mut self, len: usize, raw_len: usize) -> Option<&mut [u8]> {
        // A unit that ends by `prefix_cap` neither overflows nor moves the mark, so the
        // escape loops make one test per unit, as they would without a suffix.
        if self.filled + len > self.prefix_cap() && !self.pass_prefix_cap(len) {
            return None;
        }
        Some(self.advance(len, raw_len))
    }

    /// Handles a unit of `len` bytes that ends past [`Self::prefix_cap`]: records the mark
    /// if it is the first to do so, and returns whether it fits before
    /// [`Self::capacity`], restoring the mark if it does not. Inlined although cold: a call
    /// here would make the escape loop reload the position from memory for every unit.
    #[cold]
    #[inline(always)]
    fn pass_prefix_cap(&mut self, len: usize) -> bool {
        let start = self.filled;
        let prefix_cap = self.prefix_cap();
        if len > self.capacity() - start {
            if start > prefix_cap {
                self.restore_mark();
            }
            return false;
        }
        if start <= prefix_cap {
            self.mark_filled = start;
            self.mark_raw = self.retained_raw_bytes;
        }
        true
    }

    /// Copies the indivisible encoding `unit` of `raw_len` input bytes and returns whether
    /// it fit, as [`Self::claim_unit`] does.
    #[inline(always)]
    fn push_unit(&mut self, unit: &[u8], raw_len: usize) -> bool {
        match self.claim_unit(unit.len(), raw_len) {
            Some(slot) => {
                slot.copy_from_slice(unit);
                true
            }
            None => false,
        }
    }

    /// Extends the payload by `len` bytes standing for `raw_len` input bytes and returns
    /// them to be filled.
    #[inline]
    fn advance(&mut self, len: usize, raw_len: usize) -> &mut [u8] {
        let start = self.filled;
        self.filled = start + len;
        self.retained_raw_bytes += raw_len;
        &mut self.buf[start..self.filled]
    }

    /// Ends the payload at the mark after an overflow past the suffix reservation.
    const fn restore_mark(&mut self) {
        self.filled = self.mark_filled;
        self.retained_raw_bytes = self.mark_raw;
    }

    /// Appends the suffix after a capacity overflow and returns whether it was applied,
    /// which requires a non-empty suffix no longer than [`Self::capacity`].
    fn append_suffix(&mut self) -> bool {
        let suffix = self.suffix;
        if suffix.is_empty() || suffix.len() > self.capacity() {
            return false;
        }
        self.advance(suffix.len(), 0)
            .copy_from_slice(suffix.as_bytes());
        true
    }
}

impl<'buf> Payload<'buf, '_, 0> {
    /// Finalizes the output of an encoded writer, appending the suffix on truncation.
    fn finish(mut self, original_len: usize, was_truncated: bool) -> EncodedWriteResult<'buf> {
        let suffix_applied = was_truncated && self.append_suffix();
        let text = core::str::from_utf8(&self.buf[..self.filled]).unwrap_or("");
        EncodedWriteResult {
            text,
            retained_raw_bytes: self.retained_raw_bytes,
            original_len,
            was_truncated,
            suffix_applied,
        }
    }
}

/// The finalized result of streaming encoded UTF-8 formatting into a
/// caller-owned buffer via [`BoundedJsonWriter`], [`BoundedUrlWriter`], or
/// [`BoundedXmlWriter`].
///
/// The result borrows the caller's byte buffer and cannot outlive it. When a
/// truncation suffix was appended, [`Self::text`] and [`Self::written_bytes`]
/// include it while [`Self::retained_raw_bytes`], [`Self::dropped_bytes`], and
/// [`Self::was_truncated`] describe the formatted input alone.
///
/// ```compile_fail
/// use core::fmt::Write as _;
/// use strfence::stream_encode::BoundedJsonWriter;
///
/// let result = {
///     let mut buf = [0_u8; 8];
///     let mut writer = BoundedJsonWriter::new(&mut buf);
///     write!(writer, "hello").unwrap();
///     writer.finish()
/// };
/// assert_eq!(result.text(), "hello");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct EncodedWriteResult<'a> {
    text: &'a str,
    retained_raw_bytes: usize,
    original_len: usize,
    was_truncated: bool,
    suffix_applied: bool,
}

impl fmt::Debug for EncodedWriteResult<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncodedWriteResult")
            .field("written_bytes", &self.text.len())
            .field("retained_raw_bytes", &self.retained_raw_bytes)
            .field("original_len", &self.original_len)
            .field("was_truncated", &self.was_truncated)
            .field("suffix_applied", &self.suffix_applied)
            .finish_non_exhaustive()
    }
}

impl<'a> EncodedWriteResult<'a> {
    /// Returns the valid encoded UTF-8 output written into the caller's buffer,
    /// including any appended truncation suffix.
    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.text
    }

    /// Returns the number of encoded UTF-8 bytes written into the caller's
    /// buffer, equal to `self.text().len()` and including any appended
    /// truncation suffix.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.text.len()
    }

    /// Returns the number of raw unencoded formatted input bytes represented by
    /// [`Self::text`] before any appended truncation suffix.
    #[must_use]
    pub const fn retained_raw_bytes(&self) -> usize {
        self.retained_raw_bytes
    }

    /// Returns the same count as [`Self::retained_raw_bytes`], under the name
    /// every write and streaming result shares.
    #[must_use]
    pub const fn raw_prefix_len(&self) -> usize {
        self.retained_raw_bytes
    }

    /// Returns the total number of raw unencoded formatted bytes passed across
    /// all `write_str` calls, saturating at `usize::MAX`.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether any formatted scalar could not fit within the buffer
    /// capacity after encoding.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.was_truncated
    }

    /// Returns the number of raw unencoded input bytes omitted from
    /// [`Self::text`] (`original_len().saturating_sub(retained_raw_bytes())`);
    /// an appended truncation suffix is not counted.
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len.saturating_sub(self.retained_raw_bytes)
    }

    /// Returns whether a non-empty truncation suffix was appended to
    /// [`Self::text`]. That happens only when the formatted input was truncated
    /// and the suffix fits within the buffer capacity.
    #[must_use]
    pub const fn suffix_applied(&self) -> bool {
        self.suffix_applied
    }
}

impl AsRef<str> for EncodedWriteResult<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.text
    }
}

impl AsRef<[u8]> for EncodedWriteResult<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.text.as_bytes()
    }
}

impl fmt::Display for EncodedWriteResult<'_> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text)
    }
}

/// Zero-allocation bounded [`core::fmt::Write`] adapter emitting RFC 8259
/// JSON-escaped UTF-8 directly into a caller-owned byte slice.
///
/// Escapes `"` (`\"`), `\` (`\\`), `\x08` (`\b`), `\t` (`\t`), `\n` (`\n`),
/// `\x0C` (`\f`), `\r` (`\r`), and other ASCII control bytes `0x00..=0x1F` as
/// lowercase `\u00xx`, leaving all other valid UTF-8 scalars verbatim
/// (excluding surrounding JSON quotes). Never writes a partial Unicode scalar
/// or partial escape sequence.
///
/// # Examples
///
/// ```
/// use core::fmt::Write as _;
/// use strfence::stream_encode::BoundedJsonWriter;
///
/// let mut buf = [0_u8; 6];
/// let mut writer = BoundedJsonWriter::new(&mut buf);
/// write!(writer, "a").unwrap();
/// write!(writer, "\0b").unwrap();
///
/// // 'a' (1 B) fits; '\0' needs 6 B (`\u0000`, total 7 > 6), so output stops at "a".
/// let res = writer.finish();
/// assert_eq!(res.text(), "a");
/// assert_eq!(res.written_bytes(), 1);
/// assert_eq!(res.retained_raw_bytes(), 1);
/// assert_eq!(res.original_len(), 3);
/// assert_eq!(res.dropped_bytes(), 2);
/// assert!(res.was_truncated());
/// ```
pub struct BoundedJsonWriter<'buf, 'suf> {
    payload: Payload<'buf, 'suf, 0>,
    original_len: usize,
    truncated: bool,
}

impl fmt::Debug for BoundedJsonWriter<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundedJsonWriter")
            .field("capacity", &self.capacity())
            .field("written_bytes", &self.payload.filled)
            .field("retained_raw_bytes", &self.payload.retained_raw_bytes)
            .field("original_len", &self.original_len)
            .field("was_truncated", &self.truncated)
            .field("suffix_len", &self.payload.suffix.len())
            .finish_non_exhaustive()
    }
}

impl<'buf> BoundedJsonWriter<'buf, 'static> {
    /// Creates a bounded JSON-escaping writer targeting `buf`.
    #[must_use]
    pub fn new(buf: &'buf mut [u8]) -> Self {
        Self::with_suffix(buf, "")
    }
}

impl<'buf, 'suf> BoundedJsonWriter<'buf, 'suf> {
    /// Creates a bounded JSON-escaping writer targeting `buf` with an optional
    /// truncation `suffix`, reserved only once JSON-escaped output overflows `buf`
    /// and then appended by [`Self::finish`]. See the
    /// [module documentation](self#truncation-suffix) for the full rule.
    ///
    /// `suffix` is copied verbatim, not escaped. For the same input, the retained
    /// prefix is the one [`crate::json::clamp_str_json_escaped_for_suffix`] plans
    /// with `suffix.len()` reserved bytes.
    ///
    /// # Examples
    ///
    /// ```
    /// use core::fmt::Write as _;
    /// use strfence::stream_encode::BoundedJsonWriter;
    ///
    /// // `a"b` escapes to 4 bytes and fits, so no room is given to the suffix.
    /// let mut buf = [0_u8; 4];
    /// let mut writer = BoundedJsonWriter::with_suffix(&mut buf, "...");
    /// write!(writer, "a\"b").unwrap();
    /// let res = writer.finish();
    /// assert_eq!(res.text(), "a\\\"b");
    /// assert!(!res.suffix_applied());
    ///
    /// // One more byte overflows: the 2-byte `\"` is dropped whole to fit "...".
    /// let mut buf = [0_u8; 4];
    /// let mut writer = BoundedJsonWriter::with_suffix(&mut buf, "...");
    /// write!(writer, "a\"bc").unwrap();
    /// let res = writer.finish();
    /// assert_eq!(res.text(), "a...");
    /// assert_eq!(res.retained_raw_bytes(), 1);
    /// assert_eq!(res.dropped_bytes(), 3);
    /// assert!(res.suffix_applied());
    /// ```
    #[must_use]
    pub fn with_suffix(buf: &'buf mut [u8], suffix: &'suf str) -> Self {
        Self {
            payload: Payload::new(buf, suffix),
            original_len: 0,
            truncated: false,
        }
    }

    /// Returns the total encoded byte capacity of the underlying buffer.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.payload.capacity()
    }

    /// Returns the number of JSON-escaped UTF-8 bytes written into the buffer
    /// so far.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.payload.filled
    }

    /// Returns the number of raw unencoded input bytes represented by the
    /// bytes written so far.
    #[must_use]
    pub const fn retained_raw_bytes(&self) -> usize {
        self.payload.retained_raw_bytes
    }

    /// Returns the same count as [`Self::retained_raw_bytes`], under the name
    /// every write and streaming result shares.
    #[must_use]
    pub const fn raw_prefix_len(&self) -> usize {
        self.payload.retained_raw_bytes
    }

    /// Returns the total number of raw unencoded formatted bytes passed to this
    /// writer so far, saturating at `usize::MAX`.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether formatted output has exceeded [`Self::capacity`] after
    /// JSON escaping.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.truncated
    }

    /// Finalizes the JSON-escaped output, appending the truncation suffix when
    /// it applies, and returns an [`EncodedWriteResult`] borrowing from `buf`.
    #[must_use]
    pub fn finish(self) -> EncodedWriteResult<'buf> {
        self.payload.finish(self.original_len, self.truncated)
    }
}

impl fmt::Write for BoundedJsonWriter<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.is_empty() {
            return Ok(());
        }
        self.original_len = self.original_len.saturating_add(s.len());
        if self.truncated {
            return Ok(());
        }

        let bytes = s.as_bytes();
        let mut i = 0_usize;

        while i < bytes.len() {
            let plain_start = i;
            while i < bytes.len() && is_plain_json_byte(bytes[i]) {
                i += 1;
            }
            if i > plain_start && !self.payload.push_run(&s[plain_start..i]) {
                self.truncated = true;
                return Ok(());
            }
            let Some(&b) = bytes.get(i) else {
                break;
            };
            let fits = match json_short_escape(b) {
                Some(escape) => self.payload.push_unit(escape, 1),
                None => self.payload.push_unit(&json_control_escape(b), 1),
            };
            if !fits {
                self.truncated = true;
                return Ok(());
            }
            i += 1;
        }
        Ok(())
    }
}

/// Zero-allocation bounded [`core::fmt::Write`] adapter emitting RFC 3986
/// percent-encoded ASCII directly into a caller-owned byte slice.
///
/// Unreserved bytes (`A-Z`, `a-z`, `0-9`, `-`, `.`, `_`, `~`) pass through
/// verbatim; all other bytes are encoded as uppercase `%XX` triplets. Multi-byte
/// UTF-8 scalars are encoded atomically (6, 9, or 12 bytes) and never split
/// across a Unicode scalar or `%XX` triplet.
///
/// # Examples
///
/// ```
/// use core::fmt::Write as _;
/// use strfence::stream_encode::BoundedUrlWriter;
///
/// let mut buf = [0_u8; 8];
/// let mut writer = BoundedUrlWriter::new(&mut buf);
/// write!(writer, "a ").unwrap();
/// write!(writer, "é").unwrap();
///
/// // 'a' (1 B) + "%20" (3 B) = 4 B; 'é' needs 6 B (total 10 > 8).
/// let res = writer.finish();
/// assert_eq!(res.text(), "a%20");
/// assert_eq!(res.written_bytes(), 4);
/// assert_eq!(res.retained_raw_bytes(), 2);
/// assert_eq!(res.original_len(), 4);
/// assert_eq!(res.dropped_bytes(), 2);
/// assert!(res.was_truncated());
/// ```
pub struct BoundedUrlWriter<'buf, 'suf> {
    payload: Payload<'buf, 'suf, 0>,
    original_len: usize,
    truncated: bool,
}

impl fmt::Debug for BoundedUrlWriter<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundedUrlWriter")
            .field("capacity", &self.capacity())
            .field("written_bytes", &self.payload.filled)
            .field("retained_raw_bytes", &self.payload.retained_raw_bytes)
            .field("original_len", &self.original_len)
            .field("was_truncated", &self.truncated)
            .field("suffix_len", &self.payload.suffix.len())
            .finish_non_exhaustive()
    }
}

impl<'buf> BoundedUrlWriter<'buf, 'static> {
    /// Creates a bounded RFC 3986 percent-encoding writer targeting `buf`.
    #[must_use]
    pub fn new(buf: &'buf mut [u8]) -> Self {
        Self::with_suffix(buf, "")
    }
}

impl<'buf, 'suf> BoundedUrlWriter<'buf, 'suf> {
    /// Creates a bounded RFC 3986 percent-encoding writer targeting `buf` with an
    /// optional truncation `suffix`, reserved only once percent-encoded output
    /// overflows `buf` and then appended by [`Self::finish`]. See the
    /// [module documentation](self#truncation-suffix) for the full rule.
    ///
    /// `suffix` is copied verbatim, not encoded. For the same input, the retained
    /// prefix is the one [`crate::url::clamp_str_percent_encoded_for_suffix`] plans
    /// with `suffix.len()` reserved bytes.
    ///
    /// # Examples
    ///
    /// ```
    /// use core::fmt::Write as _;
    /// use strfence::stream_encode::BoundedUrlWriter;
    ///
    /// // "a%C3%A9%20" fills all 10 bytes; 'b' overflows, and 'é' is dropped whole to
    /// // make room for the ellipsis, which is passed already percent-encoded.
    /// let mut buf = [0_u8; 10];
    /// let mut writer = BoundedUrlWriter::with_suffix(&mut buf, "%E2%80%A6");
    /// write!(writer, "aé b").unwrap();
    /// let res = writer.finish();
    /// assert_eq!(res.text(), "a%E2%80%A6");
    /// assert_eq!(res.written_bytes(), 10);
    /// assert_eq!(res.retained_raw_bytes(), 1);
    /// assert_eq!(res.dropped_bytes(), 4);
    /// assert!(res.suffix_applied());
    /// ```
    #[must_use]
    pub fn with_suffix(buf: &'buf mut [u8], suffix: &'suf str) -> Self {
        Self {
            payload: Payload::new(buf, suffix),
            original_len: 0,
            truncated: false,
        }
    }

    /// Returns the total encoded byte capacity of the underlying buffer.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.payload.capacity()
    }

    /// Returns the number of percent-encoded ASCII bytes written into the
    /// buffer so far.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.payload.filled
    }

    /// Returns the number of raw unencoded input bytes represented by the
    /// bytes written so far.
    #[must_use]
    pub const fn retained_raw_bytes(&self) -> usize {
        self.payload.retained_raw_bytes
    }

    /// Returns the same count as [`Self::retained_raw_bytes`], under the name
    /// every write and streaming result shares.
    #[must_use]
    pub const fn raw_prefix_len(&self) -> usize {
        self.payload.retained_raw_bytes
    }

    /// Returns the total number of raw unencoded formatted bytes passed to this
    /// writer so far, saturating at `usize::MAX`.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether formatted output has exceeded [`Self::capacity`] after
    /// percent-encoding.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.truncated
    }

    /// Finalizes the percent-encoded output, appending the truncation suffix when
    /// it applies, and returns an [`EncodedWriteResult`] borrowing from `buf`.
    #[must_use]
    pub fn finish(self) -> EncodedWriteResult<'buf> {
        self.payload.finish(self.original_len, self.truncated)
    }
}

impl fmt::Write for BoundedUrlWriter<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.is_empty() {
            return Ok(());
        }
        self.original_len = self.original_len.saturating_add(s.len());
        if self.truncated {
            return Ok(());
        }

        let bytes = s.as_bytes();
        let mut i = 0_usize;

        while i < bytes.len() {
            let plain_start = i;
            while i < bytes.len() && is_unreserved_url_byte(bytes[i]) {
                i += 1;
            }
            if i > plain_start && !self.payload.push_run(&s[plain_start..i]) {
                self.truncated = true;
                return Ok(());
            }
            let Some(&lead) = bytes.get(i) else {
                break;
            };
            let raw_len = utf8_scalar_len(lead);
            let Some(triplets) = self.payload.claim_unit(raw_len * 3, raw_len) else {
                self.truncated = true;
                return Ok(());
            };
            for (triplet, &byte) in triplets.chunks_exact_mut(3).zip(&bytes[i..]) {
                triplet.copy_from_slice(&percent_encode_byte(byte));
            }
            i += raw_len;
        }
        Ok(())
    }
}

/// Zero-allocation bounded [`core::fmt::Write`] adapter emitting XML/HTML-escaped
/// UTF-8 directly into a caller-owned byte slice.
///
/// Escapes `&` (`&amp;`), `<` (`&lt;`), `>` (`&gt;`), `"` (`&quot;`), and `'`
/// (`&#39;`), leaving all other valid UTF-8 scalars verbatim. Never half-emits
/// an entity reference or splits a Unicode scalar value.
///
/// # Examples
///
/// ```
/// use core::fmt::Write as _;
/// use strfence::stream_encode::BoundedXmlWriter;
///
/// let mut buf = [0_u8; 8];
/// let mut writer = BoundedXmlWriter::new(&mut buf);
/// write!(writer, "a&").unwrap();
/// write!(writer, "🦀").unwrap();
///
/// // 'a' (1 B) + "&amp;" (5 B) = 6 B; '🦀' needs 4 B (total 10 > 8).
/// let res = writer.finish();
/// assert_eq!(res.text(), "a&amp;");
/// assert_eq!(res.written_bytes(), 6);
/// assert_eq!(res.retained_raw_bytes(), 2);
/// assert_eq!(res.original_len(), 6);
/// assert_eq!(res.dropped_bytes(), 4);
/// assert!(res.was_truncated());
/// ```
pub struct BoundedXmlWriter<'buf, 'suf> {
    payload: Payload<'buf, 'suf, 0>,
    original_len: usize,
    truncated: bool,
}

impl fmt::Debug for BoundedXmlWriter<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundedXmlWriter")
            .field("capacity", &self.capacity())
            .field("written_bytes", &self.payload.filled)
            .field("retained_raw_bytes", &self.payload.retained_raw_bytes)
            .field("original_len", &self.original_len)
            .field("was_truncated", &self.truncated)
            .field("suffix_len", &self.payload.suffix.len())
            .finish_non_exhaustive()
    }
}

impl<'buf> BoundedXmlWriter<'buf, 'static> {
    /// Creates a bounded XML/HTML-escaping writer targeting `buf`.
    #[must_use]
    pub fn new(buf: &'buf mut [u8]) -> Self {
        Self::with_suffix(buf, "")
    }
}

impl<'buf, 'suf> BoundedXmlWriter<'buf, 'suf> {
    /// Creates a bounded XML/HTML-escaping writer targeting `buf` with an optional
    /// truncation `suffix`, reserved only once XML/HTML-escaped output overflows
    /// `buf` and then appended by [`Self::finish`]. See the
    /// [module documentation](self#truncation-suffix) for the full rule.
    ///
    /// `suffix` is copied verbatim, not escaped. For the same input, the retained
    /// prefix is the one [`crate::xml::clamp_str_xml_escaped_for_suffix`] plans with
    /// `suffix.len()` reserved bytes.
    ///
    /// # Examples
    ///
    /// ```
    /// use core::fmt::Write as _;
    /// use strfence::stream_encode::BoundedXmlWriter;
    ///
    /// // 'a' (1 B) + "&lt;" (4 B) fits; "bcd" overflows, and the entity is dropped
    /// // whole because only 4 of the 7 bytes are left beside "...".
    /// let mut buf = [0_u8; 7];
    /// let mut writer = BoundedXmlWriter::with_suffix(&mut buf, "...");
    /// write!(writer, "a<bcd").unwrap();
    /// let res = writer.finish();
    /// assert_eq!(res.text(), "a...");
    /// assert_eq!(res.retained_raw_bytes(), 1);
    /// assert_eq!(res.dropped_bytes(), 4);
    /// assert!(res.suffix_applied());
    /// ```
    #[must_use]
    pub fn with_suffix(buf: &'buf mut [u8], suffix: &'suf str) -> Self {
        Self {
            payload: Payload::new(buf, suffix),
            original_len: 0,
            truncated: false,
        }
    }

    /// Returns the total encoded byte capacity of the underlying buffer.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.payload.capacity()
    }

    /// Returns the number of XML/HTML-escaped UTF-8 bytes written into the
    /// buffer so far.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.payload.filled
    }

    /// Returns the number of raw unencoded input bytes represented by the
    /// bytes written so far.
    #[must_use]
    pub const fn retained_raw_bytes(&self) -> usize {
        self.payload.retained_raw_bytes
    }

    /// Returns the same count as [`Self::retained_raw_bytes`], under the name
    /// every write and streaming result shares.
    #[must_use]
    pub const fn raw_prefix_len(&self) -> usize {
        self.payload.retained_raw_bytes
    }

    /// Returns the total number of raw unencoded formatted bytes passed to this
    /// writer so far, saturating at `usize::MAX`.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether formatted output has exceeded [`Self::capacity`] after
    /// XML/HTML escaping.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.truncated
    }

    /// Finalizes the XML/HTML-escaped output, appending the truncation suffix when
    /// it applies, and returns an [`EncodedWriteResult`] borrowing from `buf`.
    #[must_use]
    pub fn finish(self) -> EncodedWriteResult<'buf> {
        self.payload.finish(self.original_len, self.truncated)
    }
}

impl fmt::Write for BoundedXmlWriter<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.is_empty() {
            return Ok(());
        }
        self.original_len = self.original_len.saturating_add(s.len());
        if self.truncated {
            return Ok(());
        }

        let bytes = s.as_bytes();
        let mut i = 0_usize;

        while i < bytes.len() {
            let plain_start = i;
            while i < bytes.len() && xml_escape_entity(bytes[i]).is_none() {
                i += 1;
            }
            if i > plain_start && !self.payload.push_run(&s[plain_start..i]) {
                self.truncated = true;
                return Ok(());
            }
            let Some(entity) = bytes.get(i).copied().and_then(xml_escape_entity) else {
                break;
            };
            if !self.payload.push_unit(entity, 1) {
                self.truncated = true;
                return Ok(());
            }
            i += 1;
        }
        Ok(())
    }
}

/// The finalized result of streaming C-FFI UTF-8 formatting into a
/// caller-owned buffer via [`BoundedCStrWriter`].
///
/// The result borrows the caller's byte buffer and cannot outlive it.
/// `AsRef<str>`, `AsRef<[u8]>`, and [`core::fmt::Display`] view [`Self::text`]
/// (the valid UTF-8 payload without the trailing `\0`); use
/// [`Self::bytes_with_nul`] when passing a NUL-terminated byte slice across
/// C-FFI. When a truncation suffix was appended, [`Self::text`] and
/// [`Self::written_bytes`] include it while [`Self::retained_raw_bytes`],
/// [`Self::dropped_bytes`], and [`Self::was_truncated`] describe the formatted
/// input alone.
///
/// ```compile_fail
/// use core::fmt::Write as _;
/// use strfence::stream_encode::BoundedCStrWriter;
///
/// let result = {
///     let mut buf = [0_u8; 8];
///     let mut writer = BoundedCStrWriter::until_nul(&mut buf);
///     write!(writer, "hello").unwrap();
///     writer.finish()
/// };
/// assert_eq!(result.text(), "hello");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct BoundedCStrResult<'a> {
    text: &'a str,
    bytes_with_nul: &'a [u8],
    retained_raw_bytes: usize,
    original_len: usize,
    was_truncated: bool,
    had_nul: bool,
    suffix_applied: bool,
}

impl fmt::Debug for BoundedCStrResult<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundedCStrResult")
            .field("written_bytes", &self.text.len())
            .field("bytes_with_nul_len", &self.bytes_with_nul.len())
            .field("retained_raw_bytes", &self.retained_raw_bytes)
            .field("original_len", &self.original_len)
            .field("was_truncated", &self.was_truncated)
            .field("nul_terminated", &self.nul_terminated())
            .field("had_nul", &self.had_nul)
            .field("suffix_applied", &self.suffix_applied)
            .finish_non_exhaustive()
    }
}

impl<'a> BoundedCStrResult<'a> {
    /// Returns the valid NUL-free UTF-8 payload written into the caller's
    /// buffer, excluding the trailing `\0` terminator and including any appended
    /// truncation suffix.
    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.text
    }

    /// Returns the NUL-terminated byte slice including the trailing `\0`
    /// terminator, or `&[]` if the caller's buffer was empty.
    #[must_use]
    pub const fn bytes_with_nul(&self) -> &'a [u8] {
        self.bytes_with_nul
    }

    /// Returns the number of UTF-8 payload bytes written into the caller's
    /// buffer (excluding the trailing `\0`), equal to `self.text().len()` and
    /// including any appended truncation suffix.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.text.len()
    }

    /// Returns the number of raw formatted input bytes represented by the
    /// payload before any appended truncation suffix.
    #[must_use]
    pub const fn retained_raw_bytes(&self) -> usize {
        self.retained_raw_bytes
    }

    /// Returns the same count as [`Self::retained_raw_bytes`], under the name
    /// every write and streaming result shares.
    #[must_use]
    pub const fn raw_prefix_len(&self) -> usize {
        self.retained_raw_bytes
    }

    /// Returns the total number of raw formatted bytes passed across all
    /// `write_str` calls, saturating at `usize::MAX`.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether payload capacity or an interior `\0` omitted any
    /// formatted input bytes.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.was_truncated
    }

    /// Returns the number of raw formatted input bytes omitted from the payload
    /// (`original_len().saturating_sub(retained_raw_bytes())`); an appended
    /// truncation suffix is not counted.
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len.saturating_sub(self.retained_raw_bytes)
    }

    /// Returns whether a trailing `\0` terminator was written (`false` only
    /// when the caller's buffer was empty).
    #[must_use]
    pub const fn nul_terminated(&self) -> bool {
        // A non-empty buffer always yields `payload + \0`; an empty one yields `&[]`.
        !self.bytes_with_nul.is_empty()
    }

    /// Returns whether an interior `\0` stopped the output under
    /// [`BoundedCStrWriter::until_nul`], or whether the retained output contains a
    /// U+FFFD that replaced one under [`BoundedCStrWriter::nul_sanitized`].
    #[must_use]
    pub const fn had_nul(&self) -> bool {
        self.had_nul
    }

    /// Returns whether a non-empty truncation suffix was appended to [`Self::text`].
    /// That happens only when payload capacity (never an interior `\0` under
    /// [`BoundedCStrWriter::until_nul`]) truncated the formatted input and the
    /// suffix fits within the payload capacity.
    #[must_use]
    pub const fn suffix_applied(&self) -> bool {
        self.suffix_applied
    }
}

impl AsRef<str> for BoundedCStrResult<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.text
    }
}

impl AsRef<[u8]> for BoundedCStrResult<'_> {
    /// Returns the UTF-8 payload bytes without the trailing `\0`, matching
    /// [`Self::text`] and `AsRef<str>`. Use [`Self::bytes_with_nul`] for the
    /// NUL-terminated byte slice.
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.text.as_bytes()
    }
}

impl fmt::Display for BoundedCStrResult<'_> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CStrPolicy {
    UntilNul,
    NulSanitized,
}

/// Zero-allocation bounded [`core::fmt::Write`] adapter formatting NUL-free
/// UTF-8 into a caller-owned C-FFI byte buffer with a trailing `\0` terminator.
///
/// Mirrors [`crate::cstr`]'s two FFI policies:
///
/// - [`Self::until_nul`] stops immediately before the first interior `\0` byte
///   or when the next scalar exceeds payload capacity
///   (`buf.len().saturating_sub(1)`).
/// - [`Self::nul_sanitized`] replaces each interior `\0` byte atomically with
///   U+FFFD (`\xEF\xBF\xBD`, 3 bytes) within payload capacity
///   (`buf.len().saturating_sub(1)`).
///
/// On [`Self::finish`], writes a trailing `\0` byte immediately after the
/// payload whenever `!buf.is_empty()`.
///
/// [`Self::until_nul_with_suffix`] and [`Self::nul_sanitized_with_suffix`] add an
/// optional truncation `suffix`, mirroring [`crate::writer::BoundedWriter::with_suffix`]:
///
/// - The suffix is not reserved up front. The moment formatted output overflows
///   the payload capacity, the retained prefix backs off to the longest Unicode
///   scalar boundary fitting within `payload_capacity() - suffix.len()` (the
///   position tracked before the overflow, so U+FFFD replacements are never
///   split either) and later payload is ignored.
/// - [`Self::finish`] appends `suffix` directly before the `\0` when payload
///   capacity truncated the formatted input, `suffix` is non-empty, and
///   `suffix.len() <= payload_capacity()` (`suffix_applied() == true` on the
///   result). Under `until_nul` an interior `\0` stop keeps the whole
///   NUL-fenced prefix and never gains a suffix.
/// - When `suffix.len() > payload_capacity()`, the retained prefix is empty and
///   the suffix is omitted (`suffix_applied() == false`), exactly as
///   [`crate::writer::BoundedWriter::finish`] does. No panic occurs.
/// - Passing an empty suffix (`""`) behaves identically to the plain
///   constructors. `suffix` is copied verbatim and must not contain `\0`.
/// - Because the reservation is made only once output overflows, bytes past the
///   `\0` may hold payload written before the prefix backed off; only
///   [`BoundedCStrResult::bytes_with_nul`] is meaningful.
///
/// # Examples
///
/// ```
/// use core::fmt::Write as _;
/// use strfence::stream_encode::BoundedCStrWriter;
///
/// let mut buf = [0xAA_u8; 6];
/// let mut writer = BoundedCStrWriter::nul_sanitized(&mut buf);
/// write!(writer, "a\0").unwrap();
/// write!(writer, "bc").unwrap();
///
/// // Payload cap is 5 B: 'a' (1 B) + U+FFFD (3 B) + 'b' (1 B) = 5 B, then '\0'.
/// let res = writer.finish();
/// assert_eq!(res.text(), "a\u{FFFD}b");
/// assert_eq!(res.bytes_with_nul(), b"a\xEF\xBF\xBDb\0");
/// assert_eq!(res.written_bytes(), 5);
/// assert_eq!(res.retained_raw_bytes(), 3);
/// assert_eq!(res.original_len(), 4);
/// assert_eq!(res.dropped_bytes(), 1);
/// assert!(res.nul_terminated());
/// assert!(res.had_nul());
/// assert!(res.was_truncated());
/// assert!(!res.suffix_applied());
///
/// let mut buf = [0xAA_u8; 8];
/// let mut writer = BoundedCStrWriter::until_nul_with_suffix(&mut buf, "...");
/// write!(writer, "caf\u{E9} world").unwrap();
/// // Payload cap is 7 B and "..." takes 3 of it once "é" does not fit: "caf" + "...".
/// let res = writer.finish();
/// assert_eq!(res.bytes_with_nul(), b"caf...\0");
/// assert_eq!(res.written_bytes(), 6);
/// assert_eq!(res.retained_raw_bytes(), 3);
/// assert!(res.suffix_applied());
/// ```
pub struct BoundedCStrWriter<'buf, 'suf> {
    payload: Payload<'buf, 'suf, 1>,
    policy: CStrPolicy,
    original_len: usize,
    truncated: bool,
    had_nul: bool,
}

impl fmt::Debug for BoundedCStrWriter<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundedCStrWriter")
            .field("policy", &self.policy)
            .field("capacity", &self.capacity())
            .field("payload_capacity", &self.payload_capacity())
            .field("written_bytes", &self.payload.filled)
            .field("retained_raw_bytes", &self.payload.retained_raw_bytes)
            .field("original_len", &self.original_len)
            .field("was_truncated", &self.truncated)
            .field("had_nul", &self.had_nul)
            .field("suffix_len", &self.payload.suffix.len())
            .finish_non_exhaustive()
    }
}

impl<'buf> BoundedCStrWriter<'buf, 'static> {
    /// Creates a bounded C-FFI writer that stops immediately before the first
    /// interior `\0` byte or when the next scalar exceeds payload capacity
    /// (`buf.len().saturating_sub(1)`).
    #[must_use]
    pub fn until_nul(buf: &'buf mut [u8]) -> Self {
        Self::with_policy(buf, CStrPolicy::UntilNul, "")
    }

    /// Creates a bounded C-FFI writer that replaces each interior `\0` byte
    /// atomically with U+FFFD (`\xEF\xBF\xBD`, 3 bytes) within payload capacity
    /// (`buf.len().saturating_sub(1)`).
    #[must_use]
    pub fn nul_sanitized(buf: &'buf mut [u8]) -> Self {
        Self::with_policy(buf, CStrPolicy::NulSanitized, "")
    }
}

impl<'buf, 'suf> BoundedCStrWriter<'buf, 'suf> {
    fn with_policy(buf: &'buf mut [u8], policy: CStrPolicy, suffix: &'suf str) -> Self {
        Self {
            payload: Payload::new(buf, suffix),
            policy,
            original_len: 0,
            truncated: false,
            had_nul: false,
        }
    }

    /// Creates a bounded C-FFI writer with the [`Self::until_nul`] policy and an
    /// optional truncation `suffix` appended before the `\0` when payload
    /// capacity truncates the formatted input. An interior `\0` stop never
    /// gains the suffix. See the type documentation for the reservation rule.
    #[must_use]
    pub fn until_nul_with_suffix(buf: &'buf mut [u8], suffix: &'suf str) -> Self {
        Self::with_policy(buf, CStrPolicy::UntilNul, suffix)
    }

    /// Creates a bounded C-FFI writer with the [`Self::nul_sanitized`] policy and
    /// an optional truncation `suffix` appended before the `\0` when payload
    /// capacity truncates the formatted input. See the type documentation for
    /// the reservation rule.
    #[must_use]
    pub fn nul_sanitized_with_suffix(buf: &'buf mut [u8], suffix: &'suf str) -> Self {
        Self::with_policy(buf, CStrPolicy::NulSanitized, suffix)
    }

    /// Returns the total byte capacity of the underlying buffer, including the
    /// reserved trailing `\0` byte (if any).
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.payload.buf.len()
    }

    /// Returns the maximum number of UTF-8 payload bytes that can fit before
    /// the trailing `\0` terminator (`capacity().saturating_sub(1)`). A
    /// truncation suffix is carved out of this capacity only once output
    /// overflows, so it is not subtracted here.
    #[must_use]
    pub const fn payload_capacity(&self) -> usize {
        self.payload.capacity()
    }

    /// Returns the number of UTF-8 payload bytes written into the buffer so
    /// far, excluding the trailing `\0`.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.payload.filled
    }

    /// Returns the number of raw formatted input bytes represented by the
    /// payload written so far.
    #[must_use]
    pub const fn retained_raw_bytes(&self) -> usize {
        self.payload.retained_raw_bytes
    }

    /// Returns the same count as [`Self::retained_raw_bytes`], under the name
    /// every write and streaming result shares.
    #[must_use]
    pub const fn raw_prefix_len(&self) -> usize {
        self.payload.retained_raw_bytes
    }

    /// Returns the total number of raw formatted bytes passed to this writer so
    /// far, saturating at `usize::MAX`.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether payload capacity or an interior `\0` has caused
    /// truncation.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.truncated
    }

    /// Returns whether an interior `\0` stopped the output under
    /// [`Self::until_nul`], or whether the retained output contains a U+FFFD that
    /// replaced one under [`Self::nul_sanitized`]. A replacement that reserving
    /// the suffix dropped no longer counts, so this can return to `false`.
    #[must_use]
    pub const fn had_nul(&self) -> bool {
        self.had_nul
    }

    /// Returns whether truncation of this writer came from payload capacity
    /// rather than from an interior `\0` stop, which is the only case that
    /// appends the suffix.
    fn truncated_by_capacity(&self) -> bool {
        self.truncated && !(self.policy == CStrPolicy::UntilNul && self.had_nul)
    }

    /// Finalizes the formatted output, appending the truncation suffix when
    /// payload capacity truncated the input, writing a trailing `\0` terminator
    /// whenever `!buf.is_empty()`, and returning a [`BoundedCStrResult`]
    /// borrowing from `buf`.
    #[must_use]
    pub fn finish(mut self) -> BoundedCStrResult<'buf> {
        if self.payload.buf.is_empty() {
            return BoundedCStrResult {
                text: "",
                bytes_with_nul: &[],
                retained_raw_bytes: 0,
                original_len: self.original_len,
                was_truncated: self.truncated,
                had_nul: false,
                suffix_applied: false,
            };
        }
        let suffix_applied = self.truncated_by_capacity() && self.payload.append_suffix();
        let written = self.payload.filled;
        self.payload.buf[written] = 0;
        let buf: &'buf [u8] = self.payload.buf;
        let bytes_with_nul = &buf[..=written];
        let text = core::str::from_utf8(&buf[..written]).unwrap_or("");
        BoundedCStrResult {
            text,
            bytes_with_nul,
            retained_raw_bytes: self.payload.retained_raw_bytes,
            original_len: self.original_len,
            was_truncated: self.truncated,
            had_nul: self.had_nul,
            suffix_applied,
        }
    }

    fn write_str_until_nul(&mut self, s: &str) {
        if self.payload.buf.is_empty() {
            self.truncated = true;
            return;
        }
        let remaining = self.payload_capacity() - self.payload.filled;
        let bytes = s.as_bytes();
        // Scan up to `remaining + 1` bytes so a `\0` sitting immediately at the
        // payload boundary (`pos == remaining`) is still classified as
        // truncated-at-NUL, matching `crate::cstr::write_cstr_prefix`.
        let scan_end = bytes.len().min(remaining.saturating_add(1));
        if let Some(nul_pos) = bytes[..scan_end].iter().position(|&b| b == 0) {
            // `nul_pos <= remaining`, so the run always fits, and a `\0` stop keeps the
            // whole NUL-fenced prefix: no suffix is reserved.
            self.payload.push_run(&s[..nul_pos]);
            self.had_nul = true;
            self.truncated = true;
            return;
        }
        if !self.payload.push_run(s) {
            self.truncated = true;
        }
    }

    /// Records a capacity overflow under the sanitizing policy. The back-off can drop the
    /// only U+FFFD, so `had_nul` is read from what is retained: a replacement is the one
    /// unit that fills more payload bytes than the input bytes it stands for.
    fn truncate_nul_sanitized(&mut self) {
        self.truncated = true;
        self.had_nul = self.payload.filled > self.payload.retained_raw_bytes;
    }

    fn write_str_nul_sanitized(&mut self, s: &str) {
        let bytes = s.as_bytes();
        let mut i = 0_usize;

        while i < bytes.len() {
            let plain_start = i;
            while i < bytes.len() && bytes[i] != 0 {
                i += 1;
            }
            if i > plain_start && !self.payload.push_run(&s[plain_start..i]) {
                self.truncate_nul_sanitized();
                return;
            }
            if i < bytes.len() {
                if !self.payload.push_unit(&REPLACEMENT_UTF8, 1) {
                    self.truncate_nul_sanitized();
                    return;
                }
                self.had_nul = true;
                i += 1;
            }
        }
    }
}

impl fmt::Write for BoundedCStrWriter<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.is_empty() {
            return Ok(());
        }
        self.original_len = self.original_len.saturating_add(s.len());
        if self.truncated {
            return Ok(());
        }
        match self.policy {
            CStrPolicy::UntilNul => self.write_str_until_nul(s),
            CStrPolicy::NulSanitized => self.write_str_nul_sanitized(s),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use core::fmt::Write as _;

    use super::{BoundedCStrWriter, BoundedJsonWriter, BoundedUrlWriter, BoundedXmlWriter};

    #[test]
    fn original_len_saturates_without_overflow_or_underflow_on_all_writers() {
        // BoundedJsonWriter
        let mut buf = [0_u8; 4];
        let mut w = BoundedJsonWriter::new(&mut buf);
        w.write_str("a\"").unwrap();
        w.original_len = usize::MAX - 1;
        w.write_str("bc").unwrap();
        w.write_str("tail").unwrap();
        let res = w.finish();
        assert_eq!(res.text(), "a\\\"b");
        assert_eq!(res.written_bytes(), 4);
        assert_eq!(res.retained_raw_bytes(), 3);
        assert_eq!(res.original_len(), usize::MAX);
        assert_eq!(res.dropped_bytes(), usize::MAX - 3);
        assert!(res.was_truncated());

        // BoundedUrlWriter
        let mut buf = [0_u8; 4];
        let mut w = BoundedUrlWriter::new(&mut buf);
        w.write_str("a ").unwrap();
        w.original_len = usize::MAX - 1;
        w.write_str("bc").unwrap();
        let res = w.finish();
        assert_eq!(res.text(), "a%20");
        assert_eq!(res.written_bytes(), 4);
        assert_eq!(res.retained_raw_bytes(), 2);
        assert_eq!(res.original_len(), usize::MAX);
        assert_eq!(res.dropped_bytes(), usize::MAX - 2);
        assert!(res.was_truncated());

        // BoundedXmlWriter
        let mut buf = [0_u8; 5];
        let mut w = BoundedXmlWriter::new(&mut buf);
        w.write_str("a<").unwrap();
        w.original_len = usize::MAX - 1;
        w.write_str("bc").unwrap();
        let res = w.finish();
        assert_eq!(res.text(), "a&lt;");
        assert_eq!(res.written_bytes(), 5);
        assert_eq!(res.retained_raw_bytes(), 2);
        assert_eq!(res.original_len(), usize::MAX);
        assert_eq!(res.dropped_bytes(), usize::MAX - 2);
        assert!(res.was_truncated());

        // BoundedCStrWriter::until_nul
        let mut buf = [0_u8; 4];
        let mut w = BoundedCStrWriter::until_nul(&mut buf);
        w.write_str("ab").unwrap();
        w.original_len = usize::MAX - 1;
        w.write_str("\0cd").unwrap();
        let res = w.finish();
        assert_eq!(res.text(), "ab");
        assert_eq!(res.bytes_with_nul(), b"ab\0");
        assert_eq!(res.retained_raw_bytes(), 2);
        assert_eq!(res.original_len(), usize::MAX);
        assert_eq!(res.dropped_bytes(), usize::MAX - 2);
        assert!(res.was_truncated());
        assert!(res.had_nul());
        assert!(res.nul_terminated());

        // BoundedCStrWriter::nul_sanitized
        let mut buf = [0_u8; 5];
        let mut w = BoundedCStrWriter::nul_sanitized(&mut buf);
        w.write_str("a\0").unwrap();
        w.original_len = usize::MAX - 1;
        w.write_str("bc").unwrap();
        let res = w.finish();
        assert_eq!(res.text(), "a\u{FFFD}");
        assert_eq!(res.bytes_with_nul(), b"a\xEF\xBF\xBD\0");
        assert_eq!(res.retained_raw_bytes(), 2);
        assert_eq!(res.original_len(), usize::MAX);
        assert_eq!(res.dropped_bytes(), usize::MAX - 2);
        assert!(res.was_truncated());
        assert!(res.had_nul());
        assert!(res.nul_terminated());
    }
}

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
//!   whenever the buffer is non-empty. The `*_with_suffix` constructors also
//!   append a truncation suffix such as `"..."` before the `\0` when payload
//!   capacity, never an interior `\0`, cut the output, reserving its room only
//!   once output overflows, like [`crate::writer::BoundedWriter::with_suffix`].
//!
//! Every writer implements [`core::fmt::Write`] infallibly (always returning
//! `Ok(())`). Once an encoded scalar cannot fit in the remaining capacity (or
//! an interior `\0` terminates [`BoundedCStrWriter::until_nul`]), the writer
//! latches truncation and ignores subsequent payload bytes while continuing to
//! accumulate the raw unencoded byte count in `original_len()` (saturating at
//! `usize::MAX`). Empty writes (`""`) never trigger truncation, even at exact
//! capacity.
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

/// Copies a contiguous run of verbatim UTF-8 bytes into `buf[..limit]`,
/// backing off to a Unicode scalar boundary when `run` exceeds remaining
/// capacity. Returns `true` if the entire run fit, or `false` if truncated.
#[inline]
fn copy_plain_utf8_run(
    buf: &mut [u8],
    limit: usize,
    filled: &mut usize,
    retained_raw_bytes: &mut usize,
    run: &str,
) -> bool {
    let remaining = limit - *filled;
    let bytes = run.as_bytes();
    if bytes.len() <= remaining {
        let end = *filled + bytes.len();
        buf[*filled..end].copy_from_slice(bytes);
        *filled = end;
        *retained_raw_bytes += bytes.len();
        true
    } else {
        let take = floor_char_boundary(run, remaining);
        if take > 0 {
            let end = *filled + take;
            buf[*filled..end].copy_from_slice(&bytes[..take]);
            *filled = end;
            *retained_raw_bytes += take;
        }
        false
    }
}

/// The finalized result of streaming encoded UTF-8 formatting into a
/// caller-owned buffer via [`BoundedJsonWriter`], [`BoundedUrlWriter`], or
/// [`BoundedXmlWriter`].
///
/// The result borrows the caller's byte buffer and cannot outlive it.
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
}

impl fmt::Debug for EncodedWriteResult<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncodedWriteResult")
            .field("written_bytes", &self.text.len())
            .field("retained_raw_bytes", &self.retained_raw_bytes)
            .field("original_len", &self.original_len)
            .field("was_truncated", &self.was_truncated)
            .finish_non_exhaustive()
    }
}

impl<'a> EncodedWriteResult<'a> {
    /// Returns the valid encoded UTF-8 output written into the caller's buffer.
    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.text
    }

    /// Returns the number of encoded UTF-8 bytes written into the caller's
    /// buffer, equal to `self.text().len()`.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.text.len()
    }

    /// Returns the number of raw unencoded formatted input bytes represented by
    /// [`Self::text`].
    #[must_use]
    pub const fn retained_raw_bytes(&self) -> usize {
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
    /// [`Self::text`] (`original_len().saturating_sub(retained_raw_bytes())`).
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len.saturating_sub(self.retained_raw_bytes)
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
pub struct BoundedJsonWriter<'buf> {
    buf: &'buf mut [u8],
    filled: usize,
    retained_raw_bytes: usize,
    original_len: usize,
    truncated: bool,
}

impl fmt::Debug for BoundedJsonWriter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundedJsonWriter")
            .field("capacity", &self.buf.len())
            .field("written_bytes", &self.filled)
            .field("retained_raw_bytes", &self.retained_raw_bytes)
            .field("original_len", &self.original_len)
            .field("was_truncated", &self.truncated)
            .finish_non_exhaustive()
    }
}

impl<'buf> BoundedJsonWriter<'buf> {
    /// Creates a bounded JSON-escaping writer targeting `buf`.
    #[must_use]
    pub fn new(buf: &'buf mut [u8]) -> Self {
        Self {
            buf,
            filled: 0,
            retained_raw_bytes: 0,
            original_len: 0,
            truncated: false,
        }
    }

    /// Returns the total encoded byte capacity of the underlying buffer.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.buf.len()
    }

    /// Returns the number of JSON-escaped UTF-8 bytes written into the buffer
    /// so far.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.filled
    }

    /// Returns the number of raw unencoded input bytes represented by the
    /// bytes written so far.
    #[must_use]
    pub const fn retained_raw_bytes(&self) -> usize {
        self.retained_raw_bytes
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

    /// Finalizes the JSON-escaped output and returns an [`EncodedWriteResult`]
    /// borrowing from `buf`.
    #[must_use]
    pub fn finish(self) -> EncodedWriteResult<'buf> {
        let text = core::str::from_utf8(&self.buf[..self.filled]).unwrap_or("");
        EncodedWriteResult {
            text,
            retained_raw_bytes: self.retained_raw_bytes,
            original_len: self.original_len,
            was_truncated: self.truncated,
        }
    }
}

impl fmt::Write for BoundedJsonWriter<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.is_empty() {
            return Ok(());
        }
        self.original_len = self.original_len.saturating_add(s.len());
        if self.truncated {
            return Ok(());
        }

        let limit = self.buf.len();
        let bytes = s.as_bytes();
        let mut i = 0_usize;

        while i < bytes.len() {
            let plain_start = i;
            while i < bytes.len() && is_plain_json_byte(bytes[i]) {
                i += 1;
            }
            if i > plain_start
                && !copy_plain_utf8_run(
                    self.buf,
                    limit,
                    &mut self.filled,
                    &mut self.retained_raw_bytes,
                    &s[plain_start..i],
                )
            {
                self.truncated = true;
                return Ok(());
            }
            let Some(&b) = bytes.get(i) else {
                break;
            };
            let remaining = limit - self.filled;
            if let Some(esc) = json_short_escape(b) {
                if remaining < esc.len() {
                    self.truncated = true;
                    return Ok(());
                }
                let end = self.filled + esc.len();
                self.buf[self.filled..end].copy_from_slice(esc);
                self.filled = end;
            } else {
                let esc = json_control_escape(b);
                if remaining < esc.len() {
                    self.truncated = true;
                    return Ok(());
                }
                let end = self.filled + esc.len();
                self.buf[self.filled..end].copy_from_slice(&esc);
                self.filled = end;
            }
            self.retained_raw_bytes += 1;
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
pub struct BoundedUrlWriter<'buf> {
    buf: &'buf mut [u8],
    filled: usize,
    retained_raw_bytes: usize,
    original_len: usize,
    truncated: bool,
}

impl fmt::Debug for BoundedUrlWriter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundedUrlWriter")
            .field("capacity", &self.buf.len())
            .field("written_bytes", &self.filled)
            .field("retained_raw_bytes", &self.retained_raw_bytes)
            .field("original_len", &self.original_len)
            .field("was_truncated", &self.truncated)
            .finish_non_exhaustive()
    }
}

impl<'buf> BoundedUrlWriter<'buf> {
    /// Creates a bounded RFC 3986 percent-encoding writer targeting `buf`.
    #[must_use]
    pub fn new(buf: &'buf mut [u8]) -> Self {
        Self {
            buf,
            filled: 0,
            retained_raw_bytes: 0,
            original_len: 0,
            truncated: false,
        }
    }

    /// Returns the total encoded byte capacity of the underlying buffer.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.buf.len()
    }

    /// Returns the number of percent-encoded ASCII bytes written into the
    /// buffer so far.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.filled
    }

    /// Returns the number of raw unencoded input bytes represented by the
    /// bytes written so far.
    #[must_use]
    pub const fn retained_raw_bytes(&self) -> usize {
        self.retained_raw_bytes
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

    /// Finalizes the percent-encoded output and returns an
    /// [`EncodedWriteResult`] borrowing from `buf`.
    #[must_use]
    pub fn finish(self) -> EncodedWriteResult<'buf> {
        let text = core::str::from_utf8(&self.buf[..self.filled]).unwrap_or("");
        EncodedWriteResult {
            text,
            retained_raw_bytes: self.retained_raw_bytes,
            original_len: self.original_len,
            was_truncated: self.truncated,
        }
    }
}

impl fmt::Write for BoundedUrlWriter<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.is_empty() {
            return Ok(());
        }
        self.original_len = self.original_len.saturating_add(s.len());
        if self.truncated {
            return Ok(());
        }

        let limit = self.buf.len();
        let bytes = s.as_bytes();
        let mut i = 0_usize;

        while i < bytes.len() {
            let plain_start = i;
            while i < bytes.len() && is_unreserved_url_byte(bytes[i]) {
                i += 1;
            }
            if i > plain_start
                && !copy_plain_utf8_run(
                    self.buf,
                    limit,
                    &mut self.filled,
                    &mut self.retained_raw_bytes,
                    &s[plain_start..i],
                )
            {
                self.truncated = true;
                return Ok(());
            }
            let Some(&lead) = bytes.get(i) else {
                break;
            };
            let raw_len = utf8_scalar_len(lead);
            let enc_len = raw_len * 3;
            let remaining = limit - self.filled;
            if remaining < enc_len {
                self.truncated = true;
                return Ok(());
            }
            let Some(scalar_bytes) = bytes.get(i..i + raw_len) else {
                self.truncated = true;
                return Ok(());
            };
            for &byte in scalar_bytes {
                let enc = percent_encode_byte(byte);
                let end = self.filled + 3;
                self.buf[self.filled..end].copy_from_slice(&enc);
                self.filled = end;
            }
            self.retained_raw_bytes += raw_len;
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
pub struct BoundedXmlWriter<'buf> {
    buf: &'buf mut [u8],
    filled: usize,
    retained_raw_bytes: usize,
    original_len: usize,
    truncated: bool,
}

impl fmt::Debug for BoundedXmlWriter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundedXmlWriter")
            .field("capacity", &self.buf.len())
            .field("written_bytes", &self.filled)
            .field("retained_raw_bytes", &self.retained_raw_bytes)
            .field("original_len", &self.original_len)
            .field("was_truncated", &self.truncated)
            .finish_non_exhaustive()
    }
}

impl<'buf> BoundedXmlWriter<'buf> {
    /// Creates a bounded XML/HTML-escaping writer targeting `buf`.
    #[must_use]
    pub fn new(buf: &'buf mut [u8]) -> Self {
        Self {
            buf,
            filled: 0,
            retained_raw_bytes: 0,
            original_len: 0,
            truncated: false,
        }
    }

    /// Returns the total encoded byte capacity of the underlying buffer.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.buf.len()
    }

    /// Returns the number of XML/HTML-escaped UTF-8 bytes written into the
    /// buffer so far.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.filled
    }

    /// Returns the number of raw unencoded input bytes represented by the
    /// bytes written so far.
    #[must_use]
    pub const fn retained_raw_bytes(&self) -> usize {
        self.retained_raw_bytes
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

    /// Finalizes the XML/HTML-escaped output and returns an
    /// [`EncodedWriteResult`] borrowing from `buf`.
    #[must_use]
    pub fn finish(self) -> EncodedWriteResult<'buf> {
        let text = core::str::from_utf8(&self.buf[..self.filled]).unwrap_or("");
        EncodedWriteResult {
            text,
            retained_raw_bytes: self.retained_raw_bytes,
            original_len: self.original_len,
            was_truncated: self.truncated,
        }
    }
}

impl fmt::Write for BoundedXmlWriter<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.is_empty() {
            return Ok(());
        }
        self.original_len = self.original_len.saturating_add(s.len());
        if self.truncated {
            return Ok(());
        }

        let limit = self.buf.len();
        let bytes = s.as_bytes();
        let mut i = 0_usize;

        while i < bytes.len() {
            let plain_start = i;
            while i < bytes.len() && xml_escape_entity(bytes[i]).is_none() {
                i += 1;
            }
            if i > plain_start
                && !copy_plain_utf8_run(
                    self.buf,
                    limit,
                    &mut self.filled,
                    &mut self.retained_raw_bytes,
                    &s[plain_start..i],
                )
            {
                self.truncated = true;
                return Ok(());
            }
            let Some(entity) = bytes.get(i).copied().and_then(xml_escape_entity) else {
                break;
            };
            let remaining = limit - self.filled;
            if remaining < entity.len() {
                self.truncated = true;
                return Ok(());
            }
            let end = self.filled + entity.len();
            self.buf[self.filled..end].copy_from_slice(entity);
            self.filled = end;
            self.retained_raw_bytes += 1;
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

    /// Returns whether an interior `\0` byte was encountered within the
    /// processed prefix — either triggering truncation in
    /// [`BoundedCStrWriter::until_nul`] or replaced with U+FFFD in
    /// [`BoundedCStrWriter::nul_sanitized`].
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
    buf: &'buf mut [u8],
    policy: CStrPolicy,
    suffix: &'suf str,
    filled: usize,
    retained_raw_bytes: usize,
    original_len: usize,
    truncated: bool,
    had_nul: bool,
    /// Payload and raw position of the last scalar (or U+FFFD) boundary with
    /// `filled <= prefix_cap()`, restored when capacity overflows.
    mark_filled: usize,
    mark_raw: usize,
}

impl fmt::Debug for BoundedCStrWriter<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundedCStrWriter")
            .field("policy", &self.policy)
            .field("capacity", &self.buf.len())
            .field("payload_capacity", &self.payload_capacity())
            .field("written_bytes", &self.filled)
            .field("retained_raw_bytes", &self.retained_raw_bytes)
            .field("original_len", &self.original_len)
            .field("was_truncated", &self.truncated)
            .field("had_nul", &self.had_nul)
            .field("suffix_len", &self.suffix.len())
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
            buf,
            policy,
            suffix,
            filled: 0,
            retained_raw_bytes: 0,
            original_len: 0,
            truncated: false,
            had_nul: false,
            mark_filled: 0,
            mark_raw: 0,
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
        self.buf.len()
    }

    /// Returns the maximum number of UTF-8 payload bytes that can fit before
    /// the trailing `\0` terminator (`capacity().saturating_sub(1)`). A
    /// truncation suffix is carved out of this capacity only once output
    /// overflows, so it is not subtracted here.
    #[must_use]
    pub const fn payload_capacity(&self) -> usize {
        self.buf.len().saturating_sub(1)
    }

    /// Returns the payload boundary the truncation suffix keeps free: the prefix
    /// retained after a capacity overflow ends at or before it.
    fn prefix_cap(&self) -> usize {
        self.payload_capacity().saturating_sub(self.suffix.len())
    }

    /// Returns the number of UTF-8 payload bytes written into the buffer so
    /// far, excluding the trailing `\0`.
    #[must_use]
    pub const fn written_bytes(&self) -> usize {
        self.filled
    }

    /// Returns the number of raw formatted input bytes represented by the
    /// payload written so far.
    #[must_use]
    pub const fn retained_raw_bytes(&self) -> usize {
        self.retained_raw_bytes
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

    /// Returns whether an interior `\0` byte has been encountered within the
    /// processed prefix (either triggering truncation in [`Self::until_nul`]
    /// or replaced with U+FFFD in [`Self::nul_sanitized`]).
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

    /// Copies as much of `run` as fits before [`Self::payload_capacity`] and returns
    /// whether the whole run was copied.
    ///
    /// A run that does not fit is the capacity overflow: the payload then ends at the
    /// longest scalar boundary at or before [`Self::prefix_cap`], taken within `run` when
    /// it starts inside the reservation and otherwise restored from the suffix mark, so
    /// nothing beyond the retained prefix is written for it. While output keeps fitting,
    /// a complete run advances the mark to the last boundary at or before the reservation
    /// it may have crossed.
    fn copy_plain_run(&mut self, run: &str) -> bool {
        let prefix_cap = self.prefix_cap();
        let payload_cap = self.payload_capacity();
        let start_filled = self.filled;
        let start_raw = self.retained_raw_bytes;
        if run.len() > payload_cap - start_filled {
            if start_filled <= prefix_cap {
                let take = floor_char_boundary(run, prefix_cap - start_filled);
                let end = start_filled + take;
                self.buf[start_filled..end].copy_from_slice(&run.as_bytes()[..take]);
                self.filled = end;
                self.retained_raw_bytes = start_raw + take;
            } else {
                self.restore_mark();
            }
            return false;
        }
        let end = start_filled + run.len();
        self.buf[start_filled..end].copy_from_slice(run.as_bytes());
        self.filled = end;
        self.retained_raw_bytes = start_raw + run.len();
        if self.filled <= prefix_cap {
            self.mark_filled = self.filled;
            self.mark_raw = self.retained_raw_bytes;
        } else if start_filled <= prefix_cap {
            // This run crossed the reserved boundary: keep the boundary within it.
            let take = floor_char_boundary(run, prefix_cap - start_filled);
            self.mark_filled = start_filled + take;
            self.mark_raw = start_raw + take;
        }
        true
    }

    /// Restores the payload to the suffix mark after a capacity overflow that has
    /// nothing to retain from its own step, so the retained prefix ends where the
    /// suffix reservation requires.
    fn restore_mark(&mut self) {
        self.filled = self.mark_filled;
        self.retained_raw_bytes = self.mark_raw;
    }

    /// Finalizes the formatted output, appending the truncation suffix when
    /// payload capacity truncated the input, writing a trailing `\0` terminator
    /// whenever `!buf.is_empty()`, and returning a [`BoundedCStrResult`]
    /// borrowing from `buf`.
    #[must_use]
    pub fn finish(self) -> BoundedCStrResult<'buf> {
        if self.buf.is_empty() {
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
        let suffix_applied = self.truncated_by_capacity()
            && !self.suffix.is_empty()
            && self.suffix.len() <= self.payload_capacity();
        let mut written = self.filled;
        if suffix_applied {
            let end = written + self.suffix.len();
            self.buf[written..end].copy_from_slice(self.suffix.as_bytes());
            written = end;
        }
        self.buf[written] = 0;
        let buf: &'buf [u8] = self.buf;
        let bytes_with_nul = &buf[..=written];
        let text = core::str::from_utf8(&buf[..written]).unwrap_or("");
        BoundedCStrResult {
            text,
            bytes_with_nul,
            retained_raw_bytes: self.retained_raw_bytes,
            original_len: self.original_len,
            was_truncated: self.truncated,
            had_nul: self.had_nul,
            suffix_applied,
        }
    }

    fn write_str_until_nul(&mut self, s: &str) {
        if self.buf.is_empty() {
            self.truncated = true;
            return;
        }
        let payload_cap = self.buf.len() - 1;
        let remaining = payload_cap - self.filled;
        let bytes = s.as_bytes();
        // Scan up to `remaining + 1` bytes so a `\0` sitting immediately at the
        // payload boundary (`pos == remaining`) is still classified as
        // truncated-at-NUL, matching `crate::cstr::write_cstr_prefix`.
        let scan_end = bytes.len().min(remaining.saturating_add(1));
        if let Some(nul_pos) = bytes[..scan_end].iter().position(|&b| b == 0) {
            if nul_pos > 0 {
                let end = self.filled + nul_pos;
                self.buf[self.filled..end].copy_from_slice(&bytes[..nul_pos]);
                self.filled = end;
                self.retained_raw_bytes += nul_pos;
            }
            // A `\0` stop keeps the whole NUL-fenced prefix; no suffix is reserved.
            self.had_nul = true;
            self.truncated = true;
            return;
        }
        if !self.copy_plain_run(s) {
            self.truncated = true;
        }
    }

    fn write_str_nul_sanitized(&mut self, s: &str) {
        if self.buf.is_empty() {
            self.truncated = true;
            return;
        }
        let payload_cap = self.buf.len() - 1;
        let bytes = s.as_bytes();
        let mut i = 0_usize;

        while i < bytes.len() {
            let plain_start = i;
            while i < bytes.len() && bytes[i] != 0 {
                i += 1;
            }
            if i > plain_start && !self.copy_plain_run(&s[plain_start..i]) {
                self.truncated = true;
                return;
            }
            if i < bytes.len() {
                let remaining = payload_cap - self.filled;
                if remaining < REPLACEMENT_UTF8.len() {
                    self.restore_mark();
                    self.truncated = true;
                    return;
                }
                let end = self.filled + REPLACEMENT_UTF8.len();
                self.buf[self.filled..end].copy_from_slice(&REPLACEMENT_UTF8);
                self.filled = end;
                self.retained_raw_bytes += 1;
                if self.filled <= self.prefix_cap() {
                    self.mark_filled = self.filled;
                    self.mark_raw = self.retained_raw_bytes;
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

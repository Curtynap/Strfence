//! Lossless UTF-8 chunking, incremental validation and streaming truncation.
//!
//! This module provides `#![no_std]`, `#![forbid(unsafe_code)]`, zero-allocation
//! primitives for processing byte streams without buffering the entire input.
//!
//! - [`StreamChunker`] delivers each chunk as a borrowed string within a hard
//!   byte limit. It handles characters split across reads and supports explicit
//!   flushing and recovery.
//! - [`Utf8StreamValidator`] validates strict UTF-8 across arbitrary chunk
//!   boundaries using a 3-byte carry buffer and reports the exact stream-relative
//!   [`StreamUtf8Error`] matching [`core::str::from_utf8`] on the concatenated
//!   stream. Once an error occurs, the validator stays fail-closed on subsequent
//!   calls.
//! - [`StreamClamper`] wraps [`Utf8StreamValidator`] and writes the retained
//!   prefix into a caller-supplied `&mut [u8]` buffer (zero heap allocation),
//!   optionally marking a truncated stream with a suffix such as `"..."`.
//! - [`clamp_prefix_end`] is the scalar back-off behind it, for code that fills
//!   its own prefix buffer.
//! - When the optional `std` Cargo feature is enabled, `clamp_reader` and
//!   `read_utf8_stream` provide `std::io::Read` adapters with fallible lazy
//!   reservation, `Interrupted` retries, and an optional input byte ceiling,
//!   and `ChunkWriter` provides a zero-allocation `std::io::Write` adapter
//!   around [`StreamChunker`].

use core::fmt;

use crate::floor_char_boundary_utf8;

/// Error returned when incremental UTF-8 validation rejects malformed bytes.
///
/// Mirrors [`core::str::Utf8Error`] with a `u64` stream offset so streams
/// larger than `usize::MAX` on 32-bit targets remain representable without
/// truncation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StreamUtf8Error {
    valid_up_to: u64,
    error_len: Option<u8>,
}

impl StreamUtf8Error {
    /// Returns the byte offset in the stream up to which the input was valid UTF-8.
    #[must_use]
    pub const fn valid_up_to(&self) -> u64 {
        self.valid_up_to
    }

    /// Returns the length of the invalid byte sequence, or `None` if an
    /// incomplete UTF-8 sequence reached the end of the stream.
    #[must_use]
    pub const fn error_len(&self) -> Option<u8> {
        self.error_len
    }
}

impl fmt::Display for StreamUtf8Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.error_len {
            Some(len) => write!(
                f,
                "invalid utf-8 sequence of {len} bytes from index {}",
                self.valid_up_to
            ),
            None => write!(
                f,
                "incomplete utf-8 byte sequence from index {}",
                self.valid_up_to
            ),
        }
    }
}

impl core::error::Error for StreamUtf8Error {}

#[inline]
const fn expected_scalar_len(lead: u8) -> usize {
    if lead < 0xE0 {
        2
    } else if lead < 0xF0 {
        3
    } else {
        4
    }
}

#[inline]
fn validate_complete_chunk(bytes: &[u8]) -> bool {
    #[cfg(any(not(debug_assertions), test))]
    {
        crate::is_valid_utf8_tail(bytes)
    }
    #[cfg(all(debug_assertions, not(test)))]
    {
        core::str::from_utf8(bytes).is_ok()
    }
}

#[inline]
fn trailing_incomplete_len(bytes: &[u8]) -> usize {
    let len = bytes.len();
    if len == 0 {
        return 0;
    }
    // Fast path: an ASCII final byte can never end an incomplete multi-byte sequence.
    if bytes[len - 1] < 0x80 {
        return 0;
    }
    // Walk back across at most 2 continuation bytes to locate a candidate lead byte.
    let mut start = len - 1;
    let mut steps = 0_usize;
    while start > 0 && steps < 2 && (bytes[start] & 0xC0) == 0x80 {
        start -= 1;
        steps += 1;
    }
    let tail = &bytes[start..];
    match core::str::from_utf8(tail) {
        Err(err) if err.valid_up_to() == 0 && err.error_len().is_none() => tail.len(),
        Ok(_) | Err(_) => 0,
    }
}

#[inline]
fn to_stream_error(base_offset: u64, err: core::str::Utf8Error) -> StreamUtf8Error {
    let error_len = err.error_len().and_then(|len| u8::try_from(len).ok());
    StreamUtf8Error {
        valid_up_to: base_offset.saturating_add(err.valid_up_to() as u64),
        error_len,
    }
}

/// Fail-closed incremental UTF-8 validator with a 3-byte carry buffer.
///
/// Validates chunks of arbitrary length in constant stack space and zero heap
/// allocations. Any error detected in [`push`](Self::push) is latched so
/// subsequent calls to `push` or [`finish`](Self::finish) return the same
/// error without exposing partial state.
///
/// # Examples
///
/// ```
/// use strfence::stream::Utf8StreamValidator;
///
/// let mut validator = Utf8StreamValidator::new();
/// // Split the 4-byte scalar "🦀" across two chunks.
/// validator.push(b"ok \xf0\x9f").unwrap();
/// validator.push(b"\xa6\x80!").unwrap();
/// assert_eq!(validator.finish().unwrap(), 8);
/// ```
#[derive(Clone, Default)]
pub struct Utf8StreamValidator {
    carry: [u8; 3],
    carry_len: u8,
    total_bytes: u64,
    failed: Option<StreamUtf8Error>,
}

impl fmt::Debug for Utf8StreamValidator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Utf8StreamValidator")
            .field("carry_len", &self.carry_len)
            .field("total_bytes", &self.total_bytes)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

impl Utf8StreamValidator {
    /// Creates a new incremental UTF-8 validator at byte offset zero.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            carry: [0_u8; 3],
            carry_len: 0,
            total_bytes: 0,
            failed: None,
        }
    }

    /// Returns the number of bytes accepted so far, including any incomplete
    /// character waiting for the next push. The count saturates at `u64::MAX`.
    ///
    /// After an error this count depends on the read boundaries. A failed
    /// push counts bytes that completed a pending character, but excludes
    /// the rest of that push. Use [`StreamUtf8Error::valid_up_to`] for the
    /// length of the valid UTF-8 prefix.
    ///
    /// ```
    /// use strfence::stream::Utf8StreamValidator;
    ///
    /// let mut validator = Utf8StreamValidator::new();
    /// validator.push(b"abc").unwrap();
    /// let error = validator.push(b"de\xff").unwrap_err();
    /// assert_eq!(validator.total_bytes(), 3);
    /// assert_eq!(error.valid_up_to(), 5);
    /// ```
    #[must_use]
    pub const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// Validates the next chunk of bytes from the stream.
    ///
    /// # Errors
    ///
    /// Returns [`StreamUtf8Error`] immediately as soon as an invalid UTF-8
    /// sequence becomes provable within the supplied chunk, with stream-relative
    /// `valid_up_to` and `error_len` matching [`core::str::from_utf8`] on the
    /// concatenated input.
    pub fn push(&mut self, chunk: &[u8]) -> Result<(), StreamUtf8Error> {
        if let Some(err) = self.failed {
            return Err(err);
        }
        if chunk.is_empty() {
            return Ok(());
        }

        let mut rest = chunk;

        // Resolve any carried 1..=3 byte incomplete scalar prefix from the prior chunk.
        if self.carry_len > 0 {
            let carry_len = usize::from(self.carry_len);
            let committed_offset = self.total_bytes - carry_len as u64;
            let expected = expected_scalar_len(self.carry[0]);
            let need = expected - carry_len;
            let take = rest.len().min(need);

            let mut bridge = [0_u8; 4];
            bridge[..carry_len].copy_from_slice(&self.carry[..carry_len]);
            bridge[carry_len..carry_len + take].copy_from_slice(&rest[..take]);
            let bridge_len = carry_len + take;

            match core::str::from_utf8(&bridge[..bridge_len]) {
                Ok(_) => {
                    self.carry_len = 0;
                    self.total_bytes = self.total_bytes.saturating_add(take as u64);
                    rest = &rest[take..];
                }
                Err(err) => {
                    if err.valid_up_to() == 0 && err.error_len().is_none() {
                        // Still a valid incomplete prefix; the entire `rest` was consumed.
                        self.carry[..bridge_len].copy_from_slice(&bridge[..bridge_len]);
                        self.carry_len = u8::try_from(bridge_len).unwrap_or(0);
                        self.total_bytes = self.total_bytes.saturating_add(take as u64);
                        return Ok(());
                    }
                    let stream_err = to_stream_error(committed_offset, err);
                    self.failed = Some(stream_err);
                    return Err(stream_err);
                }
            }
        }

        if rest.is_empty() {
            return Ok(());
        }

        let base_offset = self.total_bytes;
        let trail_len = trailing_incomplete_len(rest);
        let complete_len = rest.len() - trail_len;
        let complete = &rest[..complete_len];

        if !complete.is_empty() && !validate_complete_chunk(complete) {
            let err = match core::str::from_utf8(rest) {
                Ok(_) => StreamUtf8Error {
                    valid_up_to: base_offset,
                    error_len: Some(1),
                },
                Err(utf8_err) => to_stream_error(base_offset, utf8_err),
            };
            self.failed = Some(err);
            return Err(err);
        }

        if trail_len > 0 {
            self.carry[..trail_len].copy_from_slice(&rest[complete_len..]);
            self.carry_len = u8::try_from(trail_len).unwrap_or(0);
        }
        self.total_bytes = self.total_bytes.saturating_add(rest.len() as u64);
        Ok(())
    }

    /// Finalizes the stream, rejecting any trailing incomplete UTF-8 sequence.
    ///
    /// # Errors
    ///
    /// Returns [`StreamUtf8Error`] if an earlier [`push`](Self::push) failed or
    /// if the stream ended in the middle of a multi-byte scalar (`error_len() == None`).
    pub fn finish(self) -> Result<u64, StreamUtf8Error> {
        if let Some(err) = self.failed {
            return Err(err);
        }
        if self.carry_len > 0 {
            return Err(StreamUtf8Error {
                valid_up_to: self.total_bytes - u64::from(self.carry_len),
                error_len: None,
            });
        }
        Ok(self.total_bytes)
    }
}

/// Errors returned by [`StreamChunker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamChunkError {
    /// A live stream needs room for any Unicode scalar value.
    BufferTooSmall {
        /// Size of the supplied chunk buffer in bytes.
        provided: usize,
    },
    /// Malformed input or an incomplete character at end of stream.
    InvalidUtf8(StreamUtf8Error),
    /// Accepting the supplied input would exceed the range of a `u64` byte offset.
    OffsetOverflow,
    /// The stream has already finished successfully.
    Finished,
}

impl fmt::Display for StreamChunkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferTooSmall { provided } => write!(
                f,
                "live UTF-8 chunking requires at least 4 bytes, got {provided}"
            ),
            Self::InvalidUtf8(error) => error.fmt(f),
            Self::OffsetOverflow => f.write_str("stream length would exceed u64::MAX bytes"),
            Self::Finished => f.write_str("stream has already finished"),
        }
    }
}

impl core::error::Error for StreamChunkError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::InvalidUtf8(error) => Some(error),
            _ => None,
        }
    }
}

/// Splits a byte stream into nonempty UTF-8 chunks, each at most the size of
/// the caller's buffer. Storage is limited to that buffer and fixed state.
///
/// A chunk is delivered when full or when the next complete character would
/// exceed the limit. Read boundaries have no effect on the result. Use
/// [`flush`](Self::flush) for earlier delivery and [`finish`](Self::finish)
/// at end of input. Each callback borrows its chunk for the duration of the call.
///
/// On malformed bytes, chunks already delivered stay valid. The error is
/// permanent. Use [`recover`](Self::recover) to retrieve any valid, undelivered
/// text once. Retrying the entire input elsewhere could duplicate earlier chunks.
///
/// # Examples
///
/// ```
/// use strfence::stream::StreamChunker;
///
/// let mut buffer = [0; 4];
/// let mut stream = StreamChunker::new(&mut buffer)?;
/// let mut expected = ["caf", "é!"].into_iter();
/// let mut check = |part: &str| assert_eq!(expected.next(), Some(part));
/// stream.push(b"caf\xc3", &mut check)?;
/// stream.push(b"\xa9!", &mut check)?;
/// stream.finish(check)?;
/// assert_eq!(expected.next(), None);
/// # Ok::<(), strfence::stream::StreamChunkError>(())
/// ```
pub struct StreamChunker<'buf> {
    buf: &'buf mut [u8],
    filled: usize,
    // Number of valid bytes delivered or buffered, excluding the partial scalar.
    valid_bytes: u64,
    carry: [u8; 4],
    carry_len: usize,
    terminal: Option<StreamChunkError>,
}

impl fmt::Debug for StreamChunker<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamChunker")
            .field("max_bytes", &self.max_bytes())
            .field("filled", &self.filled)
            .field("valid_bytes", &self.valid_bytes)
            .field("carry_len", &self.carry_len)
            .field("terminal", &self.terminal)
            .finish_non_exhaustive()
    }
}

enum TryChunkError<E> {
    Chunk(StreamChunkError),
    Sink(E),
}

impl<'buf> StreamChunker<'buf> {
    /// Uses the buffer length as the maximum size of each output chunk.
    ///
    /// # Errors
    ///
    /// Returns [`StreamChunkError::BufferTooSmall`] for limits below four bytes.
    pub fn new(buf: &'buf mut [u8]) -> Result<Self, StreamChunkError> {
        if buf.len() < 4 {
            return Err(StreamChunkError::BufferTooSmall {
                provided: buf.len(),
            });
        }
        Ok(Self {
            buf,
            filled: 0,
            valid_bytes: 0,
            carry: [0; 4],
            carry_len: 0,
            terminal: None,
        })
    }

    /// Returns the maximum size of an output chunk in bytes.
    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.buf.len()
    }

    fn take_chunk(&mut self) -> Option<&str> {
        let len = core::mem::take(&mut self.filled);
        if len == 0 {
            return None;
        }
        Some(core::str::from_utf8(&self.buf[..len]).expect("only complete characters are buffered"))
    }

    fn try_emit_pending<E>(
        &mut self,
        emit: &mut impl FnMut(&str) -> Result<(), E>,
    ) -> Result<(), E> {
        if let Some(chunk) = self.take_chunk() {
            emit(chunk)?;
        }
        Ok(())
    }

    fn try_accept<E>(
        &mut self,
        text: &str,
        emit: &mut impl FnMut(&str) -> Result<(), E>,
    ) -> Result<(), E> {
        // Only a newly completed scalar can exceed the remaining space.
        if text.len() > self.buf.len() - self.filled {
            self.try_emit_pending(emit)?;
        }
        if text.len() == self.buf.len() {
            emit(text)?;
        } else {
            self.buf[self.filled..self.filled + text.len()].copy_from_slice(text.as_bytes());
            self.filled += text.len();
            if self.filled == self.buf.len() {
                self.try_emit_pending(emit)?;
            }
        }
        Ok(())
    }

    fn fail_try<E>(&mut self, error: StreamChunkError) -> Result<(), TryChunkError<E>> {
        self.terminal = Some(error);
        self.carry_len = 0;
        Err(TryChunkError::Chunk(error))
    }

    fn try_push<E>(
        &mut self,
        mut input: &[u8],
        mut emit: impl FnMut(&str) -> Result<(), E>,
    ) -> Result<(), TryChunkError<E>> {
        if let Some(error) = self.terminal {
            return Err(TryChunkError::Chunk(error));
        }
        if input.len() as u64 > u64::MAX - self.valid_bytes - self.carry_len as u64 {
            return self.fail_try(StreamChunkError::OffsetOverflow);
        }

        while !input.is_empty() {
            // Validate at most one output chunk before delivering it. If a
            // previous window split a scalar, resolve just that scalar first.
            let mut bridge = self.carry;
            let window = if self.carry_len == 0 {
                let take = input.len().min(self.buf.len() - self.filled);
                let (window, rest) = input.split_at(take);
                input = rest;
                window
            } else {
                let need = expected_scalar_len(bridge[0]) - self.carry_len;
                let take = input.len().min(need);
                let len = self.carry_len + take;
                bridge[self.carry_len..len].copy_from_slice(&input[..take]);
                self.carry_len = 0;
                input = &input[take..];
                &bridge[..len]
            };
            match core::str::from_utf8(window) {
                Ok(text) => {
                    if let Err(error) = self.try_accept(text, &mut emit) {
                        return Err(TryChunkError::Sink(error));
                    }
                    self.valid_bytes += text.len() as u64;
                }
                Err(error) => {
                    // A failing bridge has no valid prefix. For other windows,
                    // the valid prefix always fits and leaves space to spare.
                    let valid = error.valid_up_to();
                    self.buf[self.filled..self.filled + valid].copy_from_slice(&window[..valid]);
                    self.filled += valid;
                    let error = to_stream_error(self.valid_bytes, error);
                    self.valid_bytes = error.valid_up_to();
                    if error.error_len().is_some() {
                        return self.fail_try(StreamChunkError::InvalidUtf8(error));
                    }
                    self.carry_len = window.len() - valid;
                    self.carry[..self.carry_len].copy_from_slice(&window[valid..]);
                }
            }
        }
        Ok(())
    }

    fn try_flush<E>(
        &mut self,
        mut emit: impl FnMut(&str) -> Result<(), E>,
    ) -> Result<(), TryChunkError<E>> {
        if let Some(error) = self.terminal {
            return Err(TryChunkError::Chunk(error));
        }
        if let Err(error) = self.try_emit_pending(&mut emit) {
            self.carry_len = 0;
            return Err(TryChunkError::Sink(error));
        }
        Ok(())
    }

    fn try_finish<E>(
        &mut self,
        mut emit: impl FnMut(&str) -> Result<(), E>,
    ) -> Result<(), TryChunkError<E>> {
        if let Some(error) = self.terminal {
            return Err(TryChunkError::Chunk(error));
        }
        if self.carry_len != 0 {
            return self.fail_try(StreamChunkError::InvalidUtf8(StreamUtf8Error {
                valid_up_to: self.valid_bytes,
                error_len: None,
            }));
        }
        self.terminal = Some(StreamChunkError::Finished);
        if let Err(error) = self.try_emit_pending(&mut emit) {
            self.terminal = None;
            return Err(TryChunkError::Sink(error));
        }
        Ok(())
    }

    /// Processes the next bytes. One call may deliver zero or more chunks.
    /// Up to three bytes of a partial character can wait for the next call.
    ///
    /// # Errors
    ///
    /// Stops at the first malformed sequence, reporting its absolute stream
    /// offset. Rejects the whole call if it would exceed `u64::MAX` input bytes.
    /// Later calls return the first error or [`StreamChunkError::Finished`]
    /// after successful completion.
    pub fn push(
        &mut self,
        input: &[u8],
        mut emit: impl FnMut(&str),
    ) -> Result<(), StreamChunkError> {
        match self.try_push(input, |chunk| {
            emit(chunk);
            Ok::<(), core::convert::Infallible>(())
        }) {
            Ok(()) => Ok(()),
            Err(TryChunkError::Chunk(error)) => Err(error),
            Err(TryChunkError::Sink(never)) => match never {},
        }
    }

    /// Delivers any buffered text now, keeping a partial character for later.
    ///
    /// # Errors
    ///
    /// Returns a prior error or [`StreamChunkError::Finished`] if already closed.
    pub fn flush(&mut self, mut emit: impl FnMut(&str)) -> Result<(), StreamChunkError> {
        match self.try_flush(|chunk| {
            emit(chunk);
            Ok::<(), core::convert::Infallible>(())
        }) {
            Ok(()) => Ok(()),
            Err(TryChunkError::Chunk(error)) => Err(error),
            Err(TryChunkError::Sink(never)) => match never {},
        }
    }

    /// Closes the stream and delivers the last chunk on success.
    ///
    /// # Errors
    ///
    /// An incomplete character at end of input fails without sending the
    /// buffered text. Further calls return the original error or
    /// [`StreamChunkError::Finished`] after success.
    pub fn finish(&mut self, mut emit: impl FnMut(&str)) -> Result<(), StreamChunkError> {
        match self.try_finish(|chunk| {
            emit(chunk);
            Ok::<(), core::convert::Infallible>(())
        }) {
            Ok(()) => Ok(()),
            Err(TryChunkError::Chunk(error)) => Err(error),
            Err(TryChunkError::Sink(never)) => match never {},
        }
    }

    /// Takes the valid, undelivered text once after a failure.
    ///
    /// Returns `None` if the stream has not failed or no complete characters
    /// remain. Recovery leaves the stream closed with the original error.
    ///
    /// ```
    /// use strfence::stream::{StreamChunker, StreamChunkError};
    ///
    /// let mut buffer = [0; 4];
    /// let mut stream = StreamChunker::new(&mut buffer)?;
    /// let result = stream.push(b"abcdef\xff", |part| assert_eq!(part, "abcd"));
    /// assert!(matches!(result, Err(StreamChunkError::InvalidUtf8(e)) if e.valid_up_to() == 6));
    /// assert_eq!(stream.recover(), Some("ef"));
    /// assert_eq!(stream.recover(), None);
    /// # Ok::<(), StreamChunkError>(())
    /// ```
    pub fn recover(&mut self) -> Option<&str> {
        match self.terminal {
            None | Some(StreamChunkError::Finished) => None,
            Some(_) => self.take_chunk(),
        }
    }
}

/// The finalized result of streaming UTF-8 clamping into a caller-owned buffer.
///
/// When a truncation suffix was appended ([`StreamClamper::with_suffix`]),
/// [`Self::text`] includes it while [`Self::retained_prefix_bytes`],
/// [`Self::dropped_bytes`], and [`Self::was_truncated`] describe the stream alone.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct StreamClampResult<'a> {
    text: &'a str,
    retained_prefix_bytes: usize,
    original_len: u64,
    suffix_applied: bool,
}

impl fmt::Debug for StreamClampResult<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamClampResult")
            .field("retained_bytes", &self.retained_prefix_bytes)
            .field("original_len", &self.original_len)
            .field("suffix_applied", &self.suffix_applied)
            .finish_non_exhaustive()
    }
}

impl<'a> StreamClampResult<'a> {
    /// Returns the retained UTF-8 prefix stored in the caller's prefix buffer,
    /// followed by any appended truncation suffix.
    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.text
    }

    /// Returns the number of stream bytes retained in [`Self::text`] before any
    /// appended truncation suffix. Equals `self.text().len()` unless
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

    /// Returns the total byte length of the validated stream.
    #[must_use]
    pub const fn original_len(&self) -> u64 {
        self.original_len
    }

    /// Returns whether clamping removed any bytes from the stream.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        (self.retained_prefix_bytes as u64) < self.original_len
    }

    /// Returns the number of original stream bytes omitted from the retained
    /// prefix; an appended truncation suffix is not counted.
    #[must_use]
    pub const fn dropped_bytes(&self) -> u64 {
        self.original_len - (self.retained_prefix_bytes as u64)
    }

    /// Returns whether a non-empty truncation suffix was appended to
    /// [`Self::text`]. That happens only when the stream was truncated and the
    /// suffix fits within the prefix buffer.
    #[must_use]
    pub const fn suffix_applied(&self) -> bool {
        self.suffix_applied
    }
}

impl AsRef<str> for StreamClampResult<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.text
    }
}

impl AsRef<[u8]> for StreamClampResult<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.text.as_bytes()
    }
}

impl fmt::Display for StreamClampResult<'_> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text)
    }
}

/// Returns where the retained prefix of a captured stream ends: the largest
/// Unicode scalar boundary within the first `filled` bytes of `buf`.
///
/// `buf[..filled]` holds the leading bytes of a stream that is valid UTF-8 as a
/// whole, captured up to a byte cap that may have split a scalar, and
/// `first_dropped_byte` is the stream byte right after them (`None` when nothing was
/// dropped). That byte alone tells whether the last scalar is complete: a
/// continuation byte means it was split, so it is left out.
///
/// This is how [`StreamClamper`] and `clamp_reader` finish, exposed for code that
/// captures its own prefix while validating with [`Utf8StreamValidator`]. It runs in
/// O(1) time (reading at most the last 3 captured bytes), treats `filled > buf.len()`
/// as `buf.len()`, and never panics. Validity is the caller's responsibility and is not
/// checked: for a malformed stream the result is still `<= filled.min(buf.len())`, but it
/// need not be a boundary and the back-up is not limited to 3 bytes.
///
/// # Examples
///
/// ```
/// use strfence::stream::clamp_prefix_end;
///
/// // A 4-byte capture of "café" holds only the first byte of "é"; 0xA9 was dropped.
/// assert_eq!(clamp_prefix_end(b"caf\xC3", 4, Some(0xA9)), 3);
/// // A dropped ASCII or lead byte starts a new scalar, so the capture ends cleanly.
/// assert_eq!(clamp_prefix_end("café".as_bytes(), 5, Some(b'!')), 5);
/// // Nothing was dropped.
/// assert_eq!(clamp_prefix_end("café".as_bytes(), 5, None), 5);
/// ```
#[must_use]
#[inline]
pub const fn clamp_prefix_end(buf: &[u8], filled: usize, first_dropped_byte: Option<u8>) -> usize {
    let mut end = if filled < buf.len() {
        filled
    } else {
        buf.len()
    };
    if let Some(dropped) = first_dropped_byte {
        if (dropped & 0xC0) == 0x80 {
            // Byte at `filled` is a continuation byte, so the final scalar in `buf` was split.
            while end > 0 && (buf[end - 1] & 0xC0) == 0x80 {
                end -= 1;
            }
            end = end.saturating_sub(1);
        }
    }
    end
}

/// Zero-allocation streaming UTF-8 validator and prefix clamper.
///
/// Captures at most `prefix_buf.len()` bytes in the caller-supplied buffer while
/// strictly validating the entire stream chunk by chunk. Memory usage is strictly
/// `O(prefix_buf.len())` regardless of total stream size.
///
/// When created with [`Self::with_suffix`], a stream that fits the buffer is
/// retained whole and the suffix is omitted. A longer stream is clamped like
/// [`crate::clamp_str_for_suffix`] clamps the whole text, and [`Self::finish`]
/// appends the suffix after the retained prefix when it fits.
///
/// # Examples
///
/// ```
/// use strfence::stream::StreamClamper;
///
/// let mut storage = [0_u8; 4];
/// let mut clamper = StreamClamper::new(&mut storage);
/// clamper.push(b"caf").unwrap();
/// clamper.push("é world".as_bytes()).unwrap();
/// let result = clamper.finish().unwrap();
/// assert_eq!(result.text(), "caf");
/// assert_eq!(result.original_len(), 11);
/// assert_eq!(result.dropped_bytes(), 8);
/// assert!(result.was_truncated());
///
/// let mut storage = [0_u8; 7];
/// let mut clamper = StreamClamper::with_suffix(&mut storage, "...");
/// clamper.push("café".as_bytes()).unwrap();
/// clamper.push(b" world").unwrap();
/// let result = clamper.finish().unwrap();
/// assert_eq!(result.text(), "caf...");
/// assert_eq!(result.retained_prefix_bytes(), 3);
/// assert_eq!(result.dropped_bytes(), 8);
/// assert!(result.suffix_applied());
/// ```
pub struct StreamClamper<'buf, 'suf> {
    validator: Utf8StreamValidator,
    buf: &'buf mut [u8],
    suffix: &'suf str,
    filled: usize,
    first_dropped_byte: Option<u8>,
}

impl fmt::Debug for StreamClamper<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamClamper")
            .field("validator", &self.validator)
            .field("max_bytes", &self.max_bytes())
            .field("filled", &self.filled)
            .field("suffix_len", &self.suffix.len())
            .finish_non_exhaustive()
    }
}

impl<'buf> StreamClamper<'buf, 'static> {
    /// Creates a new streaming clamper capturing up to `prefix_buf.len()` prefix bytes.
    #[must_use]
    pub fn new(prefix_buf: &'buf mut [u8]) -> Self {
        Self::with_suffix(prefix_buf, "")
    }
}

impl<'buf, 'suf> StreamClamper<'buf, 'suf> {
    /// Creates a new streaming clamper capturing up to `prefix_buf.len()` bytes,
    /// with an optional truncation `suffix`.
    ///
    /// - If the whole stream fits within `prefix_buf.len()` bytes, it is retained
    ///   verbatim and `suffix` is omitted (`suffix_applied() == false`).
    /// - Otherwise [`Self::finish`] retains the longest Unicode scalar-boundary
    ///   prefix fitting within `prefix_buf.len().saturating_sub(suffix.len())` bytes
    ///   and appends `suffix` when it is non-empty and
    ///   `suffix.len() <= prefix_buf.len()` (`suffix_applied() == true`).
    /// - If the stream is truncated and `suffix.len() > prefix_buf.len()`, the
    ///   retained prefix is empty and `suffix` is omitted. No panic occurs.
    /// - Passing an empty suffix (`""`) behaves identically to [`Self::new`].
    #[must_use]
    pub fn with_suffix(prefix_buf: &'buf mut [u8], suffix: &'suf str) -> Self {
        Self {
            validator: Utf8StreamValidator::new(),
            buf: prefix_buf,
            suffix,
            filled: 0,
            first_dropped_byte: None,
        }
    }

    /// Returns the maximum number of bytes this clamper stores, the length of the
    /// prefix buffer. A truncation suffix is carved out of it only once the stream
    /// exceeds it.
    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.buf.len()
    }

    /// Returns [`Utf8StreamValidator::total_bytes`], including any partial
    /// character. After an error the count can depend on read boundaries.
    /// Use [`StreamUtf8Error::valid_up_to`] for the valid prefix length.
    #[must_use]
    pub const fn total_bytes(&self) -> u64 {
        self.validator.total_bytes()
    }

    /// Validates `chunk` and captures any leading bytes that fit within the prefix buffer.
    ///
    /// # Errors
    ///
    /// Returns [`StreamUtf8Error`] immediately if `chunk` contains malformed UTF-8.
    pub fn push(&mut self, chunk: &[u8]) -> Result<(), StreamUtf8Error> {
        self.validator.push(chunk)?;
        if chunk.is_empty() {
            return Ok(());
        }
        let room = self.buf.len() - self.filled;
        if room > 0 {
            let take = chunk.len().min(room);
            self.buf[self.filled..self.filled + take].copy_from_slice(&chunk[..take]);
            self.filled += take;
            if take < chunk.len() && self.first_dropped_byte.is_none() {
                self.first_dropped_byte = Some(chunk[take]);
            }
        } else if self.first_dropped_byte.is_none() {
            self.first_dropped_byte = Some(chunk[0]);
        }
        Ok(())
    }

    /// Finalizes validation and returns the clamped UTF-8 prefix borrowed from the
    /// caller's buffer, followed by the truncation suffix when it applies.
    ///
    /// # Errors
    ///
    /// Returns [`StreamUtf8Error`] if any chunk was invalid or the stream ended
    /// mid-scalar.
    pub fn finish(self) -> Result<StreamClampResult<'buf>, StreamUtf8Error> {
        let total_bytes = self.validator.finish()?;
        let mut end = clamp_prefix_end(self.buf, self.filled, self.first_dropped_byte);
        let truncated = (end as u64) < total_bytes;
        if truncated {
            // Back off even for a suffix that cannot be appended, as `clamp_str_for_suffix`
            // and `BoundedWriter` do.
            let prefix_cap = self.buf.len().saturating_sub(self.suffix.len());
            end = floor_char_boundary_utf8(&self.buf[..end], prefix_cap);
        }
        let suffix_applied =
            truncated && !self.suffix.is_empty() && self.suffix.len() <= self.buf.len();
        let written = if suffix_applied {
            let suffix_end = end + self.suffix.len();
            self.buf[end..suffix_end].copy_from_slice(self.suffix.as_bytes());
            suffix_end
        } else {
            end
        };
        let text = match core::str::from_utf8(&self.buf[..written]) {
            Ok(text) => text,
            Err(err) => return Err(to_stream_error(0, err)),
        };
        Ok(StreamClampResult {
            text,
            retained_prefix_bytes: end,
            original_len: total_bytes,
            suffix_applied,
        })
    }
}

#[cfg(feature = "std")]
mod std_io {
    use core::fmt;
    use std::io::{self, Read, Write};
    use std::string::String;
    use std::vec::Vec;

    use super::{
        StreamChunkError, StreamChunker, StreamUtf8Error, TryChunkError, Utf8StreamValidator,
        clamp_prefix_end, to_stream_error,
    };

    const READ_CHUNK_BYTES: usize = 8 * 1024;

    fn chunk_error_to_io(error: StreamChunkError) -> io::Error {
        match error {
            StreamChunkError::InvalidUtf8(utf8_err) => {
                io::Error::new(io::ErrorKind::InvalidData, utf8_err)
            }
            StreamChunkError::OffsetOverflow | StreamChunkError::BufferTooSmall { .. } => {
                io::Error::new(io::ErrorKind::InvalidInput, error)
            }
            StreamChunkError::Finished => io::Error::other(error),
        }
    }

    fn latched_sink_error(kind: io::ErrorKind) -> io::Error {
        // Never repeat `Interrupted` on subsequent calls: `io::Write::write_all`
        // and `io::copy` retry `Interrupted` in a loop.
        let kind = if kind == io::ErrorKind::Interrupted {
            io::ErrorKind::Other
        } else {
            kind
        };
        io::Error::new(kind, "chunk writer failed on an earlier sink error")
    }

    /// Zero-allocation [`std::io::Write`] adapter around [`StreamChunker`].
    ///
    /// Accepts arbitrary byte writes (including [`std::io::copy`], [`write!`],
    /// and [`writeln!`]), validates strict UTF-8 across write boundaries inside
    /// a caller-supplied `&mut [u8]` buffer of at least four bytes, and delivers
    /// each complete nonempty UTF-8 chunk to a fallible sink closure `F`.
    ///
    /// - [`Write::write`] accepts all supplied bytes on success and returns
    ///   `Ok(buf.len())`, delivering zero or more chunks to the sink.
    /// - [`Write::flush`] delivers any buffered complete characters immediately
    ///   while retaining a 1..=3 byte partial scalar for the next write.
    /// - [`finish`](Self::finish) delivers the final buffered chunk and rejects
    ///   an incomplete trailing scalar with [`io::ErrorKind::InvalidData`].
    ///   Dropping a `ChunkWriter` without calling `finish` discards buffered
    ///   bytes without invoking the sink.
    ///
    /// # Error semantics
    ///
    /// All errors are fail-closed:
    ///
    /// - Malformed UTF-8 or an incomplete trailing scalar at
    ///   [`finish`](Self::finish) stops immediately and returns
    ///   [`io::ErrorKind::InvalidData`] wrapping [`StreamUtf8Error`]
    ///   (retrievable via [`io::Error::get_ref`]). Call
    ///   [`recover`](Self::recover) to retrieve any valid, undelivered text
    ///   once.
    /// - Input that would exceed `u64::MAX` bytes returns
    ///   [`io::ErrorKind::InvalidInput`] wrapping
    ///   [`StreamChunkError::OffsetOverflow`].
    /// - Calls after a successful [`finish`](Self::finish) return
    ///   [`io::ErrorKind::Other`] wrapping [`StreamChunkError::Finished`].
    /// - A sink [`io::Error`] stops chunk delivery immediately without emitting
    ///   later chunks from the same write, returns the sink's error to the
    ///   caller, and latches failure so subsequent calls fail closed without
    ///   invoking the sink again.
    ///
    /// # Logging
    ///
    /// [`fmt::Debug`] formats only chunker metadata and any latched sink
    /// [`io::ErrorKind`]; it never prints buffered bytes, partial scalars,
    /// sink state, or I/O error payload messages.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::io::{self, Write as _};
    /// use strfence::stream::ChunkWriter;
    ///
    /// let mut storage = [0_u8; 4];
    /// let mut chunks = Vec::new();
    /// let mut writer = ChunkWriter::new(&mut storage, |chunk| {
    ///     chunks.push(chunk.to_owned());
    ///     Ok(())
    /// })?;
    /// io::copy(&mut io::Cursor::new("café!"), &mut writer)?;
    /// writer.finish()?;
    /// assert_eq!(chunks, ["caf", "é!"]);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub struct ChunkWriter<'buf, F> {
        chunker: StreamChunker<'buf>,
        emit: F,
        sink_failed: Option<io::ErrorKind>,
    }

    impl<F> fmt::Debug for ChunkWriter<'_, F> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("ChunkWriter")
                .field("chunker", &self.chunker)
                .field("sink_failed", &self.sink_failed)
                .finish_non_exhaustive()
        }
    }

    impl<'buf, F: FnMut(&str) -> io::Result<()>> ChunkWriter<'buf, F> {
        /// Creates a new `ChunkWriter` backed by `buf`, delivering each chunk to `emit`.
        ///
        /// Uses `buf.len()` as the maximum size of each delivered UTF-8 chunk.
        ///
        /// # Errors
        ///
        /// Returns [`StreamChunkError::BufferTooSmall`] if `buf.len() < 4`.
        pub fn new(buf: &'buf mut [u8], emit: F) -> Result<Self, StreamChunkError> {
            let chunker = StreamChunker::new(buf)?;
            Ok(Self {
                chunker,
                emit,
                sink_failed: None,
            })
        }

        /// Closes the stream and delivers the final buffered chunk on success.
        ///
        /// On an incomplete trailing UTF-8 scalar, this fails without sending
        /// the buffered text; call [`recover`](Self::recover) to retrieve any
        /// valid, undelivered text once.
        ///
        /// # Errors
        ///
        /// Returns [`io::ErrorKind::InvalidData`] if a prior write failed UTF-8
        /// validation or the stream ends in an incomplete scalar,
        /// [`io::ErrorKind::InvalidInput`] after an offset overflow,
        /// [`io::ErrorKind::Other`] if the writer has already finished, or any
        /// [`io::Error`] returned by the sink.
        pub fn finish(&mut self) -> io::Result<()> {
            if let Some(kind) = self.sink_failed {
                return Err(latched_sink_error(kind));
            }
            match self.chunker.try_finish(&mut self.emit) {
                Ok(()) => Ok(()),
                Err(TryChunkError::Chunk(error)) => Err(chunk_error_to_io(error)),
                Err(TryChunkError::Sink(error)) => {
                    self.sink_failed = Some(error.kind());
                    Err(error)
                }
            }
        }
    }

    impl<F> ChunkWriter<'_, F> {
        /// Returns the maximum size of an output chunk in bytes.
        #[must_use]
        pub const fn max_bytes(&self) -> usize {
            self.chunker.max_bytes()
        }

        /// Returns a shared reference to the underlying chunk sink.
        #[must_use]
        pub const fn sink(&self) -> &F {
            &self.emit
        }

        /// Returns a mutable reference to the underlying chunk sink.
        #[must_use]
        pub const fn sink_mut(&mut self) -> &mut F {
            &mut self.emit
        }

        /// Consumes the writer and returns the underlying chunk sink.
        ///
        /// Any buffered bytes that have not been flushed or finalized via
        /// [`finish`](Self::finish) are discarded without invoking the sink.
        #[must_use]
        pub fn into_inner(self) -> F {
            self.emit
        }

        /// Takes the valid, undelivered text once after a UTF-8 or offset-overflow failure.
        ///
        /// Returns `None` if the writer has not failed, finished successfully,
        /// failed in the sink, or has no complete buffered characters remaining.
        /// Recovery leaves the writer closed with its original error.
        pub fn recover(&mut self) -> Option<&str> {
            if self.sink_failed.is_some() {
                return None;
            }
            self.chunker.recover()
        }
    }

    impl<F: FnMut(&str) -> io::Result<()>> Write for ChunkWriter<'_, F> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let Some(kind) = self.sink_failed {
                return Err(latched_sink_error(kind));
            }
            match self.chunker.try_push(buf, &mut self.emit) {
                Ok(()) => Ok(buf.len()),
                Err(TryChunkError::Chunk(error)) => Err(chunk_error_to_io(error)),
                Err(TryChunkError::Sink(error)) => {
                    self.sink_failed = Some(error.kind());
                    Err(error)
                }
            }
        }

        fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
            self.write(buf).map(|_| ())
        }

        fn flush(&mut self) -> io::Result<()> {
            if let Some(kind) = self.sink_failed {
                return Err(latched_sink_error(kind));
            }
            match self.chunker.try_flush(&mut self.emit) {
                Ok(()) => Ok(()),
                Err(TryChunkError::Chunk(error)) => Err(chunk_error_to_io(error)),
                Err(TryChunkError::Sink(error)) => {
                    self.sink_failed = Some(error.kind());
                    Err(error)
                }
            }
        }
    }

    /// Owned result produced by [`clamp_reader`].
    #[derive(Clone, PartialEq, Eq, Hash)]
    pub struct OwnedStreamClamp {
        text: String,
        original_len: u64,
    }

    impl fmt::Debug for OwnedStreamClamp {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("OwnedStreamClamp")
                .field("retained_bytes", &self.text.len())
                .field("original_len", &self.original_len)
                .finish_non_exhaustive()
        }
    }

    impl OwnedStreamClamp {
        /// Returns the retained UTF-8 prefix.
        #[must_use]
        pub fn text(&self) -> &str {
            &self.text
        }

        /// Consumes the result and returns the owned UTF-8 prefix `String`.
        #[must_use]
        pub fn into_string(self) -> String {
            self.text
        }

        /// Returns the number of stream bytes retained in [`Self::text`], under the
        /// name every write and streaming result shares.
        #[must_use]
        pub fn raw_prefix_len(&self) -> usize {
            self.text.len()
        }

        /// Returns the total byte length of the validated stream.
        #[must_use]
        pub const fn original_len(&self) -> u64 {
            self.original_len
        }

        /// Returns whether clamping removed any bytes from the stream.
        #[must_use]
        pub fn was_truncated(&self) -> bool {
            (self.text.len() as u64) < self.original_len
        }

        /// Returns the number of original stream bytes omitted from the retained prefix.
        #[must_use]
        pub fn dropped_bytes(&self) -> u64 {
            self.original_len - (self.text.len() as u64)
        }
    }

    impl AsRef<str> for OwnedStreamClamp {
        #[inline]
        fn as_ref(&self) -> &str {
            &self.text
        }
    }

    impl AsRef<[u8]> for OwnedStreamClamp {
        #[inline]
        fn as_ref(&self) -> &[u8] {
            self.text.as_bytes()
        }
    }

    impl fmt::Display for OwnedStreamClamp {
        #[inline]
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.text)
        }
    }

    /// Error returned by [`clamp_reader`] and [`read_utf8_stream`].
    ///
    /// Debug formatting reports only the kind of an I/O error. Display
    /// formatting and the error source preserve the reader's message.
    pub enum StreamReadError {
        /// Underlying I/O error from the reader.
        Io(io::Error),
        /// Strict UTF-8 validation failed at the reported stream offset.
        InvalidUtf8(StreamUtf8Error),
        /// Input exceeded the caller-supplied `max_input_bytes` ceiling.
        InputLimitExceeded {
            /// Configured maximum allowed input bytes.
            max_input_bytes: u64,
        },
        /// Fallible reservation of the prefix buffer failed.
        AllocationFailed {
            /// Requested total buffer capacity in bytes.
            requested_bytes: usize,
        },
    }

    impl fmt::Debug for StreamReadError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Io(err) => f.debug_tuple("Io").field(&err.kind()).finish(),
                Self::InvalidUtf8(err) => f.debug_tuple("InvalidUtf8").field(err).finish(),
                Self::InputLimitExceeded { max_input_bytes } => f
                    .debug_struct("InputLimitExceeded")
                    .field("max_input_bytes", max_input_bytes)
                    .finish(),
                Self::AllocationFailed { requested_bytes } => f
                    .debug_struct("AllocationFailed")
                    .field("requested_bytes", requested_bytes)
                    .finish(),
            }
        }
    }

    impl fmt::Display for StreamReadError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Io(err) => err.fmt(f),
                Self::InvalidUtf8(err) => err.fmt(f),
                Self::InputLimitExceeded { max_input_bytes } => {
                    write!(f, "input exceeds the {max_input_bytes}-byte limit")
                }
                Self::AllocationFailed { requested_bytes } => {
                    write!(
                        f,
                        "failed to reserve {requested_bytes} bytes for stream buffer"
                    )
                }
            }
        }
    }

    impl std::error::Error for StreamReadError {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            match self {
                Self::Io(err) => Some(err),
                Self::InvalidUtf8(err) => Some(err),
                Self::InputLimitExceeded { .. } | Self::AllocationFailed { .. } => None,
            }
        }
    }

    fn reserve_with<E>(
        len: usize,
        cap: usize,
        additional: usize,
        limit: usize,
        mut reserve_exact: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<(), StreamReadError> {
        let additional = additional.min(limit.saturating_sub(len));
        let avail = cap.saturating_sub(len);
        if additional <= avail {
            return Ok(());
        }
        let required = len.saturating_add(additional);
        let target = if cap == 0 {
            required
        } else {
            cap.saturating_mul(2).max(required).min(limit)
        };
        let grow_need = target.saturating_sub(len);
        if reserve_exact(grow_need).is_ok() {
            return Ok(());
        }
        if grow_need > additional && reserve_exact(additional).is_ok() {
            return Ok(());
        }
        Err(StreamReadError::AllocationFailed {
            requested_bytes: required,
        })
    }

    fn reserve_prefix_within_limit(
        buf: &mut Vec<u8>,
        additional: usize,
        limit: usize,
    ) -> Result<(), StreamReadError> {
        reserve_with(buf.len(), buf.capacity(), additional, limit, |need| {
            buf.try_reserve_exact(need)
        })
    }

    /// Incrementally validates a [`Read`] stream as strict UTF-8 and retains up to
    /// `max_prefix_bytes` on a Unicode scalar value boundary.
    ///
    /// - Retries [`io::ErrorKind::Interrupted`] automatically.
    /// - When `max_input_bytes` is `Some(limit)`, probes at most one byte past
    ///   `limit` and returns [`StreamReadError::InputLimitExceeded`] immediately
    ///   if the stream exceeds `limit`.
    /// - Validates each 8 KiB chunk as it arrives so malformed UTF-8 fails fast
    ///   without buffering the remaining stream.
    /// - Grows the owned prefix buffer lazily via fallible `try_reserve_exact`,
    ///   never requesting more than `max_prefix_bytes`, and falls back to
    ///   reserving only the exact additional bytes needed for the current chunk
    ///   if geometric doubling fails (for example, near `isize::MAX / 2` on
    ///   32-bit targets or under memory pressure).
    ///
    /// # Error precedence (`InputLimitExceeded` vs `InvalidUtf8`)
    ///
    /// Each `read` call is checked against `max_input_bytes` *before* that chunk
    /// is passed to [`Utf8StreamValidator`], while earlier chunks are validated
    /// as soon as they arrive. Consequently, when an input both contains
    /// malformed UTF-8 at offset `< max_input_bytes` **and** exceeds
    /// `max_input_bytes` in total length, the returned error depends on reader
    /// chunk boundaries:
    ///
    /// - If the malformed bytes arrive in an earlier chunk that stays within the
    ///   remaining budget, [`StreamReadError::InvalidUtf8`] is returned
    ///   immediately without reading further chunks.
    /// - If the chunk containing the malformed bytes also crosses
    ///   `max_input_bytes` (for example, a single read exceeding the ceiling),
    ///   [`StreamReadError::InputLimitExceeded`] is returned before validating
    ///   that chunk.
    ///
    /// Callers that require deterministic `InputLimitExceeded`-before-UTF-8
    /// precedence regardless of chunking should enforce the raw byte ceiling
    /// before validating or drive [`Utf8StreamValidator`] directly.
    ///
    /// # Errors
    ///
    /// Returns [`StreamReadError`] on I/O failure, input-limit overflow,
    /// allocation failure, or invalid UTF-8 anywhere in the stream.
    pub fn clamp_reader<R: Read>(
        mut reader: R,
        max_prefix_bytes: usize,
        max_input_bytes: Option<u64>,
    ) -> Result<OwnedStreamClamp, StreamReadError> {
        let mut validator = Utf8StreamValidator::new();
        let mut prefix = Vec::new();
        let mut first_dropped_byte: Option<u8> = None;
        let mut chunk = [0_u8; READ_CHUNK_BYTES];
        let mut remaining = max_input_bytes;

        loop {
            let max_read = match remaining {
                Some(0) => 1,
                Some(rem) => usize::try_from(rem.saturating_add(1))
                    .map_or(READ_CHUNK_BYTES, |cap| cap.min(READ_CHUNK_BYTES)),
                None => READ_CHUNK_BYTES,
            };

            let count = match reader.read(&mut chunk[..max_read]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(StreamReadError::Io(err)),
            };

            if let Some(rem) = remaining.as_mut() {
                let count_u64 = count as u64;
                if count_u64 > *rem {
                    return Err(StreamReadError::InputLimitExceeded {
                        max_input_bytes: max_input_bytes.unwrap_or(0),
                    });
                }
                *rem -= count_u64;
            }

            let data = &chunk[..count];
            validator.push(data).map_err(StreamReadError::InvalidUtf8)?;

            let room = max_prefix_bytes.saturating_sub(prefix.len());
            if room > 0 {
                let take = data.len().min(room);
                reserve_prefix_within_limit(&mut prefix, take, max_prefix_bytes)?;
                prefix.extend_from_slice(&data[..take]);
                if take < data.len() && first_dropped_byte.is_none() {
                    first_dropped_byte = Some(data[take]);
                }
            } else if first_dropped_byte.is_none() {
                first_dropped_byte = Some(data[0]);
            }
        }

        let total_bytes = validator.finish().map_err(StreamReadError::InvalidUtf8)?;
        let filled = prefix.len();
        let end = clamp_prefix_end(&prefix, filled, first_dropped_byte);
        prefix.truncate(end);
        let text = String::from_utf8(prefix)
            .map_err(|err| StreamReadError::InvalidUtf8(to_stream_error(0, err.utf8_error())))?;
        Ok(OwnedStreamClamp {
            text,
            original_len: total_bytes,
        })
    }

    /// Reads a complete UTF-8 stream bounded to at most `max_input_bytes` bytes
    /// with fallible allocation and fail-fast per-chunk UTF-8 validation.
    ///
    /// Unlike buffering an entire stream into a `Vec<u8>` before calling
    /// `String::from_utf8`, malformed UTF-8 in an early chunk fails immediately
    /// without reading or allocating for the remainder of the stream.
    ///
    /// Because each read is checked against `max_input_bytes` before validating
    /// that chunk while earlier chunks are validated as they arrive, streams that
    /// both exceed `max_input_bytes` and contain invalid UTF-8 before the limit
    /// may return either [`StreamReadError::InvalidUtf8`] or
    /// [`StreamReadError::InputLimitExceeded`] depending on reader chunking; see
    /// [`clamp_reader`] for details. Callers that require strict
    /// `InputLimitExceeded`-first semantics across arbitrary chunk boundaries
    /// should enforce the raw byte ceiling first or drive
    /// [`Utf8StreamValidator`] directly.
    ///
    /// # Errors
    ///
    /// Returns [`StreamReadError`] on I/O failure, input exceeding
    /// `max_input_bytes`, fallible allocation failure, or invalid UTF-8.
    pub fn read_utf8_stream<R: Read>(
        reader: R,
        max_input_bytes: usize,
    ) -> Result<String, StreamReadError> {
        clamp_reader(reader, max_input_bytes, Some(max_input_bytes as u64))
            .map(OwnedStreamClamp::into_string)
    }

    #[cfg(test)]
    mod tests {
        use std::string::ToString as _;
        use std::vec::Vec;

        use super::{StreamReadError, reserve_prefix_within_limit, reserve_with};

        #[test]
        fn reserve_with_falls_back_to_exact_additional_when_doubling_fails() {
            // Simulate a 32-bit-style allocator ceiling where doubling past 1 GiB fails
            // (`isize::MAX / 2` cliff) while reserving only `additional` succeeds.
            let len = (1_usize << 30) + 1;
            let cap = len;
            let additional = 8192;
            let limit = (1_usize << 31) - 1;
            let max_allowed_total = (1_usize << 30) + 65_536;
            let mut attempts = Vec::new();

            let res = reserve_with(len, cap, additional, limit, |need| {
                attempts.push(need);
                if len.saturating_add(need) <= max_allowed_total {
                    Ok(())
                } else {
                    Err(())
                }
            });

            assert!(res.is_ok());
            // First tried doubled target capped to `limit`, then fell back to exact `additional`.
            assert_eq!(attempts, [limit - len, additional]);
        }

        #[test]
        fn reserve_with_reports_required_bytes_when_both_doubling_and_fallback_fail() {
            let len = 1024;
            let cap = 1024;
            let additional = 256;
            let limit = 4096;
            let mut attempts = Vec::new();

            let err = reserve_with(len, cap, additional, limit, |need| {
                attempts.push(need);
                Err::<(), ()>(())
            })
            .unwrap_err();

            assert_eq!(attempts, [1024, 256]);
            assert!(matches!(
                err,
                StreamReadError::AllocationFailed {
                    requested_bytes: 1280
                }
            ));
        }

        #[test]
        fn reserve_with_skips_redundant_attempt_when_target_equals_required() {
            let mut attempts = Vec::new();
            let err = reserve_with(0, 0, 512, 4096, |need| {
                attempts.push(need);
                Err::<(), ()>(())
            })
            .unwrap_err();

            assert_eq!(attempts, [512]);
            assert!(matches!(
                err,
                StreamReadError::AllocationFailed {
                    requested_bytes: 512
                }
            ));
        }

        #[test]
        fn reserve_prefix_within_limit_handles_capacity_overflow_cleanly() {
            let mut buf = Vec::new();
            let err = reserve_prefix_within_limit(&mut buf, usize::MAX, usize::MAX).unwrap_err();
            assert!(matches!(
                err,
                StreamReadError::AllocationFailed {
                    requested_bytes: usize::MAX
                }
            ));
            assert!(err.to_string().contains("failed to reserve"));
        }

        #[test]
        fn chunk_writer_offset_overflow_latches_and_allows_recovery() {
            use std::io::{self, Write as _};

            use super::{ChunkWriter, StreamChunkError};

            let mut storage = [0_u8; 4];
            let mut writer = ChunkWriter::new(&mut storage, |_| {
                panic!("sink must not be called on offset overflow")
            })
            .unwrap();
            writer.chunker.valid_bytes = u64::MAX - 3;
            assert_eq!(writer.write(b"ok\xc3").unwrap(), 3);

            let err = writer.write(b"\xa9").unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(
                err.get_ref()
                    .and_then(|e| e.downcast_ref::<StreamChunkError>()),
                Some(&StreamChunkError::OffsetOverflow)
            );
            assert_eq!(writer.recover(), Some("ok"));
            assert_eq!(writer.recover(), None);

            for follow_up in [
                writer.write(b"").map(|_| ()),
                writer.flush(),
                writer.finish(),
            ] {
                let err = follow_up.unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
                assert_eq!(
                    err.get_ref()
                        .and_then(|e| e.downcast_ref::<StreamChunkError>()),
                    Some(&StreamChunkError::OffsetOverflow)
                );
            }
        }
    }
}

#[cfg(feature = "std")]
pub use std_io::{ChunkWriter, OwnedStreamClamp, StreamReadError, clamp_reader, read_utf8_stream};

#[test]
fn chunker_counts_partial_scalars_before_accepting_more_bytes() {
    let mut storage = [0; 4];
    let mut stream = StreamChunker::new(&mut storage).unwrap();
    stream.valid_bytes = u64::MAX - 3;
    stream.push(b"ok\xc3", |_| panic!()).unwrap();
    let overflow = Err(StreamChunkError::OffsetOverflow);
    assert_eq!(stream.push(b"\xa9", |_| panic!()), overflow);
    assert_eq!(stream.recover(), Some("ok"));
    assert_eq!(stream.finish(|_| panic!()), overflow);
}

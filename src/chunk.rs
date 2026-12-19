//! Borrowed, lossless chunks for complete inputs.

use crate::floor_char_boundary;
use core::{fmt, iter::FusedIterator, str::Utf8Error};

/// Why the whole input cannot be split into valid, bounded chunks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChunkError {
    /// Even an empty input requires a positive chunk limit.
    ZeroLimit,
    /// The byte slice is malformed or ends in an incomplete sequence.
    InvalidUtf8(Utf8Error),
    /// A scalar is wider than the requested byte limit.
    CharacterTooWide {
        /// Starting byte offset of the first character that cannot fit.
        offset: usize,
        /// Minimum number of bytes needed for this character.
        required: usize,
        /// Requested maximum chunk size in bytes.
        limit: usize,
    },
}

impl fmt::Display for ChunkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroLimit => f.write_str("chunk size must be at least one byte"),
            Self::InvalidUtf8(err) => err.fmt(f),
            Self::CharacterTooWide {
                offset,
                required,
                limit,
            } => write!(
                f,
                "character at byte offset {offset} needs {required} bytes, exceeding the {limit}-byte chunk limit"
            ),
        }
    }
}

impl core::error::Error for ChunkError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::InvalidUtf8(err) => Some(err),
            _ => None,
        }
    }
}

/// Nonempty slices of the original text, in order. See [`chunk_str`].
#[derive(Clone)]
pub struct Chunks<'a> {
    remaining: &'a str,
    limit: usize,
}

impl fmt::Debug for Chunks<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Chunks")
            .field("remaining_bytes", &self.remaining.len())
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

impl<'a> Iterator for Chunks<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining.is_empty() {
            return None;
        }
        // Construction guarantees that even the widest scalar fits.
        let end = floor_char_boundary(self.remaining, self.limit);
        let (chunk, rest) = self.remaining.split_at(end);
        self.remaining = rest;
        Some(chunk)
    }
}

impl FusedIterator for Chunks<'_> {}

/// Splits a string into the longest consecutive slices that fit in
/// `max_bytes` each. Joining them reproduces the original bytes exactly.
/// Empty input gives no chunks. A boundary can split a word or grapheme.
///
/// For limits of four or more bytes, construction takes constant time.
/// Smaller limits require a scan before the first chunk. Neither construction
/// nor iteration allocates or copies the text.
///
/// # Errors
///
/// Returns [`ChunkError::ZeroLimit`] for zero, or [`ChunkError::CharacterTooWide`]
/// for the first scalar that cannot fit, before returning an iterator.
///
/// ```
/// use strfence::{chunk_str, ChunkError};
///
/// assert!(chunk_str("café!", 4).unwrap().eq(["caf", "é!"]));
/// assert_eq!(chunk_str("Go🦀!", 3).unwrap_err(),
///     ChunkError::CharacterTooWide { offset: 2, required: 4, limit: 3 });
/// ```
pub fn chunk_str(input: &str, max_bytes: usize) -> Result<Chunks<'_>, ChunkError> {
    if max_bytes == 0 {
        return Err(ChunkError::ZeroLimit);
    }
    if max_bytes < 4 {
        for (offset, ch) in input.char_indices() {
            let required = ch.len_utf8();
            if required > max_bytes {
                return Err(ChunkError::CharacterTooWide {
                    offset,
                    required,
                    limit: max_bytes,
                });
            }
        }
    }
    Ok(Chunks {
        remaining: input,
        limit: max_bytes,
    })
}

/// Validates the entire byte slice once, then splits it like [`chunk_str`].
/// Use [`crate::stream::StreamChunker`] when bytes arrive incrementally.
///
/// # Errors
///
/// A zero limit takes precedence. Otherwise malformed input returns
/// [`ChunkError::InvalidUtf8`] before checking character widths. As with
/// [`chunk_str`], every error is reported before any output.
///
/// ```
/// use strfence::chunk_utf8;
///
/// assert!(chunk_utf8(b"abcdef", 2).unwrap().eq(["ab", "cd", "ef"]));
/// assert!(chunk_utf8(b"abcdef\xff", 2).is_err());
/// ```
pub fn chunk_utf8(input: &[u8], max_bytes: usize) -> Result<Chunks<'_>, ChunkError> {
    if max_bytes == 0 {
        return Err(ChunkError::ZeroLimit);
    }
    chunk_str(
        core::str::from_utf8(input).map_err(ChunkError::InvalidUtf8)?,
        max_bytes,
    )
}

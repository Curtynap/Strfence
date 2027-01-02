//! Zero-allocation Markdown previews that never leave a fenced code block open.
//!
//! A byte or line clamp can stop inside a fenced code block, and the unclosed
//! fence then swallows whatever follows the preview. [`clamp_str_markdown`] and
//! its siblings track fences, pick a readable break, and close an open fence
//! within the byte budget. The result is a [`MarkdownPiece`]: a borrowed
//! [`MarkdownPiece::body`] plus the closing fence its `Display` output adds.
//!
//! Breaks are chosen in this order:
//!
//! 1. The last block boundary (a blank line, an ATX heading, or the edge of a
//!    fenced block) that fills at least half of the budget.
//! 2. The last line end, skipping a heading whose text would be cut.
//! 3. Unicode whitespace, then a scalar boundary, when no earlier line fits.
//!
//! This is a fence scanner, not a `CommonMark` parser. It recognizes fences and
//! headings indented by up to three spaces. It does not recognize fences inside
//! block quotes or deeper list items, and it does not repair inline code,
//! emphasis or links when it has to cut within a line. LF, CRLF and a bare CR
//! all end a line, as in `CommonMark`.
//!
//! ```
//! use strfence::markdown::clamp_str_markdown;
//!
//! let piece = clamp_str_markdown("```rust\nlet a = 1;\nlet b = 2;\n```\n", 24);
//! assert_eq!(piece.body(), "```rust\nlet a = 1;");
//! assert_eq!(piece.to_string(), "```rust\nlet a = 1;\n```");
//! assert_eq!(piece.rendered_len(), 22);
//! ```

use core::fmt::{self, Write as _};
use core::str::Utf8Error;

use crate::{clamp_utf8, floor_char_boundary};

/// Marker byte and run length of an open fence.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Fence {
    marker: u8,
    len: usize,
}

impl Fence {
    /// Bytes in the line break and marker run that close this fence.
    const fn closing_len(self) -> usize {
        self.len.saturating_add(1)
    }
}

/// A Markdown prefix and the closing fence needed to render it on its own.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct MarkdownPiece<'a> {
    body: &'a str,
    original_len: usize,
    open: Option<Fence>,
}

impl fmt::Debug for MarkdownPiece<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MarkdownPiece")
            .field("retained_bytes", &self.body.len())
            .field("original_len", &self.original_len)
            .field("rendered_len", &self.rendered_len())
            .field("closes_fence", &self.closes_fence())
            .finish_non_exhaustive()
    }
}

impl<'a> MarkdownPiece<'a> {
    /// Returns the retained prefix, borrowed verbatim from the original input.
    #[must_use]
    pub const fn body(&self) -> &'a str {
        self.body
    }

    /// Returns the original input length in bytes.
    #[must_use]
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns whether the cap removed any input bytes.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.body.len() < self.original_len
    }

    /// Returns the number of original input bytes removed by clamping.
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.original_len - self.body.len()
    }

    /// Returns whether the rendered output adds a closing fence to the body.
    #[must_use]
    pub const fn closes_fence(&self) -> bool {
        self.open.is_some()
    }

    /// Returns the byte length of the `Display` output, closing fence included.
    #[must_use]
    pub const fn rendered_len(&self) -> usize {
        match self.open {
            Some(fence) => self.body.len() + fence.closing_len(),
            None => self.body.len(),
        }
    }

    /// Writes the rendered piece to the start of `dst` and returns its length.
    ///
    /// Returns `None` and leaves `dst` unchanged when it is shorter than
    /// [`MarkdownPiece::rendered_len`].
    #[must_use]
    pub fn write_into(&self, dst: &mut [u8]) -> Option<usize> {
        let dst = dst.get_mut(..self.rendered_len())?;
        let (body, closing) = dst.split_at_mut(self.body.len());
        body.copy_from_slice(self.body.as_bytes());
        if let (Some(fence), Some((newline, run))) = (self.open, closing.split_first_mut()) {
            *newline = b'\n';
            run.fill(fence.marker);
        }
        Some(self.rendered_len())
    }
}

impl fmt::Display for MarkdownPiece<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.body)?;
        if let Some(fence) = self.open {
            f.write_char('\n')?;
            for _ in 0..fence.len {
                f.write_char(char::from(fence.marker))?;
            }
        }
        Ok(())
    }
}

/// Removes up to three leading spaces, or returns `None` for a deeper indent.
fn strip_indent(line: &[u8]) -> Option<&[u8]> {
    let spaces = line.iter().take_while(|&&b| b == b' ').count();
    if spaces <= 3 {
        Some(&line[spaces..])
    } else {
        None
    }
}

/// Splits a leading run of at least three fence markers from `line`.
fn fence_run(line: &[u8]) -> Option<(Fence, &[u8])> {
    let line = strip_indent(line)?;
    let marker = *line.first()?;
    if marker != b'`' && marker != b'~' {
        return None;
    }
    let len = line.iter().take_while(|&&b| b == marker).count();
    if len < 3 {
        return None;
    }
    Some((Fence { marker, len }, &line[len..]))
}

/// Returns the fence state after `line`, given the state before it.
fn fence_after(open: Option<Fence>, line: &[u8]) -> Option<Fence> {
    let Some((run, rest)) = fence_run(line) else {
        return open;
    };
    match open {
        Some(fence) => {
            let closes = run.marker == fence.marker && run.len >= fence.len && is_blank(rest);
            if closes { None } else { open }
        }
        // A backtick in the info string makes the line inline code, not a fence.
        None if run.marker == b'`' && rest.contains(&b'`') => None,
        None => Some(run),
    }
}

fn is_blank(line: &[u8]) -> bool {
    line.iter().all(|&b| b == b' ' || b == b'\t')
}

fn is_heading(line: &[u8]) -> bool {
    let Some(line) = strip_indent(line) else {
        return false;
    };
    let level = line.iter().take_while(|&&b| b == b'#').count();
    (1..=6).contains(&level) && matches!(line.get(level), None | Some(b' ' | b'\t'))
}

/// Cuts within the line starting at `start`, which has no end inside the budget.
fn cut_in_line(input: &str, start: usize, max_bytes: usize, open: Option<Fence>) -> Option<usize> {
    let budget = max_bytes.checked_sub(open.map_or(0, Fence::closing_len))?;
    let bytes = input.as_bytes();
    let mut limit = floor_char_boundary(input, budget);
    if limit <= start {
        return None;
    }
    // The line may end inside max_bytes but leave no room for the closing fence.
    if let Some(end) = bytes[start..limit]
        .iter()
        .position(|&b| b == b'\n' || b == b'\r')
    {
        limit = start + end;
    }
    let line = &input[start..limit];
    let ends_word = input[limit..]
        .chars()
        .next()
        .is_none_or(char::is_whitespace);
    let word = if ends_word {
        line.trim_end()
    } else {
        line.rfind(char::is_whitespace)
            .map_or("", |at| line[..at].trim_end())
    };
    // A shortened line can itself open or close a fence, which the full line did not.
    [word.len(), line.len()]
        .into_iter()
        .find(|&len| len > 0 && fence_after(open, &line.as_bytes()[..len]) == open)
        .map(|len| start + len)
}

/// Finds the cut for an input longer than `max_bytes`, and the fence open there.
fn find_cut(input: &str, max_bytes: usize) -> (usize, Option<Fence>) {
    let bytes = input.as_bytes();
    // A terminator sitting exactly at the cap still ends a line that fits.
    let window = &bytes[..max_bytes.saturating_add(1).min(bytes.len())];
    let mut open = None;
    let mut start = 0;
    let mut last_line = None;
    let mut last_block = None;

    while let Some(offset) = window[start..]
        .iter()
        .position(|&b| b == b'\n' || b == b'\r')
    {
        let end = start + offset;
        let line = &bytes[start..end];
        let next = fence_after(open, line);
        let blank = is_blank(line);

        let heading = open.is_none() && is_heading(line);
        if open.is_none() && (blank || next.is_some() || heading) {
            last_block = last_line;
        }
        // An opening fence alone would render an empty code block, and a heading
        // alone announces text that was cut, so keep it only as a last resort.
        let opens = open.is_none() && next.is_some();
        let stranded = heading && last_line.is_some();
        if !(blank || opens || stranded) {
            let cost = next.map_or(0, Fence::closing_len);
            if end.saturating_add(cost) <= max_bytes {
                last_line = Some((end, next));
                if open.is_some() && next.is_none() {
                    last_block = last_line;
                }
            } else if last_line.is_none() {
                break;
            }
        }

        open = next;
        start = end + 1;
        if bytes[end] == b'\r' && bytes.get(start) == Some(&b'\n') {
            start += 1;
        }
        if start > window.len() {
            break;
        }
    }

    last_block
        .filter(|&(end, _)| end >= max_bytes / 2)
        .or(last_line)
        .or_else(|| cut_in_line(input, start, max_bytes, open).map(|end| (end, open)))
        .unwrap_or((0, None))
}

/// Borrows a Markdown prefix of `input` whose rendered form, including any
/// closing fence, fits within `max_bytes`.
///
/// See the [module documentation](self) for how the break is chosen.
///
/// - When `input.len() <= max_bytes`, returns all of `input` unchanged, even if
///   the source itself leaves a fence open.
/// - Otherwise [`MarkdownPiece::rendered_len`] is at most `max_bytes`, and the
///   rendered text leaves no fence open. The body ends before the line
///   terminator at the break.
/// - Returns an empty body when nothing useful fits, for example when the
///   budget cannot hold an opening fence, some content, and a closing fence.
///
/// Scans `O(max_bytes)` bytes without allocating.
///
/// # Examples
///
/// ```
/// use strfence::markdown::clamp_str_markdown;
///
/// let piece = clamp_str_markdown("Intro text.\n\n## Details\nMore text here.", 24);
/// assert_eq!(piece.body(), "Intro text.");
/// assert!(!piece.closes_fence());
///
/// let code = clamp_str_markdown("~~~~\nfirst\nsecond\n~~~~", 16);
/// assert_eq!(code.to_string(), "~~~~\nfirst\n~~~~");
/// ```
#[must_use]
pub fn clamp_str_markdown(input: &str, max_bytes: usize) -> MarkdownPiece<'_> {
    let (end, open) = if input.len() <= max_bytes {
        (input.len(), None)
    } else {
        find_cut(input, max_bytes)
    };
    MarkdownPiece {
        body: &input[..end],
        original_len: input.len(),
        open,
    }
}

/// Borrows a Markdown prefix of `input` like [`clamp_str_markdown`], reserving
/// `suffix_bytes` only when truncation is required.
///
/// Start the suffix with a line break. Text on the same line as a closing fence
/// stops it from closing the block.
///
/// If `suffix_bytes > max_bytes` and truncation occurs, returns an empty body.
///
/// # Examples
///
/// ```
/// use strfence::markdown::clamp_str_markdown_for_suffix;
///
/// let suffix = "\n...";
/// let piece = clamp_str_markdown_for_suffix("```\none\nthree\n```", 15, suffix.len());
/// assert_eq!(piece.to_string(), "```\none\n```");
/// assert!(piece.rendered_len() + suffix.len() <= 15);
/// ```
#[must_use]
pub fn clamp_str_markdown_for_suffix(
    input: &str,
    max_bytes: usize,
    suffix_bytes: usize,
) -> MarkdownPiece<'_> {
    if input.len() <= max_bytes {
        clamp_str_markdown(input, max_bytes)
    } else {
        clamp_str_markdown(input, max_bytes.saturating_sub(suffix_bytes))
    }
}

/// Validates `input` as full-slice strict UTF-8, then clamps it like
/// [`clamp_str_markdown`].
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
/// use strfence::markdown::clamp_utf8_markdown;
///
/// let piece = clamp_utf8_markdown(b"one\ntwo", 5).unwrap();
/// assert_eq!(piece.body(), "one");
///
/// let err = clamp_utf8_markdown(b"one\ntwo\xff", 5).unwrap_err();
/// assert_eq!(err.valid_up_to(), 7);
/// ```
pub fn clamp_utf8_markdown(input: &[u8], max_bytes: usize) -> Result<MarkdownPiece<'_>, Utf8Error> {
    clamp_utf8_markdown_for_suffix(input, max_bytes, 0)
}

/// Validates `input` as full-slice strict UTF-8, then clamps it like
/// [`clamp_str_markdown_for_suffix`].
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
/// use strfence::markdown::clamp_utf8_markdown_for_suffix;
///
/// let piece = clamp_utf8_markdown_for_suffix(b"one\ntwo\nthree", 11, 4).unwrap();
/// assert_eq!(piece.body(), "one\ntwo");
/// ```
pub fn clamp_utf8_markdown_for_suffix(
    input: &[u8],
    max_bytes: usize,
    suffix_bytes: usize,
) -> Result<MarkdownPiece<'_>, Utf8Error> {
    // Four extra bytes keep at least one whole scalar past the cap in view.
    let validated = clamp_utf8(input, max_bytes.saturating_add(4))?;
    let mut piece = clamp_str_markdown_for_suffix(validated.text(), max_bytes, suffix_bytes);
    piece.original_len = input.len();
    Ok(piece)
}

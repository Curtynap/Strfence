//! Splitting Markdown into prose and fenced code blocks.

use core::fmt;
use core::iter::FusedIterator;

use super::{Cursor, Fence, Kind, Scanner};

/// One part of a Markdown document, borrowed verbatim.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MarkdownSegment<'a> {
    /// Everything outside fenced code: text, headings, HTML, inline and indented code.
    Prose(&'a str),
    /// One fenced code block, with its fences.
    Code(CodeBlock<'a>),
    /// The rest of the input, from the first line nested more than 32 containers deep.
    Unscanned(&'a str),
}

impl<'a> MarkdownSegment<'a> {
    /// Returns the segment's input bytes. Joining every segment's source gives the input.
    #[must_use]
    pub const fn source(&self) -> &'a str {
        match self {
            Self::Prose(text) | Self::Unscanned(text) => text,
            Self::Code(code) => code.source,
        }
    }
}

impl fmt::Debug for MarkdownSegment<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, len) = match self {
            Self::Prose(text) => ("Prose", text.len()),
            Self::Unscanned(text) => ("Unscanned", text.len()),
            Self::Code(code) => return f.debug_tuple("Code").field(code).finish(),
        };
        f.debug_struct(name)
            .field("source_bytes", &len)
            .finish_non_exhaustive()
    }
}

/// A fenced code block.
///
/// `Display` writes the code alone, as a Markdown renderer would: every line of
/// [`CodeBlock::lines`] followed by LF. It is ready to copy or highlight.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct CodeBlock<'a> {
    source: &'a str,
    content: &'a str,
    info: &'a str,
    strip: Strip,
    closed: bool,
}

/// What precedes the code on each content line.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Strip {
    /// Number of `>` markers.
    quotes: usize,
    /// Columns of whitespace to remove after the last `>`.
    columns: usize,
}

impl Strip {
    fn new(prefix: &str) -> Self {
        let bytes = prefix.as_bytes();
        let mut strip = Self {
            quotes: 0,
            columns: 0,
        };
        let mut column = 0;
        for (index, &byte) in bytes.iter().enumerate() {
            let width = if byte == b'\t' { 4 - column % 4 } else { 1 };
            column += width;
            strip.columns += width;
            if byte == b'>' {
                strip.quotes += 1;
                strip.columns = 0;
            } else if index > 0 && bytes[index - 1] == b'>' && matches!(byte, b' ' | b'\t') {
                // A `>` absorbs one column of the whitespace after it.
                strip.columns -= 1;
            }
        }
        strip
    }
}

impl<'a> CodeBlock<'a> {
    /// Returns the whole block as it appears in the input, fences included.
    ///
    /// It is the opening fence line, then [`CodeBlock::raw_content`], then the closing
    /// fence line if [`CodeBlock::is_closed`].
    #[must_use]
    pub const fn source(&self) -> &'a str {
        self.source
    }

    /// Returns the input between the fences, including its last line terminator.
    ///
    /// In a list item or block quote, every line still has its container prefix, such
    /// as `> `. Use [`CodeBlock::lines`] or `Display` to remove it.
    #[must_use]
    pub const fn raw_content(&self) -> &'a str {
        self.content
    }

    /// Returns [`CodeBlock::raw_content`] if the opening fence is not indented and not in
    /// a container, so it is exactly the code.
    ///
    /// Otherwise returns `None`, even if no line has anything to remove. The line
    /// terminators are the input's own.
    #[must_use]
    pub const fn verbatim_content(&self) -> Option<&'a str> {
        if self.strip.quotes == 0 && self.strip.columns == 0 {
            Some(self.content)
        } else {
            None
        }
    }

    /// Yields the lines of code without terminators, container prefixes or the opening
    /// fence's own indentation.
    #[must_use]
    pub const fn lines(&self) -> CodeLines<'a> {
        CodeLines {
            rest: self.content,
            strip: self.strip,
        }
    }

    /// Returns the text after the opening fence, trimmed but otherwise as written.
    #[must_use]
    pub fn info(&self) -> &'a str {
        self.info.trim_start()
    }

    /// Returns the language tag as written, or `None` if the block has none.
    ///
    /// The tag is the info string up to the first whitespace, `,` or `{`, so
    /// `rust,no_run` and `js {1,3}` give `rust` and `js`. An info string that starts
    /// with `,` or `{` has no tag. Read [`CodeBlock::info`] for other conventions.
    #[must_use]
    pub fn tag(&self) -> Option<&'a str> {
        self.info()
            .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
            .next()
            .filter(|tag| !tag.is_empty())
    }

    /// Looks the tag up in the caller's alias table, ignoring ASCII case.
    ///
    /// The first matching row wins. Returns `None` for a block without a tag and for a
    /// tag that is not in the table; [`CodeBlock::tag`] tells them apart.
    ///
    /// ```
    /// use strfence::markdown::{MarkdownSegment, markdown_segments};
    ///
    /// #[derive(Clone, Copy, Debug, PartialEq)]
    /// enum Lang { Python, Rust }
    ///
    /// // To support another language, add a row.
    /// const LANGS: &[(&str, Lang)] = &[
    ///     ("python", Lang::Python),
    ///     ("python3", Lang::Python),
    ///     ("py", Lang::Python),
    ///     ("rust", Lang::Rust),
    /// ];
    ///
    /// let mut segments = markdown_segments("Run:\n```Py title=x\nprint(1)\n```\n");
    /// assert_eq!(segments.next(), Some(MarkdownSegment::Prose("Run:\n")));
    /// let Some(MarkdownSegment::Code(code)) = segments.next() else { panic!() };
    /// assert_eq!(code.tag(), Some("Py"));
    /// assert_eq!(code.language(LANGS), Some(Lang::Python));
    /// assert_eq!(code.verbatim_content(), Some("print(1)\n"));
    /// ```
    #[must_use]
    pub fn language<T: Copy>(&self, aliases: &[(&str, T)]) -> Option<T> {
        let tag = self.tag()?;
        aliases
            .iter()
            .find(|(alias, _)| alias.eq_ignore_ascii_case(tag))
            .map(|&(_, language)| language)
    }

    /// Returns whether the block has its own closing fence.
    ///
    /// Without one, it ends with its list item or block quote, or with the input.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.closed
    }
}

impl fmt::Display for CodeBlock<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(code) = self.verbatim_content() {
            if code.ends_with('\n') && !code.contains('\r') {
                return f.write_str(code);
            }
        }
        for line in self.lines() {
            line.write_to(f)?;
            f.write_str("\n")?;
        }
        Ok(())
    }
}

impl fmt::Debug for CodeBlock<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeBlock")
            .field("source_bytes", &self.source.len())
            .field("content_bytes", &self.content.len())
            .field("info_bytes", &self.info().len())
            .field("is_closed", &self.closed)
            .finish_non_exhaustive()
    }
}

/// One line of code. Its `Display` output is the exact code, without a terminator.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct CodeLine<'a> {
    pad: usize,
    text: &'a str,
}

impl<'a> CodeLine<'a> {
    /// Returns the borrowed part of the line.
    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.text
    }

    /// Returns how many spaces belong before [`CodeLine::text`].
    ///
    /// Nonzero (at most 3) only when the removed prefix or fence indentation ends inside
    /// a tab.
    #[must_use]
    pub const fn pad(&self) -> usize {
        self.pad
    }

    fn write_to(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for _ in 0..self.pad {
            f.write_str(" ")?;
        }
        f.write_str(self.text)
    }
}

impl fmt::Display for CodeLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_to(f)
    }
}

impl fmt::Debug for CodeLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeLine")
            .field("pad", &self.pad)
            .field("text_bytes", &self.text.len())
            .finish_non_exhaustive()
    }
}

/// Iterator returned by [`CodeBlock::lines`].
#[derive(Clone)]
pub struct CodeLines<'a> {
    rest: &'a str,
    strip: Strip,
}

impl fmt::Debug for CodeLines<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeLines")
            .field("remaining_bytes", &self.rest.len())
            .finish_non_exhaustive()
    }
}

impl<'a> Iterator for CodeLines<'a> {
    type Item = CodeLine<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let (end, next) = line_end(self.rest.as_bytes(), 0);
        let line = &self.rest[..end];
        self.rest = &self.rest[next..];
        let mut cursor = Cursor::new(line.as_bytes());
        for _ in 0..self.strip.quotes {
            cursor.skip_indent();
            cursor.eat_bytes(1);
            cursor.eat_column();
        }
        cursor.eat_columns(self.strip.columns);
        // A partly consumed tab is still at the cursor.
        let text = &line[cursor.pos + usize::from(cursor.tab > 0)..];
        Some(CodeLine {
            pad: cursor.tab,
            text,
        })
    }
}

impl FusedIterator for CodeLines<'_> {}

/// Returns the end of the line at `start`, and the start of the line after it.
fn line_end(bytes: &[u8], start: usize) -> (usize, usize) {
    const LOW: u64 = u64::from_ne_bytes([1; 8]);
    const HIGH: u64 = LOW << 7;
    let mut rest = &bytes[start..];
    let offset = loop {
        let Some((word, tail)) = rest.split_first_chunk() else {
            break rest.iter().position(|&b| b == b'\n' || b == b'\r');
        };
        let word = u64::from_le_bytes(*word);
        let (lf, cr) = (word ^ (LOW * 0x0A), word ^ (LOW * 0x0D));
        let found = (lf.wrapping_sub(LOW) & !lf | cr.wrapping_sub(LOW) & !cr) & HIGH;
        if found != 0 {
            // The lowest set bit is exact. A false positive can only follow a real match.
            break Some(found.trailing_zeros() as usize / 8);
        }
        rest = tail;
    };
    let Some(offset) = offset else {
        return (bytes.len(), bytes.len());
    };
    let end = bytes.len() - rest.len() + offset;
    let crlf = bytes[end..].starts_with(b"\r\n");
    (end, end + 1 + usize::from(crlf))
}

/// Iterator returned by [`markdown_segments`].
#[derive(Clone)]
pub struct MarkdownSegments<'a> {
    input: &'a str,
    /// Start of the segment being built.
    start: usize,
    /// Start of the next line to scan.
    pos: usize,
    scanner: Scanner<'a>,
    /// The fence of the segment being built, and where its content starts.
    open: Option<(Fence<'a>, usize)>,
}

impl fmt::Debug for MarkdownSegments<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MarkdownSegments")
            .field("remaining_bytes", &(self.input.len() - self.start))
            .finish_non_exhaustive()
    }
}

/// Splits `input` into prose and fenced code blocks, in order and without gaps.
///
/// Fences follow the same rules as [`clamp_str_markdown`](super::clamp_str_markdown),
/// including inside lists and block quotes. Every segment is nonempty and starts at the
/// start of a line, so the prefix before a fence, such as `- `, is part of the code
/// block's source. Takes linear time and never allocates.
///
/// If a line is nested more than 32 containers deep, the rest of the input is one final
/// [`MarkdownSegment::Unscanned`]. Remove a leading byte order mark first, because it
/// hides a fence on the first line.
///
/// ```
/// use strfence::markdown::{MarkdownSegment, markdown_segments};
///
/// let input = "1. Build:\n   ```sh\n   make\n   ```\nDone.\n";
/// for segment in markdown_segments(input) {
///     if let MarkdownSegment::Code(code) = segment {
///         assert_eq!(code.tag(), Some("sh"));
///         assert_eq!(code.raw_content(), "   make\n");
///         assert_eq!(code.to_string(), "make\n");
///     }
/// }
/// assert!(markdown_segments(input).map(|s| s.source()).eq([
///     "1. Build:\n",
///     "   ```sh\n   make\n   ```\n",
///     "Done.\n",
/// ]));
/// ```
#[must_use]
pub const fn markdown_segments(input: &str) -> MarkdownSegments<'_> {
    MarkdownSegments {
        input,
        start: 0,
        pos: 0,
        scanner: Scanner::new(),
        open: None,
    }
}

impl<'a> MarkdownSegments<'a> {
    /// Ends the current segment at `end`, with its content ending at `content_end`.
    fn finish(
        &mut self,
        open: Option<(Fence<'a>, usize)>,
        content_end: usize,
        end: usize,
    ) -> MarkdownSegment<'a> {
        let source = &self.input[self.start..end];
        self.start = end;
        match open {
            None => MarkdownSegment::Prose(source),
            Some((fence, content_start)) => MarkdownSegment::Code(CodeBlock {
                source,
                content: &self.input[content_start..content_end],
                info: fence.info,
                strip: Strip::new(fence.prefix),
                closed: content_end < end,
            }),
        }
    }
}

impl<'a> Iterator for MarkdownSegments<'a> {
    type Item = MarkdownSegment<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let bytes = self.input.as_bytes();
        while self.pos < bytes.len() && !self.scanner.lost {
            let line = self.pos;
            let (end, next) = line_end(bytes, line);
            self.pos = next;
            // Outside containers, only a line starting with a marker can end a fence.
            if self.open.is_some() && self.scanner.depth == 0 {
                let first = bytes[line..end].iter().find(|&&b| b != b' ');
                if !matches!(first, Some(b'`' | b'~')) {
                    continue;
                }
            }
            let kind = self.scanner.line(self.input, line, end);
            if kind == Kind::FenceClose {
                let open = self.open.take();
                return Some(self.finish(open, line, next));
            }
            let opens = kind == Kind::FenceOpen;
            // A line outside the fence's container ends the block before that line.
            let leaves = self.open.is_some() && self.scanner.fence.is_none();
            if opens || leaves || self.scanner.lost {
                let fence = self.scanner.fence;
                let previous = core::mem::replace(&mut self.open, fence.map(|f| (f, next)));
                if self.start < line {
                    return Some(self.finish(previous, line, line));
                }
            }
        }
        let rest = &self.input[self.start..];
        if rest.is_empty() {
            return None;
        }
        if self.scanner.lost {
            self.start = bytes.len();
            return Some(MarkdownSegment::Unscanned(rest));
        }
        let open = self.open.take();
        Some(self.finish(open, bytes.len(), bytes.len()))
    }
}

impl FusedIterator for MarkdownSegments<'_> {}

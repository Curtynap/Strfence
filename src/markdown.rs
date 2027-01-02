//! Zero-allocation Markdown previews and chunks that close their fenced code blocks.
//!
//! A byte or line clamp can stop inside a fenced code block, and the unclosed
//! fence then swallows whatever follows the preview. [`clamp_str_markdown`] and
//! its siblings track fences, pick a readable break, and close an open fence
//! within the byte budget. The result is a [`MarkdownPiece`]: a borrowed
//! [`MarkdownPiece::body`] plus the closing fence its `Display` output adds.
//!
//! [`chunk_str_markdown`] splits a whole document instead, for example into chat
//! messages. Each [`MarkdownChunk`] renders on its own like its part of the document: a
//! split code block is closed and reopened, a list keeps its levels, and a table repeats
//! its header. The rest of this page describes both, except where it says otherwise.
//!
//! Breaks are chosen in this order:
//!
//! 1. The last block boundary (a blank line, a heading, or the edge of a fenced
//!    block) that fills at least half of the budget.
//! 2. The last line end that fills at least half of the budget, skipping a heading
//!    whose text would be cut.
//! 3. Unicode whitespace, then a scalar boundary, within a paragraph that is too
//!    long to keep whole. A word is split only if nothing precedes the line, or if
//!    the line's own part fills at least half of the budget and the cut is not in a tag.
//! 4. The last line end, however short.
//!
//! Chunks differ in a few points. A table or code block that does not fit in the rest of
//! a chunk starts the next one if it fits whole there. The start of an item or other
//! block outside the current list item is preferred to any place inside that item. A long
//! code line is cut at whitespace too, and the rest stays in its block. When no earlier
//! line fits at all, any line can be cut, not only a paragraph. A word that would fit
//! whole in the next chunk, such as a link, is not split.
//!
//! The scanner follows the `CommonMark` rules for block structure: block quotes,
//! lists, paragraphs, indented code, fences and HTML blocks. Chunks also follow the
//! rules of GitHub Flavored Markdown for tables. A fence inside a list item or block
//! quote is closed with the indentation and `>` markers it needs. LF, CRLF and a bare CR
//! all end a line.
//!
//! A break never falls inside an HTML comment, or inside another HTML block that
//! only its end marker closes, such as `<pre>` or `<script>`. The text ends before it
//! instead. When nothing precedes it, a preview is empty and a chunk splits it.
//!
//! An inline `<!--` counts as an open comment until its paragraph ends, unless it is
//! escaped or in a code span that closes on the same line. An underlined heading is
//! recognized only when its underline fits. A `===` line always ends the paragraph
//! before it, even one made up only of link reference definitions.
//!
//! Inline code, emphasis, links and inline HTML tags are not repaired when a line
//! has to be cut, and a cut between two scalars can separate an accent or a combined
//! emoji. A link such as `[text][name]` needs its definition in the same preview or
//! chunk. A preview ends before the first line nested more than 32 containers
//! deep, and a chunk holds such a line on its own.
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

mod chunk;

pub use chunk::{
    MarkdownChunk, MarkdownChunkError, MarkdownChunks, chunk_str_markdown, chunk_utf8_markdown,
};

/// An open fence: its marker run and the text before the run on its own line.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Fence<'a> {
    prefix: &'a str,
    /// Byte length of `closing_prefix`.
    closing_prefix_len: usize,
    marker: u8,
    len: usize,
    /// Columns between the innermost container's content and the marker run.
    indent: usize,
    /// The info string, without trailing whitespace.
    info: &'a str,
}

impl<'a> Fence<'a> {
    fn new(prefix: &'a str, marker: u8, len: usize, indent: usize, info: &'a str) -> Self {
        Self {
            prefix,
            closing_prefix_len: closing_prefix(prefix).count(),
            marker,
            len,
            indent,
            info,
        }
    }

    /// Bytes in the line break, container prefix and marker run that close this fence.
    const fn closing_len(&self) -> usize {
        self.closing_prefix_len + self.len + 1
    }
}

/// Yields the prefix that continues the containers opened or continued by `prefix`.
///
/// List markers and tabs become spaces, so the closing line stays in the same item
/// instead of starting a new one. A `>` absorbs one following space, so one is added
/// when a list marker followed it directly.
fn closing_prefix(prefix: &str) -> impl Iterator<Item = u8> {
    let bytes = prefix.as_bytes();
    let mut column = 0;
    bytes.iter().enumerate().flat_map(move |(index, &byte)| {
        let width = if byte == b'\t' { 4 - column % 4 } else { 1 };
        column += width;
        let quote = byte == b'>';
        let spaces = if quote {
            usize::from(!matches!(
                bytes.get(index + 1),
                None | Some(b' ' | b'\t' | b'>')
            ))
        } else {
            width
        };
        quote
            .then_some(b'>')
            .into_iter()
            .chain(core::iter::repeat_n(b' ', spaces))
    })
}

/// A Markdown prefix and the closing fence needed to render it on its own.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct MarkdownPiece<'a> {
    body: &'a str,
    original_len: usize,
    open: Option<Fence<'a>>,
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
        match &self.open {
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
            let (prefix, run) = run.split_at_mut(fence.closing_prefix_len);
            for (dst, byte) in prefix.iter_mut().zip(closing_prefix(fence.prefix)) {
                *dst = byte;
            }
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
            for byte in closing_prefix(fence.prefix) {
                f.write_char(char::from(byte))?;
            }
            for _ in 0..fence.len {
                f.write_char(char::from(fence.marker))?;
            }
        }
        Ok(())
    }
}

/// Deepest nesting of block quotes and list items that the scanner follows.
const MAX_DEPTH: usize = 32;

/// A block quote, or a list item whose content starts `width` columns in.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Container {
    Quote,
    Item {
        width: u8,
        empty: bool,
        marker: ListMarker,
    },
}

/// A list marker: `number` in `digits` digits, if any, and then `symbol`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ListMarker {
    symbol: u8,
    digits: u8,
    number: u32,
}

/// What ends an open HTML block.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HtmlEnd {
    Blank,
    RawText,
    Marker(&'static [u8]),
}

impl HtmlEnd {
    fn is_in(self, line: &[u8]) -> bool {
        match self {
            Self::Blank => false,
            Self::RawText => RAW_TEXT_TAGS.iter().any(|tag| {
                line.windows(tag.len() + 3).any(|w| {
                    w.starts_with(b"</")
                        && w.ends_with(b">")
                        && w[2..=tag.len() + 1].eq_ignore_ascii_case(tag)
                })
            }),
            Self::Marker(marker) => line.windows(marker.len()).any(|w| w == marker),
        }
    }
}

/// The role a line plays in choosing a break.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Blank,
    Heading,
    SetextUnderline,
    FenceOpen,
    FenceClose,
    Html,
    IndentedCode,
    /// The delimiter row that turns the line before it into a table's header.
    TableRule,
    Other,
}

/// The table in an open paragraph. Headers and rows extend it as far as the scanner goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Table {
    /// The paragraph held a table that has ended.
    No,
    /// A delimiter row would make the last line a header. Its text starts here.
    Header(usize),
    /// The last line was a row of the table whose header starts here.
    Row(usize),
}

/// A position in one line, in bytes and in tab-expanded columns.
#[derive(Clone, Copy)]
struct Cursor<'a> {
    line: &'a [u8],
    pos: usize,
    column: usize,
    /// Columns of a partly consumed tab at `pos` that are still unread.
    tab: usize,
}

impl<'a> Cursor<'a> {
    const fn new(line: &'a [u8]) -> Self {
        Self {
            line,
            pos: 0,
            column: 0,
            tab: 0,
        }
    }

    /// Consumes one column of whitespace, or returns `false` if there is none.
    fn eat_column(&mut self) -> bool {
        match self.line.get(self.pos) {
            Some(b' ') => self.pos += 1,
            Some(b'\t') => {
                if self.tab == 0 {
                    self.tab = 4 - self.column % 4;
                }
                self.tab -= 1;
                if self.tab == 0 {
                    self.pos += 1;
                }
            }
            _ => return false,
        }
        self.column += 1;
        true
    }

    fn eat_columns(&mut self, count: usize) {
        for _ in 0..count {
            if !self.eat_column() {
                break;
            }
        }
    }

    /// Skips leading whitespace and returns its width in columns.
    fn skip_indent(&mut self) -> usize {
        let start = self.column;
        loop {
            self.column += match self.line.get(self.pos) {
                Some(b' ') => 1,
                Some(b'\t') if self.tab > 0 => self.tab,
                Some(b'\t') => 4 - self.column % 4,
                _ => return self.column - start,
            };
            self.tab = 0;
            self.pos += 1;
        }
    }

    /// Consumes `count` bytes that are one column wide each.
    const fn eat_bytes(&mut self, count: usize) {
        self.pos += count;
        self.column += count;
    }

    fn rest(&self) -> &'a [u8] {
        &self.line[self.pos..]
    }
}

/// Block structure at a line boundary.
#[derive(Clone, Copy)]
struct Scanner<'a> {
    stack: [Container; MAX_DEPTH],
    depth: usize,
    /// Whether a paragraph is open, which a lazy continuation line can extend.
    paragraph: bool,
    fence: Option<Fence<'a>>,
    html: Option<HtmlEnd>,
    /// Offset of an inline HTML comment left open by the current paragraph or heading.
    comment: Option<usize>,
    /// Whether the last line extended the paragraph before it.
    continues: bool,
    /// Valid while a paragraph is open.
    table: Table,
    /// Set for good once a line nests deeper than `MAX_DEPTH`.
    lost: bool,
}

/// Compares what the next lines depend on.
impl PartialEq for Scanner<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.stack[..self.depth] == other.stack[..other.depth]
            && self.paragraph == other.paragraph
            && (!self.paragraph || self.table == other.table)
            && self.fence == other.fence
            && self.html == other.html
            && self.comment == other.comment
            && self.lost == other.lost
    }
}

impl<'a> Scanner<'a> {
    const fn new() -> Self {
        Self {
            stack: [Container::Quote; MAX_DEPTH],
            depth: 0,
            paragraph: false,
            fence: None,
            html: None,
            comment: None,
            continues: false,
            table: Table::No,
            lost: false,
        }
    }

    /// Becomes a copy of `other`, without copying the unused part of the stack.
    fn copy_from(&mut self, other: &Self) {
        // Few lines have more containers, and a fixed number needs no call to copy.
        const USUAL: usize = 4;
        let depth = other.depth;
        self.stack[..USUAL].copy_from_slice(&other.stack[..USUAL]);
        if depth > USUAL {
            self.stack[USUAL..depth].copy_from_slice(&other.stack[USUAL..depth]);
        }
        self.depth = depth;
        self.paragraph = other.paragraph;
        self.fence = other.fence;
        self.html = other.html;
        self.comment = other.comment;
        self.continues = other.continues;
        self.table = other.table;
        self.lost = other.lost;
    }

    /// Returns where the header of the table that the last line belongs to starts.
    const fn table(&self) -> Option<usize> {
        match self.table {
            Table::Row(header) if self.paragraph => Some(header),
            _ => None,
        }
    }

    /// Returns whether text after the current line keeps its own meaning.
    fn can_break(&self) -> bool {
        !self.lost && self.comment.is_none() && matches!(self.html, None | Some(HtmlEnd::Blank))
    }

    /// Returns how many open containers the line continues, and moves past them.
    fn match_containers(&self, cursor: &mut Cursor<'_>) -> usize {
        for (index, container) in self.stack[..self.depth].iter().enumerate() {
            let mut ahead = *cursor;
            let indent = ahead.skip_indent();
            match *container {
                Container::Quote => {
                    if indent > 3 || ahead.rest().first() != Some(&b'>') {
                        return index;
                    }
                    ahead.eat_bytes(1);
                    ahead.eat_column();
                    *cursor = ahead;
                }
                Container::Item { width, empty, .. } => {
                    let blank = ahead.rest().is_empty();
                    // An item can start with only one blank line.
                    if blank && empty {
                        return index;
                    }
                    if indent >= usize::from(width) {
                        cursor.eat_columns(usize::from(width));
                    } else if blank {
                        *cursor = ahead;
                    } else {
                        return index;
                    }
                }
            }
        }
        self.depth
    }

    fn push(&mut self, container: Container) {
        self.fill_item();
        if let Some(slot) = self.stack.get_mut(self.depth) {
            *slot = container;
            self.depth += 1;
        } else {
            self.lost = true;
        }
    }

    /// Records that the innermost container, if it is a list item, has content.
    fn fill_item(&mut self) {
        if let Some(Container::Item { empty, .. }) = self.stack[..self.depth].last_mut() {
            *empty = false;
        }
    }

    /// Advances over `input[start..end]`, one line without its terminator.
    fn line(&mut self, input: &'a str, start: usize, end: usize) -> Kind {
        let mut cursor = Cursor::new(&input.as_bytes()[start..end]);
        let matched = self.match_containers(&mut cursor);
        self.line_content(input, start, end, cursor, matched)
    }

    /// Advances over a line whose first `matched` containers `cursor` has passed.
    fn line_content(
        &mut self,
        input: &'a str,
        start: usize,
        end: usize,
        mut cursor: Cursor<'a>,
        matched: usize,
    ) -> Kind {
        let line = cursor.line;
        let all_matched = matched == self.depth;
        self.continues = false;

        if all_matched {
            if let Some(kind) = self.continue_leaf(cursor, 0) {
                return kind;
            }
        } else {
            self.fence = None;
            self.html = None;
        }

        // Only a paragraph survives a line that misses some of its containers.
        let lazy = self.paragraph;
        let open_depth = self.depth;
        self.depth = matched;
        self.paragraph = lazy && all_matched;
        let mut opened = false;
        let mut text;
        let mut indent;
        let kind = loop {
            let mut ahead = cursor;
            indent = ahead.skip_indent();
            let rest = ahead.rest();
            text = ahead.pos;
            if rest.is_empty() {
                self.paragraph = false;
                self.comment = None;
                return Kind::Blank;
            }
            let may_continue = lazy && !opened;
            if indent > 3 {
                break if may_continue {
                    None
                } else {
                    Some(Kind::IndentedCode)
                };
            }
            if rest[0] == b'>' {
                ahead.eat_bytes(1);
                ahead.eat_column();
                self.push(Container::Quote);
            } else if let Some(kind) =
                self.open_leaf(&input[start..end], ahead.pos, indent, may_continue)
            {
                break Some(kind);
            } else if let Some((width, marker)) =
                eat_list_marker(&mut ahead, indent, self.paragraph)
            {
                let empty = is_blank(ahead.rest());
                self.push(Container::Item {
                    width,
                    empty,
                    marker,
                });
            } else {
                break None;
            }
            if self.lost {
                return Kind::Other;
            }
            cursor = ahead;
            self.paragraph = false;
            self.comment = None;
            opened = true;
        };

        self.fill_item();
        if let Some(kind) = kind {
            self.paragraph = false;
            self.comment = if kind == Kind::Heading {
                open_comment(line, cursor.pos, start, None)
            } else {
                None
            };
            return kind;
        }
        self.continues = lazy && !opened;
        if self.continues {
            self.depth = open_depth;
        } else {
            self.comment = None;
        }
        self.paragraph = true;
        self.comment = open_comment(line, cursor.pos, start, self.comment);
        // Rows cannot be indented like code, or lack the markers of their containers.
        let aligned = all_matched && indent <= 3;
        let row = &line[text..];
        let (table, kind) = match self.table {
            Table::Header(header)
                if self.continues && aligned && opens_table(&input.as_bytes()[header..], row) =>
            {
                (Table::Row(header), Kind::TableRule)
            }
            Table::Row(_) if self.continues && aligned && !needs_paragraph(row) => {
                (self.table, Kind::Other)
            }
            Table::Row(_) | Table::No if self.continues => (Table::No, Kind::Other),
            _ => (Table::Header(start + text), Kind::Other),
        };
        self.table = table;
        kind
    }

    /// Feeds a line to the open fence or HTML block, if there is one.
    ///
    /// `indent` columns of added text already precede the cursor.
    fn continue_leaf(&mut self, mut cursor: Cursor<'_>, indent: usize) -> Option<Kind> {
        if let Some(fence) = self.fence {
            let closes = indent + cursor.skip_indent() <= 3
                && fence_run(cursor.rest()).is_some_and(|(marker, len, info)| {
                    marker == fence.marker && len >= fence.len && is_blank(info)
                });
            if closes {
                self.fence = None;
                return Some(Kind::FenceClose);
            }
            return Some(if is_blank(cursor.rest()) {
                Kind::Blank
            } else {
                Kind::Other
            });
        }
        let end = self.html?;
        if end == HtmlEnd::Blank && is_blank(cursor.rest()) {
            self.html = None;
            return Some(Kind::Blank);
        }
        if end.is_in(cursor.rest()) {
            self.html = None;
        }
        Some(Kind::Html)
    }

    /// Opens a heading, fence, HTML block or thematic break at `line[offset..]`.
    fn open_leaf(
        &mut self,
        line: &'a str,
        offset: usize,
        indent: usize,
        may_continue: bool,
    ) -> Option<Kind> {
        let rest = &line.as_bytes()[offset..];
        if is_heading(rest) {
            return Some(Kind::Heading);
        }
        if let Some((marker, len, info)) = fence_run(rest) {
            // A backtick in the info string makes the line inline code, not a fence.
            if marker == b'~' || !info.contains(&b'`') {
                let info = line[offset + len..].trim_end();
                self.fence = Some(Fence::new(&line[..offset], marker, len, indent, info));
                return Some(Kind::FenceOpen);
            }
        }
        if let Some(end) = html_start(rest, may_continue) {
            self.html = Some(end).filter(|end| !end.is_in(rest));
            return Some(Kind::Html);
        }
        if self.paragraph && is_setext_underline(rest) {
            return Some(Kind::SetextUnderline);
        }
        is_thematic_break(rest).then_some(Kind::Other)
    }
}

/// Returns the offset of the first line terminator in `bytes`.
fn line_break(bytes: &[u8]) -> Option<usize> {
    find_any(bytes, *b"\n\r")
}

/// Returns the offset of the first of `targets` in `bytes`, looking at eight bytes at once.
#[inline]
fn find_any<const N: usize>(bytes: &[u8], targets: [u8; N]) -> Option<usize> {
    const ONES: u64 = u64::from_ne_bytes([1; 8]);
    let mut rest = bytes;
    while let Some((word, after)) = rest.split_first_chunk() {
        let word = u64::from_le_bytes(*word);
        // The lowest high bit that a target sets is in its first byte in `word`.
        let found = targets.iter().fold(0, |found, &target| {
            let zeros = word ^ (ONES * u64::from(target));
            found | zeros.wrapping_sub(ONES) & !zeros
        }) & (ONES << 7);
        if found != 0 {
            return Some(bytes.len() - rest.len() + found.trailing_zeros() as usize / 8);
        }
        rest = after;
    }
    let offset = rest.iter().position(|byte| targets.contains(byte))?;
    Some(bytes.len() - rest.len() + offset)
}

fn is_blank(line: &[u8]) -> bool {
    line.iter().all(|&b| b == b' ' || b == b'\t')
}

/// Splits a leading run of at least three fence markers from `line`.
fn fence_run(line: &[u8]) -> Option<(u8, usize, &[u8])> {
    let marker = *line.first()?;
    let len = line.iter().take_while(|&&b| b == marker).count();
    ((marker == b'`' || marker == b'~') && len >= 3).then(|| (marker, len, &line[len..]))
}

/// Returns whether `rule` is a delimiter row for the header at the start of `text`.
fn opens_table(text: &[u8], rule: &[u8]) -> bool {
    if !matches!(rule.first(), Some(b'|' | b':' | b'-')) {
        return false;
    }
    let is_rule = |cell: &[u8]| {
        let cell = cell.trim_ascii();
        let dashes = cell.strip_prefix(b":").unwrap_or(cell);
        let dashes = dashes.strip_suffix(b":").unwrap_or(dashes);
        !dashes.is_empty() && dashes.iter().all(|&b| b == b'-')
    };
    let rule = rule.trim_ascii();
    let cells = rule.strip_prefix(b"|").unwrap_or(rule);
    let cells = cells.strip_suffix(b"|").unwrap_or(cells);
    if cells.len() == rule.len() && !cells.contains(&b'|')
        || !cells.split(|&b| b == b'|').all(is_rule)
    {
        return false;
    }
    let header = text[..line_break(text).unwrap_or(text.len())].trim_ascii();
    let pipes = |row: &[u8]| {
        let escaped = |at: usize| at > 0 && row[at - 1] == b'\\';
        let pipe = |at: &usize| row[*at] == b'|' && !escaped(*at);
        (0..row.len()).filter(pipe).count()
    };
    let inner = header.strip_prefix(b"|").unwrap_or(header);
    let closed = inner.ends_with(b"|") && !inner.ends_with(b"\\|");
    header.contains(&b'|')
        && pipes(inner) + usize::from(!closed) == cells.split(|&b| b == b'|').count()
}

/// Returns whether `line` starts a list or an HTML block on its own, but not in a paragraph.
fn needs_paragraph(line: &[u8]) -> bool {
    match line.first() {
        Some(b'<') => html_start(line, false).is_some(),
        Some(b'0'..=b'9' | b'+' | b'-' | b'*') => {
            eat_list_marker(&mut Cursor::new(line), 0, false).is_some()
        }
        _ => false,
    }
}

fn is_heading(line: &[u8]) -> bool {
    let level = line.iter().take_while(|&&b| b == b'#').count();
    (1..=6).contains(&level) && matches!(line.get(level), None | Some(b' ' | b'\t'))
}

fn is_setext_underline(line: &[u8]) -> bool {
    let run = line.iter().take_while(|&&b| b == line[0]).count();
    matches!(line[0], b'=' | b'-') && is_blank(&line[run..])
}

fn is_thematic_break(line: &[u8]) -> bool {
    let marker = line[0];
    matches!(marker, b'*' | b'-' | b'_')
        && line.iter().all(|&b| b == marker || b == b' ' || b == b'\t')
        && line.iter().filter(|&&b| b == marker).nth(2).is_some()
}

/// Consumes a list marker and its padding, and returns the item's content width.
fn eat_list_marker(
    cursor: &mut Cursor<'_>,
    indent: usize,
    in_paragraph: bool,
) -> Option<(u8, ListMarker)> {
    let rest = cursor.rest();
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    let len = match rest.get(digits)? {
        b'-' | b'+' | b'*' if digits == 0 => 1,
        b'.' | b')' if (1..=9).contains(&digits) => digits + 1,
        _ => return None,
    };
    let content = &rest[len..];
    let blank = is_blank(content);
    if !blank && !matches!(content[0], b' ' | b'\t') {
        return None;
    }
    // Only a non-empty item numbered 1 can interrupt a paragraph.
    let starts_at_one = digits == 0
        || rest[..digits].iter().rev().skip(1).all(|&b| b == b'0') && rest[digits - 1] == b'1';
    if in_paragraph && (blank || !starts_at_one) {
        return None;
    }
    cursor.eat_bytes(len);
    let mut ahead = *cursor;
    let mut padding = ahead.skip_indent();
    if blank || padding > 4 {
        padding = 1;
    }
    cursor.eat_columns(padding);
    let marker = ListMarker {
        symbol: rest[digits],
        digits: u8::try_from(digits).ok()?,
        number: rest[..digits]
            .iter()
            .fold(0, |number, digit| number * 10 + u32::from(digit - b'0')),
    };
    Some((u8::try_from(indent + len + padding).ok()?, marker))
}

/// Returns the offset of an HTML comment that `line[from..]` leaves open.
///
/// Skips backslash escapes and code spans that close on the same line.
fn open_comment(line: &[u8], from: usize, base: usize, open: Option<usize>) -> Option<usize> {
    if open.is_none() && find_any(&line[from..], *b"<").is_none() {
        return None;
    }
    let mut open = open;
    let mut at = from;
    // Lengths of backtick runs already known to have no match later in the line.
    let mut unmatched: u64 = 0;
    while let Some(&byte) = line.get(at) {
        if open.is_some() {
            let Some(end) = line[at..].windows(3).position(|w| w == b"-->") else {
                return open;
            };
            at += end + 3;
            open = None;
        } else if byte == b'\\' {
            at += 2;
        } else if byte == b'`' {
            let len = run_len(&line[at..]);
            at += len;
            let bit = 1 << len.min(63);
            if unmatched & bit == 0 {
                match closing_backticks(&line[at..], len) {
                    Some(end) => at += end,
                    None => unmatched |= bit,
                }
            }
        } else if line[at..].starts_with(b"<!--") {
            open = Some(base + at);
            // `<!-->` and `<!--->` are complete comments.
            at += 2;
        } else {
            at += 1;
        }
    }
    open
}

/// Length of the run of one repeated byte that starts `line`.
fn run_len(line: &[u8]) -> usize {
    line.iter().take_while(|&&b| b == line[0]).count()
}

/// Returns the end of the first run of exactly `len` backticks in `line`.
fn closing_backticks(line: &[u8], len: usize) -> Option<usize> {
    let mut at = 0;
    loop {
        at += line[at..].iter().position(|&b| b == b'`')?;
        let run = run_len(&line[at..]);
        at += run;
        if run == len {
            return Some(at);
        }
    }
}

const RAW_TEXT_TAGS: [&[u8]; 4] = [b"pre", b"script", b"style", b"textarea"];

#[rustfmt::skip]
const BLOCK_TAGS: [&[u8]; 62] = [
    b"address", b"article", b"aside", b"base", b"basefont", b"blockquote", b"body", b"caption",
    b"center", b"col", b"colgroup", b"dd", b"details", b"dialog", b"dir", b"div", b"dl", b"dt",
    b"fieldset", b"figcaption", b"figure", b"footer", b"form", b"frame", b"frameset", b"h1",
    b"h2", b"h3", b"h4", b"h5", b"h6", b"head", b"header", b"hr", b"html", b"iframe", b"legend",
    b"li", b"link", b"main", b"menu", b"menuitem", b"nav", b"noframes", b"ol", b"optgroup",
    b"option", b"p", b"param", b"search", b"section", b"summary", b"table", b"tbody", b"td",
    b"tfoot", b"th", b"thead", b"title", b"tr", b"track", b"ul",
];

/// Returns what ends the HTML block that starts at `line`, if one does.
fn html_start(line: &[u8], in_paragraph: bool) -> Option<HtmlEnd> {
    let rest = line.strip_prefix(b"<")?;
    if rest.starts_with(b"!--") {
        return Some(HtmlEnd::Marker(b"-->"));
    }
    if rest.starts_with(b"?") {
        return Some(HtmlEnd::Marker(b"?>"));
    }
    if rest.starts_with(b"![CDATA[") {
        return Some(HtmlEnd::Marker(b"]]>"));
    }
    if matches!(rest, [b'!', letter, ..] if letter.is_ascii_alphabetic()) {
        return Some(HtmlEnd::Marker(b">"));
    }
    let (closing, rest) = match rest.strip_prefix(b"/") {
        Some(rest) => (true, rest),
        None => (false, rest),
    };
    let len = rest
        .iter()
        .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'-')
        .count();
    let (name, after) = rest.split_at(len);
    let is_one_of = |tags: &[&[u8]]| tags.iter().any(|tag| name.eq_ignore_ascii_case(tag));
    let ends_name = matches!(after.first(), None | Some(b' ' | b'\t' | b'>'));
    if !closing && ends_name && is_one_of(&RAW_TEXT_TAGS) {
        return Some(HtmlEnd::RawText);
    }
    if (ends_name || after.starts_with(b"/>")) && is_one_of(&BLOCK_TAGS) {
        return Some(HtmlEnd::Blank);
    }
    let whole_tag = name.first().is_some_and(u8::is_ascii_alphabetic)
        && skip_tag_end(after, closing).is_some_and(is_blank);
    (!in_paragraph && whole_tag).then_some(HtmlEnd::Blank)
}

/// Skips attributes, when allowed, and the `>` that completes a tag.
fn skip_tag_end(mut rest: &[u8], closing: bool) -> Option<&[u8]> {
    let skip = |line: &[u8], keep: fn(u8) -> bool| line.iter().take_while(|&&b| keep(b)).count();
    let space = |b| b == b' ' || b == b'\t';
    loop {
        let spaces = skip(rest, space);
        rest = &rest[spaces..];
        if let Some(after) = rest.strip_prefix(b">") {
            return Some(after);
        }
        if closing {
            return None;
        }
        if let Some(after) = rest.strip_prefix(b"/>") {
            return Some(after);
        }
        let first = *rest.first()?;
        if spaces == 0 || !(first.is_ascii_alphabetic() || first == b'_' || first == b':') {
            return None;
        }
        rest = &rest[skip(rest, |b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))..];
        let value = &rest[skip(rest, space)..];
        let Some(value) = value.strip_prefix(b"=") else {
            continue;
        };
        let value = &value[skip(value, space)..];
        rest = match *value.first()? {
            quote @ (b'"' | b'\'') => {
                let end = value[1..].iter().position(|&b| b == quote)?;
                &value[end + 2..]
            }
            _ => match skip(value, |b| !b" \t\"'=<>`".contains(&b)) {
                0 => return None,
                len => &value[len..],
            },
        };
    }
}

/// Cuts within the line starting at `start`, which cannot be kept whole.
///
/// With `has_earlier`, a shorter piece can end at an earlier line instead. Then only
/// paragraph text is cut, and mid-word only outside a tag and if its own part fills
/// half the budget.
fn cut_in_line<'a>(
    input: &'a str,
    start: usize,
    max_bytes: usize,
    before: &Scanner<'a>,
    has_earlier: bool,
) -> Option<(usize, Option<Fence<'a>>)> {
    let closing = before.fence.as_ref().map_or(0, Fence::closing_len);
    let mut limit = floor_char_boundary(input, max_bytes.checked_sub(closing)?);
    if limit <= start {
        return None;
    }
    // The line may end inside max_bytes but leave no room for the closing fence.
    if let Some(end) = line_break(&input.as_bytes()[start..limit]) {
        limit = start + end;
    }
    let scan = |end: usize| {
        let mut after = *before;
        let kind = after.line(input, start, end);
        (kind, after)
    };
    // Part of a fence's marker run would be left behind as stray text.
    let run = input.as_bytes()[limit..]
        .iter()
        .take(before.fence.as_ref().map_or(3, |fence| fence.len))
        .take_while(|&&b| b == b'`' || b == b'~')
        .count();
    if matches!(scan(limit + run).0, Kind::FenceOpen | Kind::FenceClose) {
        return None;
    }
    // So would part of a comment opener.
    if before.fence.is_none() {
        for split in 1..4 {
            if limit >= start + split && input.as_bytes()[limit - split..].starts_with(b"<!--") {
                limit -= split;
            }
        }
    }
    if let Some(comment) = scan(limit).1.comment {
        limit = comment;
        if limit <= start {
            return None;
        }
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
    let splits_tag = line.rfind('<') > line.rfind('>');
    // A shortened line can open or close a block that the full line did not.
    [word.len(), line.len()].into_iter().find_map(|len| {
        let (kind, after) = scan(start + len);
        let keeps_meaning = !matches!(kind, Kind::Blank | Kind::FenceOpen | Kind::FenceClose);
        // Cutting `-->` to `-` would end the paragraph and show its open comment.
        let hides_comment = before.comment.is_none() || after.paragraph;
        let worthwhile = !has_earlier
            || after.paragraph
                && (len == word.len() || !splits_tag && len >= max_bytes.div_ceil(2));
        (len > 0 && worthwhile && keeps_meaning && hides_comment && after.can_break())
            .then_some((start + len, after.fence))
    })
}

/// Finds the cut for an input longer than `max_bytes`, and the fence open there.
fn find_cut(input: &str, max_bytes: usize) -> (usize, Option<Fence<'_>>) {
    let bytes = input.as_bytes();
    // A terminator sitting exactly at the cap still ends a line that fits.
    let window = &bytes[..max_bytes.saturating_add(1).min(bytes.len())];
    let mut scanner = Scanner::new();
    let mut start = 0;
    let mut last_line = None;
    let mut last_block = None;
    // The last line end before the current paragraph, in case it is a heading.
    let mut before_paragraph = None;
    // A skipped heading, which is usable after all if no text follows it.
    let mut skipped_heading = None;
    // The line to cut when an inline comment makes every later break unusable.
    let mut before_comment = None;
    let mut previous_end = 0;

    while let Some(offset) = line_break(&window[start..]) {
        let end = start + offset;
        let before = scanner;
        let kind = scanner.line(input, start, end);

        if before.comment.is_some() && !scanner.continues {
            // The paragraph ended first, so its `<!--` was plain text.
            last_line = Some((previous_end, None));
        }
        if scanner.lost {
            break;
        }
        if scanner.paragraph && !scanner.continues {
            before_paragraph = last_line;
        }
        let underline = kind == Kind::SetextUnderline;
        if underline {
            last_line = before_paragraph;
        }
        let heading = kind == Kind::Heading || underline;
        if heading {
            // A whole heading ends here, so its unclosed comment is plain text.
            scanner.comment = None;
            last_line = skipped_heading.or(last_line);
        }
        if kind != Kind::Blank {
            skipped_heading = None;
        }

        let opens = kind == Kind::FenceOpen;
        if before.fence.is_none() && (kind == Kind::Blank || opens || heading) {
            last_block = last_line;
        }
        if scanner.comment.is_some() && before.comment.is_none() {
            before_comment = Some((start, before));
        }
        if !(kind == Kind::Blank || opens) && scanner.can_break() {
            let cost = scanner.fence.as_ref().map_or(0, Fence::closing_len);
            let fits = end.saturating_add(cost) <= max_bytes;
            let candidate = Some((end, scanner.fence));
            if fits && heading && last_line.is_some() {
                // A heading alone announces text that was cut.
                skipped_heading = candidate;
            } else if fits {
                last_line = candidate;
                if kind == Kind::FenceClose {
                    last_block = last_line;
                }
            } else if last_line.is_none() {
                scanner = before;
                break;
            }
        }

        previous_end = end;
        start = end + 1;
        if bytes[end] == b'\r' && bytes.get(start) == Some(&b'\n') {
            start += 1;
        }
        if start > window.len() {
            break;
        }
    }

    let fills_half = |&(end, _): &(usize, _)| end >= max_bytes.div_ceil(2);
    let earlier = last_line.map_or(0, |(end, _)| end);
    last_block
        .filter(fills_half)
        .or(last_line.filter(fills_half))
        .or_else(|| {
            [Some((start, scanner)), before_comment]
                .into_iter()
                .flatten()
                .filter(|&(start, _)| start >= earlier)
                .find_map(|(start, before)| {
                    cut_in_line(input, start, max_bytes, &before, last_line.is_some())
                })
        })
        .or(last_line)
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

//! Lossless Markdown chunks that close and reopen split code blocks.

use core::convert::Infallible;
use core::fmt;
use core::iter::FusedIterator;
use core::str::Utf8Error;

use super::{
    Container, Cursor, Fence, Kind, ListMarker, MAX_DEPTH, Scanner, closing_prefix, find_any,
    is_blank, line_break, needs_paragraph, run_len,
};
use crate::floor_char_boundary;

/// Longest UTF-8 encoding of one scalar.
const MAX_SCALAR: usize = 4;

/// Why the whole input cannot be split into bounded Markdown chunks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkdownChunkError {
    /// Even an empty input requires a positive chunk limit.
    ZeroLimit,
    /// The byte slice is malformed or ends in an incomplete sequence.
    InvalidUtf8(Utf8Error),
    /// A scalar, or a code block that may have to be split, needs a larger limit.
    LimitTooSmall {
        /// Byte offset of the scalar, or of the line that opens the code block.
        offset: usize,
        /// Smallest limit that works for it.
        required: usize,
        /// Requested maximum chunk size in bytes.
        limit: usize,
    },
}

impl fmt::Display for MarkdownChunkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroLimit => f.write_str("chunk size must be at least one byte"),
            Self::InvalidUtf8(err) => err.fmt(f),
            Self::LimitTooSmall {
                offset,
                required,
                limit,
            } => write!(
                f,
                "text at byte offset {offset} needs {required} bytes, exceeding the {limit}-byte chunk limit"
            ),
        }
    }
}

impl core::error::Error for MarkdownChunkError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::InvalidUtf8(err) => Some(err),
            _ => None,
        }
    }
}

/// What a chunk adds before its body.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Lead<'a> {
    stack: [Container; MAX_DEPTH],
    depth: usize,
    /// Bit set of the containers, all list items, whose marker ends its line.
    ends_line: u32,
    /// Whether the body's blank first line ends the marker's line.
    joins_body: bool,
    reopened: Option<Reopened<'a>>,
    table: Option<TableHead<'a>>,
}

/// The opening line of a split code block.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Reopened<'a> {
    fence: Fence<'a>,
    info: &'a str,
    /// Whether the body starts in the middle of a code line.
    mid_line: bool,
}

/// The first two rows of a split table, without what precedes them on their lines.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct TableHead<'a> {
    header: &'a str,
    rule: &'a str,
}

impl<'a> Lead<'a> {
    /// Adds only the `>` markers of `count` block quotes.
    const fn quotes(count: usize) -> Self {
        Self {
            stack: [Container::Quote; MAX_DEPTH],
            depth: count,
            ends_line: 0,
            joins_body: false,
            reopened: None,
            table: None,
        }
    }

    /// Repeats `containers` so that text at its own column stays in them, in a form that
    /// `fits`, if there is one. `own_line` ends the line after the last marker.
    ///
    /// Up to `spare` columns can be dropped, which indents the body further instead.
    fn containers(
        containers: &[Container],
        own_line: bool,
        spare: usize,
        fits: impl Fn(&Self) -> bool,
    ) -> Option<Self> {
        // A parent made wider can lose its later items, so the shorter form comes second.
        [false, true]
            .into_iter()
            .filter_map(|widens| Self::form(containers, own_line, spare, widens))
            .find(fits)
    }

    /// Only with `widens` can a marker that ends its line move right after its parent's.
    fn form(containers: &[Container], own_line: bool, spare: usize, widens: bool) -> Option<Self> {
        let mut ends_line = 0;
        if own_line {
            ends_line = 1 << containers.len().checked_sub(1)?;
        }
        loop {
            match Self::layout(containers, ends_line, spare, widens) {
                Ok(lead) => return Some(lead),
                // Start a new line after the container before the one that did not fit.
                Err(index) if index > 0 && ends_line >> (index - 1) & 1 == 0 => {
                    ends_line |= 1 << (index - 1);
                }
                Err(_) => return None,
            }
        }
    }

    /// Lays out `containers` with the given line ends, or returns the index of one whose
    /// marker would be indented too far.
    ///
    /// Spaces that indented a nested marker now follow its parent's marker, which
    /// widens the parent and narrows the nested item by the same amount.
    fn layout(
        containers: &[Container],
        ends_line: u32,
        spare: usize,
        widens: bool,
    ) -> Result<Self, usize> {
        let mut spare = spare;
        let mut lead = Self::quotes(containers.len());
        lead.ends_line = ends_line;
        for (index, container) in containers.iter().enumerate() {
            let (parents, rest) = lead.stack.split_at_mut(index);
            rest[0] = *container;
            let Container::Item { width, marker, .. } = &mut rest[0] else {
                continue;
            };
            let own_line = ends_line >> index & 1 == 1;
            let indent = marker_spaces(*width, *marker);
            let indent = indent - if own_line { 1 } else { indent.min(4) };
            let starts_line = index == 0 || ends_line >> (index - 1) & 1 == 1;
            let (room, parent) = match parents.last_mut() {
                Some(Container::Item { width, marker, .. }) if !starts_line => (
                    4_usize.saturating_sub(marker_spaces(*width, *marker)),
                    Some(width),
                ),
                _ => (3, None),
            };
            if own_line && indent > 0 && parent.is_some() && !widens {
                return Err(index);
            }
            let excess = indent.saturating_sub(room);
            spare = spare.checked_sub(excess).ok_or(index)?;
            // Both fit, since an item is never wider than its own `u8`.
            if let Some(parent) = parent {
                *parent += u8::try_from(indent - excess).unwrap_or(0);
                *width -= u8::try_from(indent).unwrap_or(0);
            } else {
                *width -= u8::try_from(excess).unwrap_or(0);
            }
            // `- - -` on its own would be a thematic break, but `- - +` is not.
            if own_line && index >= 2 && matches!(marker.symbol, b'-' | b'*') {
                marker.symbol = b'+';
            }
        }
        Ok(lead)
    }

    /// Reopens the fence of `state` in its containers, in at most `room` bytes if it can.
    ///
    /// The fence normally follows the list marker. That would lose its own indentation,
    /// and shift the code, so such a fence goes below the marker if that fits.
    fn reopen(state: &Scanner<'a>, mid_line: bool, room: usize) -> Option<Self> {
        let fence = state.fence?;
        let containers = &state.stack[..state.depth];
        let spare = 3_usize.saturating_sub(fence.indent);
        let reopened = Some(Reopened {
            fence,
            info: fence.info,
            mid_line,
        });
        let one_line = |spare| {
            let lead = Self::form(containers, false, spare, true)?;
            Some(Self { reopened, ..lead })
        };
        let in_item = matches!(containers.last(), Some(Container::Item { .. }));
        if !in_item || fence.indent == 0 {
            if let Some(lead) = one_line(0) {
                return Some(lead);
            }
        }
        let below = || {
            Self::containers(containers, true, spare, |lead| {
                let lead = Self { reopened, ..*lead };
                lead.without_info().len() <= room
            })
        };
        in_item
            .then(below)
            .flatten()
            .map(|lead| Self { reopened, ..lead })
            .or_else(|| one_line(spare))
    }

    /// Passes the text to `put` in order, as short pieces.
    fn emit<E>(&self, mut put: impl FnMut(&str) -> Result<(), E>) -> Result<(), E> {
        let stack = &self.stack[..self.depth];
        for (index, container) in stack.iter().enumerate() {
            if index > 0 && self.ends_line >> (index - 1) & 1 == 1 {
                emit_parents(&stack[..index], &mut put)?;
            }
            match *container {
                Container::Quote => put("> ")?,
                Container::Item { width, marker, .. } => {
                    let spaces = marker_spaces(width, marker);
                    // At most four spaces can follow a marker; the rest indents it.
                    // A marker that ends its line counts as followed by one space.
                    let own_line = self.ends_line >> index & 1 == 1;
                    let padding = if own_line { 1 } else { spaces.min(4) };
                    emit_spaces(spaces - padding, &mut put)?;
                    emit_marker(marker, &mut put)?;
                    if !own_line {
                        emit_spaces(padding, &mut put)?;
                    } else if index + 1 < self.depth || !self.joins_body {
                        put("\n")?;
                    }
                }
            }
        }
        if let Some(table) = &self.table {
            put(table.header)?;
            put("\n")?;
            emit_parents(stack, &mut put)?;
            put(table.rule)?;
            put("\n")?;
        }
        let Some(reopened) = &self.reopened else {
            return Ok(());
        };
        // After a list marker, more spaces would widen the item instead.
        if self.depth > 0 && self.ends_line >> (self.depth - 1) & 1 == 1 {
            emit_prefix(&reopened.fence, &mut put)?;
        } else if !matches!(stack.last(), Some(Container::Item { .. })) {
            emit_spaces(reopened.fence.indent, &mut put)?;
        }
        emit_run(&reopened.fence, &mut put)?;
        put(reopened.info)?;
        put("\n")?;
        if reopened.mid_line {
            emit_prefix(&reopened.fence, &mut put)?;
            // A bare `>` would absorb the first space of the body.
            if reopened.fence.prefix.ends_with('>') {
                put(" ")?;
            }
        }
        Ok(())
    }

    fn without_info(&self) -> Self {
        let mut lead = *self;
        if let Some(reopened) = &mut lead.reopened {
            reopened.info = "";
        }
        lead
    }

    /// Columns on the last line, where the body starts.
    fn column(&self) -> usize {
        let mut column = 0;
        let Ok(()) = self.emit(|text| {
            column = if text == "\n" { 0 } else { column + text.len() };
            Ok::<(), Infallible>(())
        });
        column
    }

    fn len(&self) -> usize {
        let mut len = 0;
        let Ok(()) = self.emit(|text| {
            len += text.len();
            Ok::<(), Infallible>(())
        });
        len
    }
}

/// Columns that the open list items indent their content by.
fn columns(state: &Scanner<'_>) -> usize {
    let width = |container: &Container| match *container {
        Container::Quote => 0,
        Container::Item { width, .. } => usize::from(width),
    };
    state.stack[..state.depth].iter().map(width).sum()
}

/// Spaces around a list marker whose item content starts `width` columns in.
fn marker_spaces(width: u8, marker: ListMarker) -> usize {
    usize::from(width - marker.digits - 1)
}

/// Emits what a further line needs to stay in `containers`.
fn emit_parents<E>(
    containers: &[Container],
    put: &mut impl FnMut(&str) -> Result<(), E>,
) -> Result<(), E> {
    containers
        .iter()
        .try_for_each(|container| match *container {
            Container::Quote => put("> "),
            Container::Item { width, .. } => emit_spaces(width.into(), put),
        })
}

fn emit_marker<E>(
    marker: ListMarker,
    put: &mut impl FnMut(&str) -> Result<(), E>,
) -> Result<(), E> {
    for place in (0..u32::from(marker.digits)).rev() {
        let digit = (marker.number / 10_u32.pow(place) % 10) as usize;
        put(&"0123456789"[digit..=digit])?;
    }
    put(match marker.symbol {
        b'-' => "-",
        b'+' => "+",
        b'*' => "*",
        b'.' => ".",
        _ => ")",
    })
}

fn emit_spaces<E>(count: usize, put: &mut impl FnMut(&str) -> Result<(), E>) -> Result<(), E> {
    (0..count).try_for_each(|_| put(" "))
}

fn emit_run<E>(fence: &Fence<'_>, put: &mut impl FnMut(&str) -> Result<(), E>) -> Result<(), E> {
    let marker = if fence.marker == b'`' { "`" } else { "~" };
    (0..fence.len).try_for_each(|_| put(marker))
}

/// Emits what a further line needs to stay in the containers of `fence`.
fn emit_prefix<E>(fence: &Fence<'_>, put: &mut impl FnMut(&str) -> Result<(), E>) -> Result<(), E> {
    closing_prefix(fence.prefix).try_for_each(|byte| put(if byte == b'>' { ">" } else { " " }))
}

/// One piece of a split Markdown document.
///
/// [`MarkdownChunk::body`] is an exact slice of the input. The `Display` output
/// also has what the slice needs to stand on its own: the list markers, table header or
/// opening fence of a block that started earlier, and the closing fence of one that
/// continues.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct MarkdownChunk<'a> {
    body: &'a str,
    offset: usize,
    lead: Lead<'a>,
    lead_len: usize,
    close: Option<Fence<'a>>,
}

impl fmt::Debug for MarkdownChunk<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MarkdownChunk")
            .field("offset", &self.offset)
            .field("body_bytes", &self.body.len())
            .field("rendered_len", &self.rendered_len())
            .field("reopens_fence", &self.reopens_fence())
            .field("closes_fence", &self.closes_fence())
            .finish_non_exhaustive()
    }
}

impl<'a> MarkdownChunk<'a> {
    /// Returns the slice of the input in this chunk, borrowed verbatim.
    #[must_use]
    pub const fn body(&self) -> &'a str {
        self.body
    }

    /// Returns the byte offset of the body in the input.
    #[must_use]
    pub const fn offset(&self) -> usize {
        self.offset
    }

    /// Returns whether the rendered output reopens a code block before the body.
    #[must_use]
    pub const fn reopens_fence(&self) -> bool {
        self.lead.reopened.is_some()
    }

    /// Returns whether the rendered output adds a closing fence after the body.
    #[must_use]
    pub const fn closes_fence(&self) -> bool {
        self.close.is_some()
    }

    /// Returns the byte length of the `Display` output, added text included.
    #[must_use]
    pub fn rendered_len(&self) -> usize {
        self.lead_len + self.body.len() + closing_cost(self.close.as_ref(), self.body)
    }

    /// Writes the rendered chunk to the start of `dst` and returns its length.
    ///
    /// Returns `None` and leaves `dst` unchanged when it is shorter than
    /// [`MarkdownChunk::rendered_len`].
    #[must_use]
    pub fn write_into(&self, dst: &mut [u8]) -> Option<usize> {
        let dst = dst.get_mut(..self.rendered_len())?;
        let mut at = 0;
        let Ok(()) = self.emit(|text| {
            dst[at..at + text.len()].copy_from_slice(text.as_bytes());
            at += text.len();
            Ok::<(), Infallible>(())
        });
        Some(at)
    }

    fn emit<E>(&self, mut put: impl FnMut(&str) -> Result<(), E>) -> Result<(), E> {
        self.lead.emit(&mut put)?;
        put(self.body)?;
        if let Some(fence) = &self.close {
            if !ends_line(self.body) {
                put("\n")?;
            }
            emit_prefix(fence, &mut put)?;
            emit_run(fence, &mut put)?;
        }
        Ok(())
    }
}

impl fmt::Display for MarkdownChunk<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.emit(|text| f.write_str(text))
    }
}

fn ends_line(text: &str) -> bool {
    text.ends_with(['\n', '\r'])
}

/// Bytes needed to close `fence` after `body`.
fn closing_cost(fence: Option<&Fence<'_>>, body: &str) -> usize {
    fence.map_or(0, |fence| {
        fence.closing_len() - usize::from(ends_line(body))
    })
}

/// Returns the end of the line terminator at `end`, which is `end` at the end of input.
fn after_terminator(bytes: &[u8], end: usize) -> usize {
    match bytes.get(end..) {
        Some([b'\r', b'\n', ..]) => end + 2,
        Some([_, ..]) => end + 1,
        _ => end,
    }
}

/// Markdown chunks of a document, in order. See [`chunk_str_markdown`].
#[derive(Clone)]
pub struct MarkdownChunks<'a> {
    input: &'a str,
    /// End of the last text. A chunk after it would show nothing.
    text_end: usize,
    limit: usize,
    pos: usize,
    /// Start of the source line that contains `pos`.
    line_start: usize,
    /// Source structure before `line_start`.
    source: Scanner<'a>,
    /// The end of the line that contains `pos` and the source structure after it, when
    /// `pos` is inside that line.
    partial: Option<(usize, Scanner<'a>)>,
    /// Whether the last chunk filled less than half of the limit.
    short: bool,
}

/// Where a chunk ends.
struct End<'a> {
    at: usize,
    fence: Option<Fence<'a>>,
    /// Start of the line that contains `at`, and the rendered structure before it.
    line_start: usize,
    before: Scanner<'a>,
}

impl<'a> End<'a> {
    fn of_line(at: usize, after: &Scanner<'a>) -> Self {
        Self {
            at,
            fence: after.fence,
            line_start: at,
            before: *after,
        }
    }
}

impl fmt::Debug for MarkdownChunks<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MarkdownChunks")
            .field("remaining_bytes", &(self.input.len() - self.pos))
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

/// Positions where the current chunk could end, latest of each kind.
#[derive(Clone, Copy, Default)]
struct Breaks {
    /// Before a block that follows a blank line, a heading or a code block.
    block: Option<usize>,
    /// Before any other block, such as the next item of a list without blank lines.
    start: Option<usize>,
    /// Like `block`, but inside a list item, whose marker has to be repeated.
    nested: Option<usize>,
    line: Option<usize>,
    /// The last of these before the latest table or code block.
    whole: Option<usize>,
    /// Between two headings, which separates a section from its subsection.
    heading: Option<usize>,
    /// Inside an HTML comment or block that only its end marker closes.
    html: Option<usize>,
    /// Fits, but strands a heading or opening fence, or falls inside HTML.
    weak: Option<usize>,
}

impl Breaks {
    /// Adds the break between two lines, given the structure around the second one.
    fn add(
        &mut self,
        line: &Line<'_>,
        input: &str,
        after: &Scanner<'_>,
        kind: Kind,
        previous: Option<(Kind, bool)>,
    ) {
        let at = line.start;
        let before = &line.before;
        self.weak = Some(at);
        // If the paragraph ended, its open comment was plain text.
        let literal_comment = before.html.is_none() && !before.lost && !after.continues;
        let strands = matches!(
            previous,
            None | Some((Kind::FenceOpen | Kind::Heading, _) | (Kind::TableRule, false))
        );
        if matches!((previous, kind), (Some((Kind::Heading, _)), Kind::Heading)) {
            self.heading = Some(at);
        }
        let detaches = matches!(
            kind,
            Kind::FenceClose | Kind::SetextUnderline | Kind::TableRule
        );
        if !(before.can_break() || literal_comment) {
            self.html = Some(at);
            return;
        }
        let poor = strands || detaches;
        if !poor {
            self.line = Some(at);
        }
        if matches!(kind, Kind::FenceOpen | Kind::TableRule) {
            self.whole = self.line;
        }
        if poor || kind == Kind::Blank || before.fence.is_some() {
            return;
        }
        let in_item = in_list(before) && {
            let mut cursor = Cursor::new(&input.as_bytes()[at..]);
            let matched = before.match_containers(&mut cursor);
            last_item(&before.stack[..matched]).is_some()
        };
        let starts_block = matches!(
            (previous, kind),
            (Some((Kind::FenceClose, _) | (_, true)), _) | (_, Kind::Heading | Kind::FenceOpen)
        );
        if starts_block && in_item {
            self.nested = self.line;
        } else if starts_block {
            self.block = self.line;
        } else if !in_item && !after.continues && before.html.is_none() {
            self.start = self.line;
        }
    }

    /// Forgets the breaks since `earlier`, other than the poor ones.
    fn undo_to(&mut self, earlier: &Self) {
        self.block = earlier.block;
        self.start = earlier.start;
        self.nested = earlier.nested;
        self.line = earlier.line;
    }
}

/// Returns whether a list item is open.
fn in_list(state: &Scanner<'_>) -> bool {
    last_item(&state.stack[..state.depth]).is_some()
}

/// Returns how many of `containers` lead up to the innermost list item, with that item.
fn last_item(containers: &[Container]) -> Option<usize> {
    containers
        .iter()
        .rposition(|container| matches!(container, Container::Item { .. }))
        .map(|index| index + 1)
}

/// A line of the current chunk and the rendered structure before it.
#[derive(Clone, Copy)]
struct Line<'a> {
    start: usize,
    before: Scanner<'a>,
    /// Columns of added text before the body, if it starts in this line.
    lead: Option<usize>,
}

impl<'a> Line<'a> {
    /// An unstarted line, to be filled in before use.
    const fn blank() -> Self {
        Self {
            start: 0,
            before: Scanner::new(),
            lead: None,
        }
    }

    fn copy_from(&mut self, other: &Self) {
        self.start = other.start;
        self.before.copy_from(&other.before);
        self.lead = other.lead;
    }

    /// Moves to the next line, which starts at `start` in the structure `before`.
    fn move_to(&mut self, start: usize, before: &Scanner<'a>) {
        self.start = start;
        self.before.copy_from(before);
        self.lead = None;
    }

    fn scan(&self, input: &'a str, end: usize) -> (Kind, Scanner<'a>) {
        let mut after = Scanner::new();
        let kind = self.scan_into(input, end, &mut after);
        (kind, after)
    }

    /// Reads the line up to `end`, and sets `after` to the structure that leaves.
    fn scan_into(&self, input: &'a str, end: usize, after: &mut Scanner<'a>) -> Kind {
        after.copy_from(&self.before);
        match self.lead {
            None => after.line(input, self.start, end),
            Some(_) if after.fence.is_some() => {
                let indent = after.fence.map_or(0, |fence| fence.indent);
                let cursor = Cursor::new(&input.as_bytes()[self.start..end]);
                after.continue_leaf(cursor, indent).unwrap_or(Kind::Other)
            }
            Some(column) => {
                let mut cursor = Cursor::new(&input.as_bytes()[self.start..end]);
                cursor.column = column;
                let matched = after.depth;
                after.line_content(input, self.start, end, cursor, matched)
            }
        }
    }
}

/// A source line, read in the structure before it.
struct SourceLine<'a> {
    end: usize,
    /// Whether that is the end of the whole line, not only of what a chunk can hold.
    whole: bool,
    kind: Kind,
    /// How many of the open containers the line's own prefix continues.
    matched: usize,
    /// How many of them the line is in. A paragraph can go on without their prefix.
    depth: usize,
    /// Columns that indent the text after the prefix, and where that text starts.
    indent: usize,
    text: usize,
    after: Scanner<'a>,
}

impl<'a> MarkdownChunks<'a> {
    /// Reads the line that starts at `start`.
    fn read(&self, before: &Scanner<'a>, start: usize) -> SourceLine<'a> {
        self.read_to(before, start, self.line_end(start))
    }

    /// Reads the line that starts at `start` and has the given [`line_end`](Self::line_end).
    fn read_to(
        &self,
        before: &Scanner<'a>,
        start: usize,
        (end, whole): (usize, bool),
    ) -> SourceLine<'a> {
        let mut cursor = Cursor::new(&self.input.as_bytes()[start..end]);
        let matched = before.match_containers(&mut cursor);
        let mut after = *before;
        let kind = after.line_content(self.input, start, end, cursor, matched);
        let indent = cursor.skip_indent();
        SourceLine {
            end,
            whole,
            kind,
            matched,
            depth: if after.continues {
                before.depth
            } else {
                matched
            },
            indent,
            text: start + cursor.pos,
            after,
        }
    }

    /// Chooses what to add before a body at `pos`, and the structure that leaves.
    fn lead(&self) -> (Lead<'a>, usize, Line<'a>) {
        let state = self
            .partial
            .as_ref()
            .map_or(&self.source, |(_, after)| after);
        let mid_line = self.partial.is_some();
        let mut line = Line {
            start: self.pos,
            before: Scanner::new(),
            lead: None,
        };
        let room = |fence: Fence<'_>| self.limit.saturating_sub(fence.closing_len() + MAX_SCALAR);
        let fence = state
            .fence
            .filter(|_| mid_line || self.read(state, self.pos).matched == state.depth);
        let reopened = fence.and_then(|fence| Lead::reopen(state, mid_line, room(fence)));
        if let (Some(fence), Some(mut lead)) = (fence, reopened) {
            if lead.len() + fence.closing_len() > self.limit / 2 {
                lead = lead.without_info();
            }
            line.before = *state;
            line.before.stack = lead.stack;
            let dropped = columns(state) - columns(&line.before);
            if let Some(fence) = &mut line.before.fence {
                fence.indent += dropped;
            }
            line.lead = mid_line.then_some(fence.closing_prefix_len);
            return (lead, lead.len(), line);
        }
        if let Some(lead) = self.table_lead() {
            line.before.stack = lead.stack;
            line.before.depth = lead.depth;
            line.before.paragraph = true;
            line.before.table = self.source.table;
            return (lead, lead.len(), line);
        }
        let plain = (Lead::quotes(0), 0, line);
        let containers = match self.text_depth() {
            Some(depth) => &self.source.stack[..depth],
            None if mid_line => &state.stack[..state.depth],
            None => return self.marker_line().unwrap_or(plain),
        };
        let rest = &self.input[self.pos..];
        if rest.starts_with(['\n', '\r']) {
            return plain;
        }
        let quotes = containers
            .iter()
            .filter(|container| matches!(container, Container::Quote))
            .count();
        // More space after a list marker would make the item wider than it was.
        let items = Lead::containers(containers, false, 0, |lead| self.is_short(lead))
            .filter(|_| !rest.starts_with([' ', '\t']))
            .and_then(|lead| self.continued_line(self.pos, &lead));
        items
            .or_else(|| self.continued_line(self.pos, &Lead::quotes(quotes)))
            .unwrap_or(plain)
    }

    /// Returns how many containers the text at `pos` is in, if nothing but indentation
    /// that an earlier chunk kept precedes it on its line.
    fn text_depth(&self) -> Option<usize> {
        let kept = &self.input.as_bytes()[self.line_start..self.pos];
        if kept.len() > self.limit || !is_blank(kept) {
            return None;
        }
        let end = self.line_end(self.pos);
        let line = self.read_to(&self.source, self.line_start, end);
        (line.text == self.pos && line.text < line.end).then_some(line.depth)
    }

    /// Returns where the text of the line at `pos` starts, if the next chunk can repeat the
    /// markers of its list items right before it. This chunk can then keep the indentation.
    fn text_in_item(&self) -> Option<usize> {
        let source = &self.source;
        if self.partial.is_some() || source.fence.is_some() || !in_list(source) {
            return None;
        }
        let line = self.read(source, self.pos);
        let containers = &source.stack[..line.depth];
        // Lines below a nested item line up with its own indentation.
        let opens = line.after.depth > line.depth;
        if line.text == self.pos
            || !is_blank(&self.input.as_bytes()[self.pos..line.text])
            || opens && line.indent > 0
            || last_item(containers).is_none()
            || self.table_lead().is_some()
        {
            return None;
        }
        let lead = Lead::containers(containers, false, 0, |lead| self.is_short(lead))?;
        let (_, _, shown) = self.continued_line(line.text, &lead)?;
        let (kind, after) = shown.scan(self.input, line.end);
        let same = kind == line.kind
            && after.depth == line.after.depth
            && after.paragraph == line.after.paragraph
            && after.html.is_some() == line.after.html.is_some();
        same.then_some(line.text)
    }

    /// Repeats the first two rows of the table that the line at `pos` continues, unless
    /// they take more than half of the limit or the room of that line.
    fn table_lead(&self) -> Option<Lead<'a>> {
        let source = &self.source;
        let header = source.table()?;
        if self.partial.is_some() {
            return None;
        }
        let row = self.read(source, self.pos);
        if row.after.table() != Some(header) {
            return None;
        }
        let (header_end, whole) = self.line_end(header);
        if !whole {
            return None;
        }
        let rule = self.read(source, after_terminator(self.input.as_bytes(), header_end));
        let trim = |row: &'a str| row.trim_end_matches([' ', '\t']);
        let table = Some(TableHead {
            header: trim(&self.input[header..header_end]),
            rule: trim(&self.input[rule.text..rule.end]),
        });
        let with_table = |lead: &Lead<'a>| Lead { table, ..*lead };
        let containers = &source.stack[..source.depth];
        Lead::containers(containers, false, 0, |lead| {
            let lead = with_table(lead);
            self.is_short(&lead) && lead.len() + (row.end - self.pos) <= self.limit
        })
        .map(|lead| with_table(&lead))
    }

    /// Returns whether at least half of a chunk is left for its text after `lead`.
    fn is_short(&self, lead: &Lead<'a>) -> bool {
        lead.len() <= self.limit / 2
    }

    /// Puts the containers of `lead` before the rest of the line at `pos`, if that works.
    fn continued_line(&self, pos: usize, lead: &Lead<'a>) -> Option<(Lead<'a>, usize, Line<'a>)> {
        let len = lead.len();
        if lead.depth == 0 || !self.is_short(lead) || len + MAX_SCALAR > self.limit {
            return None;
        }
        // Markers alone, such as `- - -`, would be a thematic break.
        let (end, _) = self.line_end(pos);
        let rest = &self.input[pos..end];
        if last_item(&lead.stack[..lead.depth]).is_some()
            && rest.bytes().all(|b| b" \t-*".contains(&b))
        {
            return None;
        }
        let mut before = Scanner::new();
        before.stack = lead.stack;
        before.depth = lead.depth;
        let line = Line {
            start: pos,
            before,
            lead: Some(lead.column()),
        };
        // A fence opened here could not be closed inside the added containers. Look
        // just past its run, since a cut there undoes what follows on the line.
        let run = ["```", "~~~"]
            .iter()
            .filter_map(|run| rest.find(run))
            .min()
            .map_or(end, |at| pos + at + 3);
        let fits = line.scan(self.input, run).1.fence.is_none();
        fits.then_some((*lead, len, line))
    }

    /// Returns whether a chunk that starts at `pos` could not repeat the list marker or the
    /// table header of its first text, because of the line breaks before it.
    ///
    /// `after` is the structure after the line that contains `pos`, and `joins` whether a
    /// marker can precede that line. Text out of this chunk's reach does not count.
    fn loses_lead(&self, after: &Scanner<'a>, pos: usize, joins: bool) -> bool {
        // Far enough for a chunk that holds the rest of this line and some of the next block.
        let stop = pos.saturating_add(self.limit.saturating_mul(2));
        let stop = stop.min(self.input.len());
        let mut before = *after;
        let mut joins = joins;
        let (mut end, mut whole) = self.line_end(pos);
        while whole {
            let start = after_terminator(self.input.as_bytes(), end);
            if start >= stop {
                break;
            }
            let line = self.read(&before, start);
            if line.kind != Kind::Blank {
                let in_item = last_item(&before.stack[..line.depth]).is_some();
                return !joins && in_item || line.after.table().is_some();
            }
            joins = false;
            before = line.after;
            (end, whole) = (line.end, line.whole);
        }
        false
    }

    /// Adds the list markers of a body that starts inside an item.
    fn marker_line(&self) -> Option<(Lead<'a>, usize, Line<'a>)> {
        let bytes = self.input.as_bytes();
        let mut before = self.source;
        let mut line = self.read(&before, self.pos);
        // One blank line can follow the marker, if it ends the marker's own line.
        let joins_body = line.whole && is_blank(&bytes[self.pos..line.end]);
        if joins_body {
            before = line.after;
            line = self.read(&before, after_terminator(bytes, line.end));
        }
        let mut containers = &before.stack[..line.matched];
        if line.text == line.end {
            // A second blank line would end an item, unless it is in a quote in there.
            let quote = |container: &Container| *container == Container::Quote;
            containers = &containers[..containers.iter().position(quote)?];
        }
        let depth = last_item(containers)?;
        // The marker can move left as long as the text still counts as unindented.
        let spare = 3_usize.saturating_sub(line.indent);
        let opener = line.after.fence.map_or(0, |fence| {
            fence.prefix.len() + fence.len + fence.closing_len()
        });
        let mut lead = Lead::containers(&containers[..depth], true, spare, |lead| {
            self.is_short(lead) && lead.len() + opener + MAX_SCALAR <= self.limit
        })?;
        lead.joins_body = joins_body;
        let mut shown = Scanner::new();
        shown.stack = lead.stack;
        shown.depth = depth;
        if let Container::Item { empty, .. } = &mut shown.stack[depth - 1] {
            *empty = true;
        }
        let first = Line {
            start: self.pos,
            before: shown,
            lead: joins_body.then(|| lead.column()),
        };
        Some((lead, lead.len(), first))
    }

    /// Returns the end of the line at `start`, and whether it was found.
    ///
    /// Looks at no more bytes than a chunk can hold.
    fn line_end(&self, start: usize) -> (usize, bool) {
        let bytes = self.input.as_bytes();
        let stop = start.saturating_add(self.limit).saturating_add(1);
        let window = &bytes[start..stop.min(bytes.len())];
        match line_break(window) {
            Some(offset) => (start + offset, true),
            None if stop >= bytes.len() => (bytes.len(), true),
            None => (floor_char_boundary(self.input, stop), false),
        }
    }

    /// Finds the end of the chunk whose body starts at `pos`, and the fence open there.
    fn find_end(&self, first: &Line<'a>, lead_len: usize) -> End<'a> {
        let input = self.input;
        let bytes = input.as_bytes();
        let last = self.pos.saturating_add(self.limit - lead_len);
        let fits = |end: usize, fence: Option<&Fence<'_>>| {
            end.saturating_add(closing_cost(fence, &input[self.pos..end])) <= last
        };

        let mut breaks = Breaks::default();
        // The breaks before the current paragraph, in case it is a heading.
        let mut before_paragraph = breaks;
        // The last line that was not blank, and whether a blank line followed it.
        let mut previous: Option<(Kind, bool)> = None;
        // That line itself, if it is in a list or the last one.
        let mut previous_line = Line::blank();
        let mut before_comment = None;
        // Text that has to share a chunk with what follows the blank line after it.
        let mut before_blank = None;
        let mut joins_blank = false;
        // The latest line that the chunk could end before.
        let mut mark = *first;
        let mut line = *first;
        let mut after = Scanner::new();
        loop {
            let (end, whole) = self.line_end(line.start);
            let kind = line.scan_into(input, end, &mut after);
            let before = &line.before;
            let heading = matches!(kind, Kind::Heading | Kind::SetextUnderline);
            if heading {
                // A whole heading ends here, so its unclosed comment is plain text.
                after.comment = None;
            }

            let text = self.text_start(&line, end, kind, &after);
            if line.start > self.pos && fits(line.start, before.fence.as_ref()) {
                if kind != Kind::Blank {
                    joins_blank = false;
                } else if let Some((_, false)) = previous {
                    // A list marker cannot join a line that has only `>`.
                    let text = &bytes[line.start..end];
                    let joins = is_blank(text) || !text.iter().all(|b| b" \t>".contains(b));
                    joins_blank = line.start >= self.text_end
                        || in_list(before) && self.loses_lead(&after, line.start, joins);
                    before_blank = joins_blank.then_some(previous_line);
                }
                if joins_blank || text.is_none_or(|text| text > last) {
                    breaks.weak = Some(line.start);
                } else {
                    let block = breaks.block;
                    breaks.add(&line, input, &after, kind, previous);
                    if breaks.block != block {
                        mark.copy_from(&line);
                    }
                }
            }
            if after.lost {
                // Structure is unknown from here on, so the line gets its own chunk.
                let next = after_terminator(bytes, end);
                if line.start == self.pos && whole && next <= last {
                    return End::of_line(next, &after);
                }
                break;
            }
            if kind == Kind::SetextUnderline {
                breaks.undo_to(&before_paragraph);
            } else if after.paragraph && !after.continues {
                before_paragraph = breaks;
            }
            if after.comment.is_some() && before.comment.is_none() {
                before_comment = Some(line);
            }

            let next = after_terminator(bytes, end);
            if !whole || end > last {
                break;
            }
            if next == input.len() {
                if fits(next, after.fence.as_ref()) {
                    return End::of_line(next, &after);
                }
                break;
            }
            if next > last {
                // Only the terminator does not fit.
                if !heading && kind != Kind::Blank && self.can_end_line(&after, end) {
                    breaks.line = Some(end);
                    if kind == Kind::FenceClose {
                        breaks.block = breaks.line;
                    }
                }
                break;
            }
            if kind != Kind::Blank {
                let kind = if heading { Kind::Heading } else { kind };
                previous = Some((kind, false));
                if in_list(&after) || next >= self.text_end {
                    previous_line.copy_from(&line);
                }
            } else if let Some((_, blank)) = &mut previous {
                *blank = true;
            }
            line.move_to(next, &after);
        }

        let unfinished = (!after.lost).then_some(&line);
        let lines = [unfinished, before_blank.as_ref(), before_comment.as_ref()];
        let end = self
            .choose(&breaks, lines, last, lead_len)
            .unwrap_or_else(|| self.forced_cut(first, last));
        let from = if mark.start <= end { &mark } else { first };
        self.end_at(from, end, last)
    }

    /// Returns whether `line` is in a table or code block that ends after `last`, but would
    /// be whole in a chunk that starts at `start`.
    fn next_holds_block(&self, line: &Line<'a>, start: usize, last: usize) -> bool {
        let table = line.before.table();
        let fenced = line.before.fence.is_some();
        if table.is_none() && !fenced {
            return false;
        }
        let containers = &line.before.stack[..line.before.depth];
        let quotes = containers.iter().filter(|&&one| one == Container::Quote);
        let added = columns(&line.before) + 2 * quotes.count();
        let stop = start.saturating_add(self.limit.saturating_sub(added));
        let mut line = *line;
        let mut after = Scanner::new();
        let mut block_end = line.start;
        loop {
            let (end, whole) = self.line_end(line.start);
            let closes = line.scan_into(self.input, end, &mut after) == Kind::FenceClose;
            let inside = if fenced {
                closes || after.fence.is_some()
            } else {
                after.table() == table
            };
            if !inside {
                break;
            }
            let next = after_terminator(self.input.as_bytes(), end);
            let last_line = closes || next == self.input.len();
            let cost = after.fence.as_ref().map_or(0, Fence::closing_len);
            if !whole || end + if last_line { cost } else { 0 } > stop {
                return false;
            }
            block_end = end;
            if last_line {
                break;
            }
            line.move_to(next, &after);
        }
        block_end > last
    }

    /// Returns where the next chunk starts if this one ends before `line`.
    ///
    /// A line that continues a paragraph or HTML block can be indented by any amount, but
    /// at the start of a chunk that would make it code. So this chunk keeps the
    /// indentation. Returns `None` if the text after it would not stay text.
    fn text_start(
        &self,
        line: &Line<'a>,
        end: usize,
        kind: Kind,
        after: &Scanner<'a>,
    ) -> Option<usize> {
        let in_html = kind == Kind::Html;
        if !(after.continues || in_html) {
            return Some(line.start);
        }
        let mut cursor = Cursor::new(&self.input.as_bytes()[line.start..end]);
        line.before.match_containers(&mut cursor);
        let indent = cursor.skip_indent();
        let rest = cursor.rest();
        // A link definition would even disappear.
        if rest.starts_with(b"[") && rest.windows(2).any(|pair| pair == b"]:") {
            return None;
        }
        if indent < 4 {
            return (in_html || !needs_paragraph(rest)).then_some(line.start);
        }
        let text = Line {
            start: line.start + cursor.pos,
            before: Scanner::new(),
            lead: None,
        };
        let (kind, after) = text.scan(self.input, end);
        let stays = in_html && kind == Kind::Html || after.paragraph && after.depth == 0;
        stays.then_some(text.start)
    }

    /// Returns whether the chunk could end at `end`, before the line's terminator.
    fn can_end_line(&self, after: &Scanner<'a>, end: usize) -> bool {
        let needs_lead = in_list(after) || after.table().is_some();
        after.fence.is_none()
            && after.can_break()
            && end < self.text_end
            && !(needs_lead && self.loses_lead(after, end, false))
    }

    /// Picks the best break, or a cut in the first of `lines` that allows one.
    fn choose(
        &self,
        breaks: &Breaks,
        lines: [Option<&Line<'a>>; 3],
        last: usize,
        lead_len: usize,
    ) -> Option<usize> {
        if let (Some(start), Some(unfinished)) = (breaks.whole, lines[0]) {
            if self.next_holds_block(unfinished, start, last) {
                return Some(start);
            }
        }
        let fills_half = |&end: &usize| lead_len + (end - self.pos) >= self.limit.div_ceil(2);
        let best = breaks
            .block
            .filter(fills_half)
            .or(breaks.start.filter(fills_half))
            .or(breaks.nested.filter(fills_half))
            .or(breaks.line.filter(fills_half))
            .or(breaks
                .heading
                .filter(|_| breaks.line.is_none())
                .filter(fills_half))
            .or_else(|| {
                let [unfinished, before_blank, before_comment] = lines;
                let has_line = breaks.line.is_some();
                [
                    (unfinished, has_line),
                    // The blank line itself is an earlier break, if a poor one.
                    (before_blank, true),
                    (before_comment, has_line),
                ]
                .into_iter()
                .filter_map(|(line, has_earlier)| Some((line?, has_earlier)))
                .filter(|(line, _)| breaks.line.is_none_or(|end| line.start >= end))
                .find_map(|(line, has_earlier)| self.cut_in_line(line, last, has_earlier))
            })
            .or(breaks.line)
            .or(breaks.weak);
        // Comments that keep starting without an end would make every chunk short, after
        // reading up to the limit each time. So a second short chunk in a row is refused.
        best.filter(|end| !self.short || fills_half(end))
            .or(breaks.html.filter(fills_half).filter(|_| self.short))
            .or(best)
    }

    /// Describes the end of a chunk at `end`, given an earlier line of it.
    fn end_at(&self, from: &Line<'a>, end: usize, last: usize) -> End<'a> {
        let mut line = *from;
        let mut after = Scanner::new();
        while line.start < end {
            let (line_end, _) = self.line_end(line.start);
            line.scan_into(self.input, line_end.min(end), &mut after);
            let next = after_terminator(self.input.as_bytes(), line_end);
            if next > end {
                return End {
                    at: end,
                    fence: after.fence,
                    line_start: line.start,
                    before: line.before,
                };
            }
            line.move_to(next, &after);
        }
        let (line_end, _) = self.line_end(end);
        let kind = line.scan_into(self.input, line_end, &mut after);
        match self.text_start(&line, line_end, kind, &after) {
            Some(at) if end < at && at <= last => End {
                at,
                fence: None,
                line_start: end,
                before: line.before,
            },
            _ => End::of_line(end, &line.before),
        }
    }

    /// Cuts within `line`, which cannot be kept whole, at a place that reads well.
    ///
    /// With `has_earlier`, a shorter chunk can end at an earlier line instead. Then
    /// only paragraph text is cut, and mid-word only outside a tag and if its own
    /// part fills half the limit.
    fn cut_in_line(&self, line: &Line<'a>, last: usize, has_earlier: bool) -> Option<usize> {
        let input = self.input;
        let start = line.start;
        let fence = line.before.fence.as_ref();
        let mut limit = floor_char_boundary(
            input,
            last.checked_sub(fence.map_or(0, Fence::closing_len))?,
        );
        if limit <= start {
            return None;
        }
        if let Some(end) = line_break(&input.as_bytes()[start..limit]) {
            limit = start + end;
        }
        // Part of a fence's marker run would be left behind as stray text.
        let run = input.as_bytes()[limit..]
            .iter()
            .take(fence.map_or(3, |fence| fence.len))
            .take_while(|&&b| b == b'`' || b == b'~')
            .count();
        if matches!(
            line.scan(input, limit + run).0,
            Kind::FenceOpen | Kind::FenceClose
        ) {
            return None;
        }
        if fence.is_none() {
            for split in 1..4 {
                if limit >= start + split && input.as_bytes()[limit - split..].starts_with(b"<!--")
                {
                    limit -= split;
                }
            }
        }
        if let Some(comment) = line.scan(input, limit).1.comment {
            limit = comment;
        }
        if limit <= start {
            return None;
        }

        let text = &input[start..limit];
        let in_row = line.before.table().is_some()
            || text.trim_start_matches([' ', '\t', '>']).starts_with('|');
        if in_row && (has_earlier || start > self.pos) {
            // Part of a table row would not be a row.
            return None;
        }
        let keeps_meaning = |&end: &usize| {
            let (kind, after) = line.scan(input, end);
            end < self.text_end
                && !matches!(kind, Kind::Blank | Kind::FenceOpen | Kind::FenceClose)
                && (line.before.comment.is_none() || after.paragraph)
                && (after.paragraph || !has_earlier)
                && after.can_break()
        };
        // In a list, the next chunk may need to start with text after its marker.
        let ends_word = !in_list(&line.scan(input, limit).1)
            && input[limit..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace);
        let words = || {
            let spaces = text.char_indices().rev().filter(|(_, c)| c.is_whitespace());
            ends_word
                .then_some(limit)
                .into_iter()
                .chain(spaces.map(|(at, space)| start + at + space.len_utf8()))
                // Enough to get past a few words that would start a new block.
                .take(8)
                .filter(keeps_meaning)
        };
        // Ending at a list item's last character would strand the block after it.
        let hard =
            if in_list(&line.scan(input, limit).1) && input[limit..].starts_with(['\n', '\r']) {
                floor_char_boundary(input, start + text.len() / 2)
            } else {
                limit
            };
        let word = self.word_start(hard);
        let hard = if has_earlier || word > start {
            word
        } else {
            hard
        };
        let splits_tag = text.rfind('<') > text.rfind('>');
        let split_word = !has_earlier || !splits_tag && text.len() >= self.limit.div_ceil(2);
        words()
            .find(|&end| self.reads_on(line, end))
            .or_else(|| words().next())
            .or_else(|| split_word.then_some(hard).filter(keeps_meaning))
    }

    /// Returns where the word around `at` starts, or `at` if it is not inside a word that
    /// would fit whole in the next chunk.
    ///
    /// Links above all should stay whole. Only ASCII counts, because text without spaces,
    /// such as Chinese, can be cut between any two characters.
    fn word_start(&self, at: usize) -> usize {
        let bytes = self.input.as_bytes();
        let graphic = |byte: &&u8| byte.is_ascii_graphic();
        let head = bytes[self.pos..at].iter().rev().take_while(graphic).count();
        let tail = bytes[at..]
            .iter()
            .take(self.limit)
            .take_while(graphic)
            .count();
        if tail > 0 && head + tail <= self.limit {
            at - head
        } else {
            at
        }
    }

    /// Returns whether the rest of `line` after `end` keeps its meaning in a new chunk.
    fn reads_on(&self, line: &Line<'a>, end: usize) -> bool {
        let (rest_end, _) = self.line_end(end);
        if rest_end == end {
            return true;
        }
        let mut rest = Line {
            start: end,
            before: Scanner::new(),
            lead: None,
        };
        if line.before.fence.is_some() {
            rest.before = line.before;
            rest.lead = Some(0);
            return rest.scan(self.input, rest_end).0 != Kind::FenceClose;
        }
        let (_, after) = rest.scan(self.input, rest_end);
        after.paragraph && after.depth == 0
    }

    /// Cuts within the first line wherever something fits.
    fn forced_cut(&self, line: &Line<'a>, last: usize) -> usize {
        let input = self.input;
        let start = line.start;
        let (line_end, _) = self.line_end(start);
        let mut end = floor_char_boundary(input, last.min(line_end));
        while end > start {
            let after = line.scan(input, end).1;
            let cost = after.fence.as_ref().map_or(0, Fence::closing_len);
            if end + cost <= last {
                return end;
            }
            // A long marker run costs as much again to close, so back off quickly.
            let half = start + (end - start) / 2;
            end = floor_char_boundary(input, last.saturating_sub(cost).max(half).min(end - 1));
        }
        start + input[start..].chars().next().map_or(0, char::len_utf8)
    }

    /// Returns whether the chunk that starts with `first` has the structure of the source
    /// after that line, and so in all further lines.
    fn rejoins(&self, first: &Line<'a>) -> bool {
        if first.lead.is_none() && self.partial.is_none() && first.before == self.source {
            return true;
        }
        let (end, whole) = self.line_end(self.pos);
        let after = || {
            let mut after = self.source;
            after.line(self.input, self.line_start, end);
            after
        };
        whole
            && first.scan(self.input, end).1
                == self
                    .partial
                    .as_ref()
                    .map_or_else(after, |&(_, after)| after)
    }

    /// Moves to `end`, and follows the source structure up to there.
    fn advance(&mut self, end: usize) {
        while self.pos < end {
            // Each line is scanned once, however many chunks it is split into. The whole
            // line decides, since a later backtick can undo an opening fence.
            let (line_end, after) = self.partial.take().unwrap_or_else(|| {
                let line_end = line_break(&self.input.as_bytes()[self.line_start..])
                    .map_or(self.input.len(), |offset| self.line_start + offset);
                let mut after = self.source;
                after.line(self.input, self.line_start, line_end);
                let after = if after.lost { Scanner::new() } else { after };
                (line_end, after)
            });
            let next = after_terminator(self.input.as_bytes(), line_end);
            if next > end {
                self.partial = Some((line_end, after));
                self.pos = end;
            } else {
                self.source = after;
                self.line_start = next;
                self.pos = next;
            }
        }
    }

    /// Checks that every code block could be split within the limit.
    fn check_limit(&self) -> Result<(), MarkdownChunkError> {
        let too_small = |offset, required| {
            if required > self.limit {
                Err(MarkdownChunkError::LimitTooSmall {
                    offset,
                    required,
                    limit: self.limit,
                })
            } else {
                Ok(())
            }
        };
        let bytes = self.input.as_bytes();
        if self.limit < MAX_SCALAR {
            for (offset, c) in self.input.char_indices() {
                too_small(offset, c.len_utf8())?;
            }
        }
        if self.surely_splits() {
            return Ok(());
        }
        let mut scanner = Scanner::new();
        let mut start = 0;
        while start < bytes.len() {
            let end = line_break(&bytes[start..]).map_or(bytes.len(), |offset| start + offset);
            let kind = scanner.line(self.input, start, end);
            if scanner.lost {
                scanner = Scanner::new();
            }
            if let Some(fence) = scanner.fence.filter(|_| kind == Kind::FenceOpen) {
                let lead =
                    Lead::reopen(&scanner, true, 0).map_or(0, |lead| lead.without_info().len());
                let opener = fence.prefix.len() + fence.len;
                let added = opener.max(lead) + fence.closing_len();
                // Input that fits whole needs no room to split.
                too_small(start, with_text(added).min(bytes.len()))?;
            }
            start = after_terminator(bytes, end);
        }
        Ok(())
    }

    /// Returns whether a quick look shows that every code block can be split.
    ///
    /// Each line that may open one is judged alone: what precedes its fence is at most
    /// the markers and indentation of its containers, which a chunk repeats up to once
    /// for each of them.
    fn surely_splits(&self) -> bool {
        let bytes = self.input.as_bytes();
        let mut at = 0;
        'runs: while let Some(offset) = find_any(&bytes[at..], *b"`~") {
            let start = at + offset;
            let len = run_len(&bytes[start..]);
            at = start + len;
            if len < 3 {
                continue;
            }
            let mut width = 0_usize;
            for &byte in bytes[..start].iter().rev() {
                width = width.saturating_add(match byte {
                    b'\n' | b'\r' => break,
                    b'\t' => 4,
                    b'>' => 2,
                    b' ' | b'-' | b'+' | b'*' | b'.' | b')' | b'0'..=b'9' => 1,
                    _ => continue 'runs,
                });
            }
            // Every container is at least two columns wide, or a `>` that counts as two.
            let depth = (width / 2).clamp(1, MAX_DEPTH);
            let added = width.saturating_mul(depth + 2).saturating_add(2 * len + 3);
            if with_text(added) > self.limit {
                return false;
            }
        }
        true
    }
}

/// Returns the smallest limit that leaves room for text next to `added` bytes.
///
/// An eighth of each chunk is left for its text. Without that, a long fence could make
/// all chunks together a thousand times as large as the input.
fn with_text(added: usize) -> usize {
    added.saturating_add(added.div_ceil(7).max(MAX_SCALAR))
}

impl<'a> Iterator for MarkdownChunks<'a> {
    type Item = MarkdownChunk<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let offset = self.pos;
        if offset == self.input.len() {
            return None;
        }
        if offset == 0 && self.input.len() <= self.limit {
            self.pos = self.input.len();
            return Some(MarkdownChunk {
                body: self.input,
                offset,
                lead: Lead::quotes(0),
                lead_len: 0,
                close: None,
            });
        }
        let (lead, lead_len, first) = self.lead();
        let end = self.find_end(&first, lead_len);
        self.short = lead_len + (end.at - offset) < self.limit.div_ceil(2);
        if end.line_start > offset && !end.before.lost && self.rejoins(&first) {
            self.source = end.before;
            self.line_start = end.line_start;
            self.pos = end.line_start;
            self.partial = None;
        }
        self.advance(end.at);
        let last = offset + (self.limit - lead_len);
        if let Some(text) = self.text_in_item().filter(|&text| text <= last) {
            if end.fence.is_none() {
                self.advance(text);
            }
        }
        Some(MarkdownChunk {
            body: &self.input[offset..self.pos],
            offset,
            lead,
            lead_len,
            close: end.fence,
        })
    }
}

impl FusedIterator for MarkdownChunks<'_> {}

/// Splits Markdown into chunks whose rendered form fits in `max_bytes` each.
///
/// Joining every [`MarkdownChunk::body`] reproduces the input exactly. Around its body, a
/// chunk adds what it needs to render like that part of the whole document:
///
/// - A code block that has to be split is closed at the end of its chunk and reopened,
///   with the same info string, at the start of the next.
/// - A chunk that starts inside a list item repeats the markers of that item and of the
///   items around it. Its text, and the items after it, keep their level and number.
/// - A chunk that starts between two rows of a table repeats the table's header row and
///   delimiter row.
/// - Inside a block quote, each added line gets the quote's `>`. So does a quoted line
///   that is cut in the middle.
///
/// Breaks are chosen as the [module documentation](super) describes. A chunk ends
/// after the line terminators and blank lines at the break when they fit.
///
/// - An input that fits is one unchanged chunk, even if it leaves a fence open.
///   Otherwise no chunk leaves a fence open, not even the last.
/// - Empty input gives no chunks.
/// - List markers and table rows are not repeated if they would take more than half of
///   `max_bytes`, or if a marker was itself indented unusually far. The text then reads
///   as a plain paragraph, or as code if it is indented by four columns or more.
/// - The info string is dropped from a reopened fence when the added text would take
///   more than half of `max_bytes`. Without it, that text takes at most seven eighths:
///   a longer fence needs a larger limit, so that a hostile one cannot turn a short
///   input into a huge number of chunks.
/// - A chunk can end with the indentation of the line after it. The next chunk then starts
///   with that line's text, right after any list markers.
/// - An indented code line longer than a chunk continues as plain text.
/// - A table row longer than a chunk continues as plain text.
/// - A chunk can hold only blank lines, when they or the word before them do not fit
///   elsewhere. Skip it when sending chunks as messages.
/// - A fence that was indented further than its list item is reopened on the line
///   below the marker, which keeps the code exact. If that does not fit, or the marker
///   itself was indented unusually far, each line of code gains up to three spaces. If
///   it would gain more, the rest of the code is not fenced again.
/// - At limits barely above the smallest one allowed, a cut can fall between the `>`
///   markers or indentation that start a code line, which leaves some of them in the code.
/// - An HTML comment or raw HTML block longer than a chunk is split without repair.
/// - A line nested more than 32 containers deep gets a chunk of its own, and an open
///   fence in it is not tracked.
///
/// Construction checks the whole input, and iteration takes time proportional to its
/// length. Neither allocates.
///
/// # Errors
///
/// Reported before any chunk, when `max_bytes` is zero, or smaller than some scalar
/// or than a code block needs to be closed and reopened around some of its text. That
/// second check applies to every code block of an input that does not fit whole.
///
/// # Examples
///
/// ```
/// use strfence::markdown::chunk_str_markdown;
///
/// let text = "Run this:\n\n```sh\nmake\nmake test\n```\n";
/// let chunks = chunk_str_markdown(text, 24).unwrap();
/// let rendered: Vec<_> = chunks.clone().map(|chunk| chunk.to_string()).collect();
/// assert_eq!(
///     rendered,
///     ["Run this:\n\n", "```sh\nmake\n```", "```sh\nmake test\n```\n"],
/// );
/// assert_eq!(chunks.map(|chunk| chunk.body()).collect::<String>(), text);
///
/// let text = "| Key | Use |\n|---|---|\n| Esc | Close |\n| Tab | Move on |\n";
/// let chunks = chunk_str_markdown(text, 50).unwrap();
/// assert_eq!(
///     chunks.map(|chunk| chunk.to_string()).collect::<Vec<_>>(),
///     [
///         "| Key | Use |\n|---|---|\n| Esc | Close |\n",
///         "| Key | Use |\n|---|---|\n| Tab | Move on |\n",
///     ],
/// );
/// ```
pub fn chunk_str_markdown(
    input: &str,
    max_bytes: usize,
) -> Result<MarkdownChunks<'_>, MarkdownChunkError> {
    if max_bytes == 0 {
        return Err(MarkdownChunkError::ZeroLimit);
    }
    let chunks = MarkdownChunks {
        input,
        text_end: input.trim_end().len(),
        limit: max_bytes,
        pos: 0,
        line_start: 0,
        source: Scanner::new(),
        partial: None,
        short: false,
    };
    if input.len() > max_bytes {
        chunks.check_limit()?;
    }
    Ok(chunks)
}

/// Validates the entire byte slice once, then splits it like [`chunk_str_markdown`].
///
/// # Errors
///
/// A zero limit takes precedence. Otherwise malformed input returns
/// [`MarkdownChunkError::InvalidUtf8`] before the limit is checked further. As with
/// [`chunk_str_markdown`], every error is reported before any output.
///
/// # Examples
///
/// ```
/// use strfence::markdown::chunk_utf8_markdown;
///
/// let mut chunks = chunk_utf8_markdown(b"one two\n\nthree\n", 9).unwrap();
/// assert_eq!(chunks.next().unwrap().body(), "one two\n\n");
/// assert_eq!(chunks.next().unwrap().body(), "three\n");
/// assert!(chunk_utf8_markdown(b"one\xff", 9).is_err());
/// ```
pub fn chunk_utf8_markdown(
    input: &[u8],
    max_bytes: usize,
) -> Result<MarkdownChunks<'_>, MarkdownChunkError> {
    if max_bytes == 0 {
        return Err(MarkdownChunkError::ZeroLimit);
    }
    let input = core::str::from_utf8(input).map_err(MarkdownChunkError::InvalidUtf8)?;
    chunk_str_markdown(input, max_bytes)
}

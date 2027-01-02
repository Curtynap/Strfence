//! Reading and answering one JSON message per line.

use std::io::{self, BufRead, BufReader, Read, Write};

/// One line of input.
pub enum Line {
    End,
    Text(Vec<u8>),
    /// The line was longer than the limit, and has been skipped.
    TooLong,
}

/// Reads one line of at most `max` bytes, without its line feed.
pub fn read_line(input: &mut impl BufRead, max: usize) -> io::Result<Line> {
    let mut line = Vec::new();
    let limit = (max as u64).saturating_add(1);
    if input.by_ref().take(limit).read_until(b'\n', &mut line)? == 0 {
        return Ok(Line::End);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    } else if line.len() > max {
        drop(line);
        skip_line(input)?;
        return Ok(Line::TooLong);
    }
    Ok(Line::Text(line))
}

fn skip_line(input: &mut impl BufRead) -> io::Result<()> {
    loop {
        let buffer = input.fill_buf()?;
        if buffer.is_empty() {
            return Ok(());
        }
        let end = buffer.iter().position(|&b| b == b'\n');
        let used = end.map_or(buffer.len(), |end| end + 1);
        input.consume(used);
        if end.is_some() {
            return Ok(());
        }
    }
}

/// Longest line that can hold `text` bytes of text, with every byte escaped.
pub const fn longest(text: usize) -> usize {
    text.saturating_mul(6).saturating_add(64 << 10)
}

/// What to tell a caller whose line needed [`replace_half_characters`].
pub const HALF_CHARACTER: &str = "the request has half of a character (an unpaired surrogate \
    such as \\ud83d), probably from text that was cut; remove it or send the whole character";

/// Replaces each escaped surrogate that has no partner, which JSON readers refuse.
///
/// Returns `None` if there is none. The copy is only good for finding out who sent it.
pub fn replace_half_characters(line: &[u8]) -> Option<Vec<u8>> {
    let unit = |at: usize| {
        let digits = line.get(at..at + 6)?.strip_prefix(b"\\u")?;
        u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
    };
    let mut fixed = line.to_vec();
    let mut changed = false;
    let mut at = 0;
    while at < line.len() {
        at += match unit(at) {
            Some(0xD800..=0xDBFF) if matches!(unit(at + 6), Some(0xDC00..=0xDFFF)) => 12,
            Some(0xD800..=0xDFFF) => {
                fixed[at..at + 6].copy_from_slice(b"\\uFFFD");
                changed = true;
                6
            }
            _ if line[at] == b'\\' => 2,
            _ => 1,
        };
    }
    changed.then_some(fixed)
}

/// Answers each line of `input` until it ends. Blank lines are ignored.
///
/// Answers are sent at once if `eager`. Otherwise they can wait while more whole lines are
/// already there to be answered, which is faster for many small calls.
pub fn serve(
    input: impl Read,
    mut output: impl Write,
    max: usize,
    eager: bool,
    mut answer: impl FnMut(Option<&[u8]>) -> Option<Vec<u8>>,
) -> io::Result<()> {
    let mut input = BufReader::with_capacity(64 << 10, input);
    let mut pending = Vec::new();
    loop {
        let reply = match read_line(&mut input, max)? {
            Line::End => break,
            Line::Text(line) if line.trim_ascii().is_empty() => None,
            Line::Text(line) => answer(Some(&line)),
            Line::TooLong => answer(None),
        };
        if let Some(mut reply) = reply {
            reply.push(b'\n');
            pending.append(&mut reply);
        }
        if eager || pending.len() >= 64 << 10 || !input.buffer().contains(&b'\n') {
            output.write_all(&pending)?;
            output.flush()?;
            pending.clear();
        }
    }
    output.write_all(&pending)?;
    output.flush()
}

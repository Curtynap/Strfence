//! Reading and answering one JSON message per line.

use std::borrow::Cow;
use std::io::{self, BufRead, BufReader, Read, Write};

use crate::Limits;
use crate::cli::Stop;

/// One line of input.
pub enum Line {
    End,
    Text(Vec<u8>),
    /// The line was longer than the limit, and has been skipped.
    TooLong,
}

/// Reads one line of at most `max` bytes, without its line feed or a byte order mark.
pub fn read_line(input: &mut impl BufRead, max: usize) -> io::Result<Line> {
    let mut line = Vec::with_capacity(512);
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
    // Some editors and programs start every file or stream with one.
    if line.starts_with("\u{FEFF}".as_bytes()) {
        line.drain(..3);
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

/// What JSON can hold and UTF-8 cannot.
pub const HALF_CHARACTER: &str = "half of a character (an unpaired surrogate such as \\ud83d), \
    probably from text that was cut";

/// What to tell a caller whose line needed [`replace_half_characters`].
pub fn halved() -> String {
    format!("the request is not valid UTF-8 or has {HALF_CHARACTER}; send whole characters")
}

/// Replaces half characters, which JSON readers refuse: bytes that are not UTF-8, and
/// escaped surrogates without a partner.
///
/// Returns `None` if there are none. The copy is only good for finding out who sent it.
pub fn replace_half_characters(line: &[u8]) -> Option<Vec<u8>> {
    let text = String::from_utf8_lossy(line);
    let mut changed = matches!(text, Cow::Owned(_));
    let mut fixed = text.into_owned().into_bytes();
    let unit = |line: &[u8], at: usize| {
        let digits = line.get(at..at + 6)?.strip_prefix(b"\\u")?;
        u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
    };
    let mut at = 0;
    while at < fixed.len() {
        at += match unit(&fixed, at) {
            Some(0xD800..=0xDBFF) if matches!(unit(&fixed, at + 6), Some(0xDC00..=0xDFFF)) => 12,
            Some(0xD800..=0xDFFF) => {
                fixed[at..at + 6].copy_from_slice(b"\\uFFFD");
                changed = true;
                6
            }
            _ if fixed[at] == b'\\' => 2,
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
    limits: Limits,
    eager: bool,
    mut answer: impl FnMut(Option<&[u8]>) -> Option<Vec<u8>>,
) -> Result<(), Stop> {
    // A low limit for texts does not count here, because a line that is too long gets an
    // answer without its id.
    let max = longest(limits.max_input.max(Limits::default().max_input));
    let mut input = BufReader::with_capacity(64 << 10, input);
    let mut pending = Vec::new();
    loop {
        let line = read_line(&mut input, max)
            .map_err(|error| Stop::cannot_read("standard input", &error))?;
        let reply = match line {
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Line, read_line};

    #[test]
    fn a_line_that_is_too_long_is_skipped_to_its_end() {
        let mut input = &b"abcd\nabc\n\nabcde"[..];
        let mut read = || match read_line(&mut input, 3).unwrap() {
            Line::End => "end".into(),
            Line::Text(line) => String::from_utf8(line).unwrap(),
            Line::TooLong => "too long".into(),
        };
        let lines: [String; 6] = std::array::from_fn(|_| read());
        assert_eq!(lines, ["too long", "abc", "", "too long", "end", "end"]);
    }
}

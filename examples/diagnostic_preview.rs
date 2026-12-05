//! Render a single field or reuse the renderer with `--batch`.
//!
//! A batch request contains two big-endian `u32` values (field byte length
//! and preview byte cap), then that many raw field bytes. The response is
//! a big-endian `u32` byte length and the same report as single-field mode.
//! Submit the next request after reading its predecessor's complete response.
//! An empty stream ends the session. A zero-length field gets its own report.
//! Invalid fields and incomplete frames terminate the session with an error.
//! `--batch-size-bound` uses the same frames and reports. Each request
//! validates the entire field even at cap zero. When the cap is at least
//! the field length, the unframed report occupies at least that many bytes.
//! Each UTF-8 scalar is retained or escaped without shortening it.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::process::ExitCode;

use strfence::clamp_utf8;

const MAX_INPUT_BYTES: usize = 1024 * 1024;
const DEFAULT_PREVIEW_BYTES: usize = 4 * 1024;
const VERBATIM_CACHE_LEN: usize = 64;
const SINGLE_SHOT_OUT_BUF_BYTES: usize = 4 * 1024 + 128;
const USAGE: &str =
    "usage: diagnostic_preview [--max-bytes BYTES | --batch | --batch-size-bound | --help | -h]";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Help,
    Batch,
    Single(usize),
}

fn parse_command(mut args: impl Iterator<Item = OsString>) -> io::Result<Command> {
    match (args.next(), args.next(), args.next()) {
        (Some(flag), None, None) if flag == "--batch" || flag == "--batch-size-bound" => {
            Ok(Command::Batch)
        }
        (Some(flag), None, None) if flag == "--help" || flag == "-h" => Ok(Command::Help),
        (None, None, None) => Ok(Command::Single(DEFAULT_PREVIEW_BYTES)),
        (Some(flag), Some(value), None) if flag == "--max-bytes" => value
            .to_str()
            .and_then(|value| value.parse().ok())
            .map(Command::Single)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--max-bytes requires a non-negative integer that fits usize",
                )
            }),
        _ => Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE)),
    }
}

fn main() -> ExitCode {
    let result = run(std::env::args_os().skip(1));

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "{error}");
            ExitCode::FAILURE
        }
    }
}

fn write_usage(mut output: impl Write) -> io::Result<()> {
    output.write_all(USAGE.as_bytes())?;
    output.write_all(b"\n")
}

fn run(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    match parse_command(args)? {
        Command::Help => write_usage(io::stdout().lock()),
        Command::Batch => write_batch(io::stdin().lock(), io::stdout().lock()),
        Command::Single(max_bytes) => {
            write_preview(io::stdin().lock(), io::stdout().lock(), max_bytes)
        }
    }
}

#[cfg(test)]
fn run_with_io(
    args: impl Iterator<Item = OsString>,
    input: impl BufRead,
    output: impl Write,
) -> io::Result<()> {
    match parse_command(args)? {
        Command::Help => write_usage(output),
        Command::Batch => write_batch(input, output),
        Command::Single(max_bytes) => write_preview(input, output, max_bytes),
    }
}

fn reserve_within_limit(buffer: &mut Vec<u8>, additional: usize) -> io::Result<()> {
    if additional > buffer.capacity().saturating_sub(buffer.len()) {
        // Once doubling would exceed the ceiling, request only the remaining capacity.
        let reservation = if buffer.capacity() > MAX_INPUT_BYTES / 2 {
            buffer.try_reserve_exact(MAX_INPUT_BYTES.saturating_sub(buffer.len()))
        } else {
            buffer.try_reserve(additional)
        };
        reservation.map_err(|_| io::ErrorKind::OutOfMemory)?;
    }
    Ok(())
}

fn write_preview(input: impl BufRead, mut output: impl Write, max_bytes: usize) -> io::Result<()> {
    let mut bytes = Vec::new();
    let mut input = input.take((MAX_INPUT_BYTES + 1) as u64);
    loop {
        let chunk = match input.fill_buf() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        let count = chunk.len();
        if count == 0 {
            break;
        }
        if count > MAX_INPUT_BYTES.saturating_sub(bytes.len()) {
            // The limited reader ends this chunk at the first byte past the ceiling.
            input.consume(count);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("diagnostic exceeds the {MAX_INPUT_BYTES}-byte input limit"),
            ));
        }
        reserve_within_limit(&mut bytes, count)?;
        bytes.extend_from_slice(chunk);
        input.consume(count);
    }
    let mut verbatim_cache = [0_u32; VERBATIM_CACHE_LEN];
    let mut sink = StackWriter {
        buf: [0_u8; SINGLE_SHOT_OUT_BUF_BYTES],
        len: 0,
        inner: &mut output,
    };
    write_report_to_sink(&bytes, &mut sink, max_bytes, &mut verbatim_cache)?;
    sink.flush_all()
}

trait ByteSink {
    fn push_bytes(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn reserve_hint(&mut self, _additional: usize) -> io::Result<()> {
        Ok(())
    }
}

impl ByteSink for Vec<u8> {
    #[inline]
    fn push_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.extend_from_slice(bytes);
        Ok(())
    }

    fn reserve_hint(&mut self, additional: usize) -> io::Result<()> {
        self.try_reserve(additional)
            .map_err(|_| io::ErrorKind::OutOfMemory.into())
    }
}

struct StackWriter<'a, W> {
    buf: [u8; SINGLE_SHOT_OUT_BUF_BYTES],
    len: usize,
    inner: &'a mut W,
}

impl<W: Write> StackWriter<'_, W> {
    fn flush_all(&mut self) -> io::Result<()> {
        if let Some(filled) = self.buf.get(..self.len) {
            if !filled.is_empty() {
                let result = self.inner.write_all(filled);
                self.len = 0;
                result?;
            }
        } else {
            self.len = 0;
        }
        Ok(())
    }
}

impl<W: Write> ByteSink for StackWriter<'_, W> {
    #[inline]
    fn push_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        if let Some(tail) = self.buf.get_mut(self.len..) {
            if let Some(dst) = tail.get_mut(..bytes.len()) {
                dst.copy_from_slice(bytes);
                self.len += bytes.len();
                return Ok(());
            }
        }
        self.flush_all()?;
        if bytes.len() < self.buf.len() {
            if let Some(dst) = self.buf.get_mut(..bytes.len()) {
                dst.copy_from_slice(bytes);
                self.len = bytes.len();
                return Ok(());
            }
        }
        self.inner.write_all(bytes)
    }
}

struct StripPrefixedQuotes<'a, S> {
    sink: &'a mut S,
    skip_remaining: usize,
    pending_quote: bool,
    error: Option<io::Error>,
}

impl<S: ByteSink> std::fmt::Write for StripPrefixedQuotes<'_, S> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        if self.error.is_some() {
            return Err(std::fmt::Error);
        }
        let mut bytes = s.as_bytes();
        if bytes.is_empty() {
            return Ok(());
        }
        if self.skip_remaining >= bytes.len() {
            self.skip_remaining -= bytes.len();
            return Ok(());
        }
        let Some(rest) = bytes.get(self.skip_remaining..) else {
            return Ok(());
        };
        bytes = rest;
        self.skip_remaining = 0;
        if self.pending_quote {
            if let Err(err) = self.sink.push_bytes(b"\"") {
                self.error = Some(err);
                return Err(std::fmt::Error);
            }
            self.pending_quote = false;
        }
        // Hold back a trailing `"` so the closing Debug quote is dropped without peeking ahead.
        if let Some(prefix) = bytes.strip_suffix(b"\"") {
            self.pending_quote = true;
            if !prefix.is_empty() {
                if let Err(err) = self.sink.push_bytes(prefix) {
                    self.error = Some(err);
                    return Err(std::fmt::Error);
                }
            }
        } else if let Err(err) = self.sink.push_bytes(bytes) {
            self.error = Some(err);
            return Err(std::fmt::Error);
        }
        Ok(())
    }
}

fn push_non_ascii_debug_after_start<S: ByteSink>(ch: char, sink: &mut S) -> io::Result<()> {
    use std::fmt::Write as _;

    // Prefixing a plain ASCII `'a'` places `ch` at byte index 1 so `<str as Debug>`
    // applies its exact `i > 0` grapheme-extended rule without copying the whole field.
    let mut scratch = [b'a'; 5];
    let [_, rest @ ..] = &mut scratch;
    let len = ch.encode_utf8(rest).len();
    let Some(slice) = scratch
        .get(..=len)
        .and_then(|raw| std::str::from_utf8(raw).ok())
    else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    let mut writer = StripPrefixedQuotes {
        sink,
        skip_remaining: 2, // skip opening `"a`
        pending_quote: false,
        error: None,
    };
    let _ = write!(writer, "{slice:?}");
    if let Some(err) = writer.error {
        return Err(err);
    }
    debug_assert!(writer.pending_quote);
    Ok(())
}

#[inline]
const fn has_zero_byte(word: u64) -> bool {
    (word.wrapping_sub(0x0101_0101_0101_0101) & !word & 0x8080_8080_8080_8080) != 0
}

#[inline]
const fn all_plain_ascii_8(word: u64) -> bool {
    const HI: u64 = u64::from_ne_bytes([0x80; 8]);
    const LO: u64 = u64::from_ne_bytes([0x01; 8]);
    const SPACE: u64 = u64::from_ne_bytes([0x20; 8]);
    const QUOTE: u64 = u64::from_ne_bytes([b'"'; 8]);
    const BACKSLASH: u64 = u64::from_ne_bytes([b'\\'; 8]);
    // Every byte must be in 0x20..=0x7e (adding 0x01 sets bit 7 on 0x7f without carry across lanes).
    if ((word | word.wrapping_sub(SPACE) | word.wrapping_add(LO)) & HI) != 0 {
        return false;
    }
    !has_zero_byte(word ^ QUOTE) && !has_zero_byte(word ^ BACKSLASH)
}

#[inline]
fn skip_plain_ascii(bytes: &[u8], mut i: usize) -> usize {
    let Some(mut rest) = bytes.get(i..) else {
        return bytes.len();
    };
    while let Some((chunk, next)) = rest.split_first_chunk::<8>() {
        let word = u64::from_ne_bytes(*chunk);
        if !all_plain_ascii_8(word) {
            break;
        }
        i += 8;
        rest = next;
    }
    for &b in rest {
        if (0x20..=0x7e).contains(&b) && b != b'"' && b != b'\\' {
            i += 1;
        } else {
            break;
        }
    }
    i
}

#[inline]
fn decode_non_ascii_valid_utf8(rest: &[u8]) -> (u32, usize) {
    match *rest {
        [b0, b1, ..] if b0 < 0xe0 => ((u32::from(b0 & 0x1f) << 6) | u32::from(b1 & 0x3f), 2),
        [b0, b1, b2, ..] if b0 < 0xf0 => (
            (u32::from(b0 & 0x0f) << 12) | (u32::from(b1 & 0x3f) << 6) | u32::from(b2 & 0x3f),
            3,
        ),
        [b0, b1, b2, b3, ..] => (
            (u32::from(b0 & 0x07) << 18)
                | (u32::from(b1 & 0x3f) << 12)
                | (u32::from(b2 & 0x3f) << 6)
                | u32::from(b3 & 0x3f),
            4,
        ),
        _ => (0xfffd, 1),
    }
}

fn push_escaped_ascii_byte<S: ByteSink>(byte: u8, sink: &mut S) -> io::Result<()> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    match byte {
        b'"' => sink.push_bytes(b"\\\""),
        b'\\' => sink.push_bytes(b"\\\\"),
        b'\n' => sink.push_bytes(b"\\n"),
        b'\r' => sink.push_bytes(b"\\r"),
        b'\t' => sink.push_bytes(b"\\t"),
        b'\0' => sink.push_bytes(b"\\0"),
        0x01..=0x0f => sink.push_bytes(&[b'\\', b'u', b'{', HEX[byte as usize], b'}']),
        _ => sink.push_bytes(&[
            b'\\',
            b'u',
            b'{',
            HEX[(byte >> 4) as usize],
            HEX[(byte & 0x0f) as usize],
            b'}',
        ]),
    }
}

fn push_debug_str_inner<S: ByteSink>(
    text: &str,
    sink: &mut S,
    verbatim_cache: &mut [u32; VERBATIM_CACHE_LEN],
) -> io::Result<()> {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut plain_start = 0;

    while i < bytes.len() {
        i = skip_plain_ascii(bytes, i);
        let Some(rest) = bytes.get(i..) else {
            break;
        };
        let Some(&b) = rest.first() else {
            break;
        };
        if b < 0x80 {
            if let Some(plain) = bytes.get(plain_start..i) {
                if !plain.is_empty() {
                    sink.push_bytes(plain)?;
                }
            }
            push_escaped_ascii_byte(b, sink)?;
            i += 1;
        } else {
            let (code, ch_len) = decode_non_ascii_valid_utf8(rest);
            let slot = ((code ^ (code >> 6)) as usize) & (VERBATIM_CACHE_LEN - 1);
            if verbatim_cache[slot] == code {
                // Previously confirmed `ch.escape_debug().len() == 1` by Rust std.
                i += ch_len;
                continue;
            }
            let Some(ch) = char::from_u32(code) else {
                i += ch_len;
                continue;
            };
            let esc = ch.escape_debug();
            if esc.len() == 1 {
                verbatim_cache[slot] = code;
                i += ch_len;
                continue;
            }
            if let Some(plain) = bytes.get(plain_start..i) {
                if !plain.is_empty() {
                    sink.push_bytes(plain)?;
                }
            }
            if i == 0 {
                let mut enc = [0_u8; 4];
                for escaped_char in esc {
                    sink.push_bytes(escaped_char.encode_utf8(&mut enc).as_bytes())?;
                }
            } else {
                push_non_ascii_debug_after_start(ch, sink)?;
            }
            i += ch_len;
        }
        plain_start = i;
    }

    if let Some(plain) = bytes.get(plain_start..) {
        if !plain.is_empty() {
            sink.push_bytes(plain)?;
        }
    }
    Ok(())
}

fn push_usize<S: ByteSink>(mut value: usize, sink: &mut S) -> io::Result<()> {
    let mut digits = [0_u8; 20];
    let mut pos = digits.len();
    for slot in digits.iter_mut().rev() {
        pos -= 1;
        *slot = b'0' + u8::try_from(value % 10).unwrap_or(0);
        value /= 10;
        if value == 0 {
            break;
        }
    }
    digits
        .get(pos..)
        .map_or(Ok(()), |rendered| sink.push_bytes(rendered))
}

fn write_report_to_sink<S: ByteSink>(
    bytes: &[u8],
    sink: &mut S,
    max_bytes: usize,
    verbatim_cache: &mut [u32; VERBATIM_CACHE_LEN],
) -> io::Result<()> {
    let preview = clamp_utf8(bytes, max_bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid UTF-8 at byte offset {}", error.valid_up_to()),
        )
    })?;

    let text = preview.text();
    sink.reserve_hint(text.len().saturating_add(64))?;
    sink.push_bytes(b"preview=\"")?;
    push_debug_str_inner(text, sink, verbatim_cache)?;
    sink.push_bytes(b"\"\noriginal_bytes=")?;
    push_usize(preview.original_len(), sink)?;
    if preview.was_truncated() {
        sink.push_bytes(b"\ntruncated=true\n")
    } else {
        sink.push_bytes(b"\ntruncated=false\n")
    }
}

fn read_batch_header(input: &mut impl BufRead) -> io::Result<Option<[u8; 8]>> {
    let mut header = [0_u8; 8];
    let count = loop {
        let chunk = match input.fill_buf() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if chunk.is_empty() {
            return Ok(None);
        }
        if let Some(&full) = chunk.first_chunk::<8>() {
            input.consume(8);
            return Ok(Some(full));
        }
        let take = chunk.len();
        if let Some(dst) = header.get_mut(..take) {
            dst.copy_from_slice(chunk);
        }
        input.consume(take);
        break take;
    };
    if let Some(rest) = header.get_mut(count..) {
        input.read_exact(rest)?;
    }
    Ok(Some(header))
}

fn write_framed_report(
    bytes: &[u8],
    cap: usize,
    report: &mut Vec<u8>,
    verbatim_cache: &mut [u32; VERBATIM_CACHE_LEN],
    output: &mut impl Write,
) -> io::Result<()> {
    report.clear();
    report.extend_from_slice(&[0_u8; 4]);
    write_report_to_sink(bytes, report, cap, verbatim_cache)?;
    let report_len = u32::try_from(report.len().saturating_sub(4))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "batch report too large"))?;
    if let Some(prefix) = report.first_chunk_mut::<4>() {
        *prefix = report_len.to_be_bytes();
    }
    output.write_all(report)?;
    output.flush()
}

fn write_batch(mut input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    let mut field = Vec::new();
    let mut report = Vec::new();
    let mut verbatim_cache = [0_u32; VERBATIM_CACHE_LEN];
    while let Some([a0, a1, a2, a3, b0, b1, b2, b3]) = read_batch_header(&mut input)? {
        let len = u32::from_be_bytes([a0, a1, a2, a3]) as usize;
        let cap = u32::from_be_bytes([b0, b1, b2, b3]) as usize;
        if len > MAX_INPUT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("diagnostic exceeds the {MAX_INPUT_BYTES}-byte input limit"),
            ));
        }
        if len == 0 {
            write_framed_report(&[], cap, &mut report, &mut verbatim_cache, &mut output)?;
            continue;
        }
        let handled_inline = loop {
            let chunk = match input.fill_buf() {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            if chunk.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "incomplete batch field",
                ));
            }
            if let Some(inline_field) = chunk.get(..len) {
                write_framed_report(
                    inline_field,
                    cap,
                    &mut report,
                    &mut verbatim_cache,
                    &mut output,
                )?;
                input.consume(len);
                break true;
            }
            field.clear();
            let count = chunk.len();
            reserve_within_limit(&mut field, count)?;
            field.extend_from_slice(chunk);
            input.consume(count);
            break false;
        };
        if !handled_inline {
            while field.len() < len {
                let chunk = match input.fill_buf() {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    result => result?,
                };
                if chunk.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "incomplete batch field",
                    ));
                }
                let count = chunk.len().min(len.saturating_sub(field.len()));
                if let Some(part) = chunk.get(..count) {
                    reserve_within_limit(&mut field, count)?;
                    field.extend_from_slice(part);
                }
                input.consume(count);
            }
            write_framed_report(&field, cap, &mut report, &mut verbatim_cache, &mut output)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(bytes: &[u8], cap: u32) -> Vec<u8> {
        let mut request = (bytes.len() as u32).to_be_bytes().to_vec();
        request.extend(cap.to_be_bytes());
        request.extend(bytes);
        request
    }

    #[test]
    fn batch_returns_individually_framed_ordinary_reports() {
        let cases: &[(&[u8], u32)] = &[(b"", 0), ("aé\n\0".as_bytes(), 2), (b"last", 4)];
        let mut requests = Vec::new();
        let mut expected = Vec::new();
        for &(bytes, cap) in cases {
            requests.extend(frame(bytes, cap));
            let mut report = Vec::new();
            write_preview(bytes, &mut report, cap as usize).unwrap();
            expected.extend((report.len() as u32).to_be_bytes());
            expected.extend(report);
        }
        let mut output = Vec::new();
        write_batch(requests.as_slice(), &mut output).unwrap();
        assert_eq!(output, expected);
    }

    #[test]
    fn batch_retries_an_interrupted_read_at_every_frame_offset() {
        struct InterruptOnce<'a> {
            bytes: &'a [u8],
            offset: usize,
            interrupt_at: Option<usize>,
        }

        impl io::Read for InterruptOnce<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.interrupt_at == Some(self.offset) {
                    self.interrupt_at = None;
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let limit = buf.len().min(1);
                let count = self.bytes.read(&mut buf[..limit])?;
                self.offset += count;
                Ok(count)
            }
        }

        let mut requests = frame(b"ok", 1);
        requests.extend(frame("aé".as_bytes(), 2));
        let mut expected = Vec::new();
        for report in [
            "preview=\"o\"\noriginal_bytes=2\ntruncated=true\n",
            "preview=\"a\"\noriginal_bytes=3\ntruncated=true\n",
        ] {
            expected.extend((report.len() as u32).to_be_bytes());
            expected.extend(report.as_bytes());
        }
        for offset in 0..=requests.len() {
            let mut reader = InterruptOnce {
                bytes: &requests,
                offset: 0,
                interrupt_at: Some(offset),
            };
            let mut output = Vec::new();
            let mut fragments = io::BufReader::with_capacity(1, &mut reader);
            write_batch(&mut fragments, &mut output).unwrap();
            assert_eq!(reader.interrupt_at, None, "missed offset {offset}");
            assert_eq!(output, expected, "incorrect frames at offset {offset}");
        }
    }

    #[test]
    fn batch_rejects_partial_oversized_and_invalid_fields_before_responding() {
        let mut oversized = ((MAX_INPUT_BYTES + 1) as u32).to_be_bytes().to_vec();
        oversized.extend(0_u32.to_be_bytes());
        for (bad, kind) in [
            (vec![0], io::ErrorKind::UnexpectedEof),
            (frame(b"ab", 0)[..6].to_vec(), io::ErrorKind::UnexpectedEof),
            (frame(b"ab", 0)[..9].to_vec(), io::ErrorKind::UnexpectedEof),
            (oversized, io::ErrorKind::InvalidData),
            (frame(b"a\xff", 0), io::ErrorKind::InvalidData),
        ] {
            let mut requests = frame(b"ok", 1);
            let mut first = Vec::new();
            write_batch(requests.as_slice(), &mut first).unwrap();
            requests.extend(bad);
            let mut actual = Vec::new();
            let error = write_batch(requests.as_slice(), &mut actual).unwrap_err();
            assert_eq!(error.kind(), kind);
            assert_eq!(actual, first);
        }
    }

    #[test]
    fn renders_a_short_diagnostic_with_escaped_controls() {
        let mut output = Vec::new();

        write_preview(
            "error: café\n\u{1b}".as_bytes(),
            &mut output,
            DEFAULT_PREVIEW_BYTES,
        )
        .unwrap();

        assert_eq!(
            String::from_utf8(output).unwrap(),
            "preview=\"error: café\\n\\u{1b}\"\noriginal_bytes=14\ntruncated=false\n",
        );
    }

    #[test]
    fn debug_quoting_retains_or_expands_every_utf8_scalar() {
        use std::fmt::Write;

        let mut quoted = String::new();
        let mut utf8 = [0; 4];
        for scalar in (0..=char::MAX as u32).filter_map(char::from_u32) {
            let text = scalar.encode_utf8(&mut utf8);
            quoted.clear();
            write!(quoted, "{text:?}").unwrap();
            assert!(quoted.len() >= text.len() + 2, "scalar {scalar:?}");
        }
    }

    #[test]
    fn retains_an_exact_fit() {
        let input = "a".repeat(DEFAULT_PREVIEW_BYTES);
        let mut output = Vec::new();

        write_preview(input.as_bytes(), &mut output, DEFAULT_PREVIEW_BYTES).unwrap();

        assert_eq!(
            String::from_utf8(output).unwrap(),
            format!(
                "preview=\"{input}\"\noriginal_bytes={DEFAULT_PREVIEW_BYTES}\ntruncated=false\n"
            ),
        );
    }

    #[test]
    fn omits_a_scalar_straddling_the_preview_limit() {
        let prefix = "a".repeat(DEFAULT_PREVIEW_BYTES - 1);
        let input = format!("{prefix}é");
        let mut output = Vec::new();

        write_preview(input.as_bytes(), &mut output, DEFAULT_PREVIEW_BYTES).unwrap();

        assert_eq!(
            String::from_utf8(output).unwrap(),
            format!(
                "preview=\"{prefix}\"\noriginal_bytes={}\ntruncated=true\n",
                DEFAULT_PREVIEW_BYTES + 1,
            ),
        );
    }

    #[test]
    fn fragmented_batch_delivers_complete_fields_before_a_late_utf8_error() {
        let mut large = vec![b'a'; MAX_INPUT_BYTES];
        let mut requests = frame(&large, 3);
        requests.extend(frame("β".as_bytes(), 2));
        large[MAX_INPUT_BYTES - 1] = 0xff;
        requests.extend(frame(&large, 0));
        let input = io::BufReader::with_capacity(8192, requests.as_slice());

        let mut actual = Vec::new();
        let error = write_batch(input, &mut actual).unwrap_err();

        let first = format!("preview=\"aaa\"\noriginal_bytes={MAX_INPUT_BYTES}\ntruncated=true\n");
        let second = "preview=\"β\"\noriginal_bytes=2\ntruncated=false\n";
        let mut expected = Vec::new();
        for report in [first.as_str(), second] {
            expected.extend((report.len() as u32).to_be_bytes());
            expected.extend(report.as_bytes());
        }
        assert_eq!(actual, expected);
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            error.to_string(),
            format!("invalid UTF-8 at byte offset {}", MAX_INPUT_BYTES - 1)
        );
    }

    #[test]
    fn rejects_an_invalid_byte_past_the_preview_limit() {
        let offset = DEFAULT_PREVIEW_BYTES + 1;
        let mut input = vec![b'a'; offset];
        input.push(0xff);
        let mut output = Vec::new();

        let error =
            write_preview(input.as_slice(), &mut output, DEFAULT_PREVIEW_BYTES).unwrap_err();

        assert_eq!(
            error.to_string(),
            format!("invalid UTF-8 at byte offset {offset}")
        );
        assert!(output.is_empty());
    }

    #[test]
    fn accepts_input_at_the_size_limit() {
        let input = vec![b'a'; MAX_INPUT_BYTES];
        let mut output = Vec::new();

        write_preview(input.as_slice(), &mut output, DEFAULT_PREVIEW_BYTES).unwrap();

        assert!(
            output.ends_with(
                format!("original_bytes={MAX_INPUT_BYTES}\ntruncated=true\n").as_bytes()
            )
        );
    }

    #[test]
    fn rejects_input_over_the_size_limit() {
        let input = vec![b'a'; MAX_INPUT_BYTES + 2];
        let mut remaining = input.as_slice();
        let mut output = Vec::new();

        let error = write_preview(&mut remaining, &mut output, DEFAULT_PREVIEW_BYTES).unwrap_err();
        assert_eq!(remaining, b"a");

        assert_eq!(
            error.to_string(),
            format!("diagnostic exceeds the {MAX_INPUT_BYTES}-byte input limit"),
        );
        assert!(output.is_empty());
    }

    #[test]
    fn cli_help_and_invalid_arguments_do_not_consume_stdin() {
        for help_flag in ["--help", "-h"] {
            let mut remaining: &[u8] = b"pending\xff";
            let mut output = Vec::new();
            run_with_io(
                [OsString::from(help_flag)].into_iter(),
                &mut remaining,
                &mut output,
            )
            .unwrap();
            assert_eq!(
                String::from_utf8(output).unwrap(),
                format!("{USAGE}\n"),
                "flag {help_flag}"
            );
            assert_eq!(remaining, b"pending\xff", "flag {help_flag}");
        }

        for invalid_cap in ["-1", "", "abc", "999999999999999999999999999999"] {
            let mut remaining: &[u8] = b"pending\xff";
            let mut output = Vec::new();
            let error = run_with_io(
                [OsString::from("--max-bytes"), OsString::from(invalid_cap)].into_iter(),
                &mut remaining,
                &mut output,
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(
                error.to_string(),
                "--max-bytes requires a non-negative integer that fits usize"
            );
            assert!(output.is_empty());
            assert_eq!(remaining, b"pending\xff");
        }

        for bad_args in [
            vec!["--unknown"],
            vec!["--max-bytes"],
            vec!["--max-bytes", "4", "extra"],
            vec!["--batch", "extra"],
            vec!["--batch-size-bound", "extra"],
            vec!["--help", "extra"],
            vec!["-h", "extra"],
        ] {
            let mut remaining: &[u8] = b"pending\xff";
            let mut output = Vec::new();
            let error = run_with_io(
                bad_args.into_iter().map(OsString::from),
                &mut remaining,
                &mut output,
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(error.to_string(), USAGE);
            assert!(output.is_empty());
            assert_eq!(remaining, b"pending\xff");
        }
    }

    #[cfg(unix)]
    #[test]
    fn cli_rejects_non_utf8_max_bytes_without_consuming_stdin() {
        use std::os::unix::ffi::OsStringExt;

        let mut remaining: &[u8] = b"pending";
        let mut output = Vec::new();
        let error = run_with_io(
            [
                OsString::from("--max-bytes"),
                OsString::from_vec(vec![b'4', 0xff]),
            ]
            .into_iter(),
            &mut remaining,
            &mut output,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            error.to_string(),
            "--max-bytes requires a non-negative integer that fits usize"
        );
        assert!(output.is_empty());
        assert_eq!(remaining, b"pending");
    }

    #[test]
    fn cli_supports_signed_plus_zero_and_large_max_bytes() {
        let max_str = usize::MAX.to_string();
        let mut cases = vec![
            ("0", "café", "", true),
            ("+002", "café", "ca", true),
            ("4", "café", "caf", true),
            ("5", "café", "café", false),
            (max_str.as_str(), "café", "café", false),
        ];
        #[cfg(target_pointer_width = "64")]
        cases.push(("+4294967296", "café", "café", false));

        for (arg, input, expected_preview, expected_truncated) in cases {
            let mut output = Vec::new();
            run_with_io(
                [OsString::from("--max-bytes"), OsString::from(arg)].into_iter(),
                input.as_bytes(),
                &mut output,
            )
            .unwrap();
            assert_eq!(
                String::from_utf8(output).unwrap(),
                format!(
                    "preview={expected_preview:?}\noriginal_bytes={}\ntruncated={expected_truncated}\n",
                    input.len()
                ),
                "arg {arg}"
            );
        }
    }

    #[test]
    fn batch_and_batch_size_bound_handle_empty_zero_and_boundary_frames() {
        let max_field = vec![b'z'; MAX_INPUT_BYTES];
        let cases: &[(&[u8], u32)] = &[
            (b"", 0),
            (b"", u32::MAX),
            ("é".as_bytes(), 1),
            ("€".as_bytes(), 2),
            ("🦀".as_bytes(), 3),
            ("🦀".as_bytes(), 4),
            ("\0\x1b\u{202e}\u{10ffff}".as_bytes(), u32::MAX),
            (&max_field, 0),
            (&max_field, MAX_INPUT_BYTES as u32),
        ];

        let mut requests = Vec::new();
        for &(bytes, cap) in cases {
            requests.extend(frame(bytes, cap));
        }

        for flag in ["--batch", "--batch-size-bound"] {
            // Empty stream terminates cleanly with zero bytes written.
            let mut empty_out = Vec::new();
            run_with_io(
                [OsString::from(flag)].into_iter(),
                [].as_slice(),
                &mut empty_out,
            )
            .unwrap();
            assert!(empty_out.is_empty());

            let mut output = Vec::new();
            run_with_io(
                [OsString::from(flag)].into_iter(),
                requests.as_slice(),
                &mut output,
            )
            .unwrap();

            let mut cursor = output.as_slice();
            for &(bytes, cap) in cases {
                let len = u32::from_be_bytes(cursor[..4].try_into().unwrap()) as usize;
                let report = &cursor[4..4 + len];
                cursor = &cursor[4 + len..];

                // Verify the documented lower-bound contract and caller upper-bound contract.
                assert!(len > 0);
                assert!(
                    len <= 10 * bytes.len().min(cap as usize) + 128,
                    "report len {len} exceeded bound for field len {}, cap {cap}",
                    bytes.len()
                );
                if cap as usize >= bytes.len() {
                    assert!(
                        len >= bytes.len(),
                        "unframed report {len} shorter than full field {}",
                        bytes.len()
                    );
                }

                let mut single = Vec::new();
                write_preview(bytes, &mut single, cap as usize).unwrap();
                assert_eq!(report, single.as_slice());
            }
            assert!(cursor.is_empty());
        }
    }

    #[test]
    fn batch_rejects_every_truncated_header_and_declared_oversized_payload() {
        // Every partial header from 1 through 7 bytes must return UnexpectedEof.
        for header_len in 1..8 {
            let truncated = vec![0_u8; header_len];
            let mut output = Vec::new();
            let error = write_batch(truncated.as_slice(), &mut output).unwrap_err();
            assert_eq!(
                error.kind(),
                io::ErrorKind::UnexpectedEof,
                "header len {header_len}"
            );
            assert!(output.is_empty());
        }

        // Declared MAX_INPUT_BYTES payload that hits EOF after 1 byte must fail cleanly.
        let mut short_large = (MAX_INPUT_BYTES as u32).to_be_bytes().to_vec();
        short_large.extend(0_u32.to_be_bytes());
        short_large.push(b'a');
        let mut output = Vec::new();
        let error = write_batch(short_large.as_slice(), &mut output).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(error.to_string(), "incomplete batch field");
        assert!(output.is_empty());

        // Declared u32::MAX payload must be rejected immediately before reading payload.
        let mut huge = u32::MAX.to_be_bytes().to_vec();
        huge.extend(0_u32.to_be_bytes());
        let mut output = Vec::new();
        let error = write_batch(huge.as_slice(), &mut output).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            error.to_string(),
            format!("diagnostic exceeds the {MAX_INPUT_BYTES}-byte input limit")
        );
        assert!(output.is_empty());
    }

    #[test]
    fn fast_report_formatter_matches_std_debug_for_all_unicode_scalars_and_contexts() {
        let mut actual = Vec::new();
        let mut buf = String::new();
        let mut utf8 = [0_u8; 4];
        let mut cache = [0_u32; VERBATIM_CACHE_LEN];

        // Verify SWAR 8-byte plain-ASCII classifier for every byte in every lane,
        // plus multi-lane carry/borrow boundary pairs.
        for lane in 0..8 {
            for fill in [b' ', b'a', b'~'] {
                for byte in 0..=u8::MAX {
                    let mut word_bytes = [fill; 8];
                    word_bytes[lane] = byte;
                    let expected = (0x20..=0x7e).contains(&byte) && byte != b'"' && byte != b'\\';
                    assert_eq!(
                        all_plain_ascii_8(u64::from_ne_bytes(word_bytes)),
                        expected,
                        "lane {lane}, fill {fill:#x}, byte {byte:#x}"
                    );
                }
            }
        }
        for edge in [
            [0x7f, 0x00, b'a', b'a', b'a', b'a', b'a', b'a'],
            [0x1f, 0x20, b'a', b'a', b'a', b'a', b'a', b'a'],
            [0xff, 0x7f, b'a', b'a', b'a', b'a', b'a', b'a'],
            [0x20, 0x7e, 0x21, 0x23, 0x5b, 0x5d, 0x7d, 0x7e],
            [0x7f, 0x7f, 0x7f, 0x7f, 0x7f, 0x7f, 0x7f, 0x7f],
        ] {
            let expected = edge
                .iter()
                .all(|&b| (0x20..=0x7e).contains(&b) && b != b'"' && b != b'\\');
            assert_eq!(
                all_plain_ascii_8(u64::from_ne_bytes(edge)),
                expected,
                "edge {edge:x?}"
            );
        }

        // Exhaustively verify every Unicode scalar at index 0 and after plain/escaped ASCII.
        for scalar in (0..=char::MAX as u32).filter_map(char::from_u32) {
            let encoded = scalar.encode_utf8(&mut utf8);
            actual.clear();
            push_debug_str_inner(encoded, &mut actual, &mut cache).unwrap();
            let expected = format!("{encoded:?}");
            assert_eq!(
                actual.as_slice(),
                &expected.as_bytes()[1..expected.len() - 1],
                "index 0 mismatch for {scalar:?}"
            );

            // Check after plain ASCII and after an escaped ASCII byte for combining/non-ASCII edge cases.
            if !scalar.is_ascii() {
                for prefix in ['a', '\n'] {
                    buf.clear();
                    buf.push(prefix);
                    buf.push(scalar);
                    actual.clear();
                    push_debug_str_inner(&buf, &mut actual, &mut cache).unwrap();
                    let expected = format!("{buf:?}");
                    assert_eq!(
                        actual.as_slice(),
                        &expected.as_bytes()[1..expected.len() - 1],
                        "prefixed ({prefix:?}) mismatch for {scalar:?}"
                    );
                }
            }
        }

        // Check tricky multi-scalar transitions: combining marks, quotes, escapes, controls, ZWJ.
        let tricky = [
            "",
            "\u{0301}",
            "\u{0301}\u{0327}",
            "e\u{0301}\u{0327}",
            "\n\u{0301}\u{0327}x",
            "\"\u{0301}\\\u{0327}\0\u{0301}",
            "a\u{0301}\n\u{0327}\"\u{202e}\r\t'single'\\path\\🦀👨‍👩‍👧‍👦",
            "\x00\x01\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x1b\x1f !\"#$%&'()*+,-./~",
        ];
        for sample in tricky {
            actual.clear();
            write_report_to_sink(sample.as_bytes(), &mut actual, sample.len(), &mut cache).unwrap();
            let expected = format!(
                "preview={sample:?}\noriginal_bytes={}\ntruncated=false\n",
                sample.len()
            );
            assert_eq!(actual.as_slice(), expected.as_bytes(), "sample {sample:?}");
        }
    }

    #[test]
    fn verbatim_cache_collisions_and_combining_marks_match_std_debug() {
        let slot = |ch: char| {
            let code = ch as u32;
            ((code ^ (code >> 6)) as usize) & (VERBATIM_CACHE_LEN - 1)
        };

        // `'Î'` (U+00CE, verbatim) and `'\u{0301}'` (combining acute accent, escaped at index 0
        // and verbatim at index > 0) intentionally collide on the same 64-entry cache slot.
        assert_eq!(slot('Î'), slot('\u{0301}'));
        // Two distinct verbatim scalars colliding on the same cache slot (eviction check).
        assert_eq!(slot('é'), slot('\u{10e9}'));
        // Verbatim scalar colliding with a non-printable bidi/control scalar (`\u{202e}`).
        let bidi = '\u{202e}';
        let bidi_collider = (0x80_u32..=0x0500)
            .filter_map(char::from_u32)
            .find(|&ch| ch.escape_debug().len() == 1 && slot(ch) == slot(bidi))
            .expect("must find a verbatim scalar colliding with U+202E");
        assert_eq!(slot(bidi_collider), slot(bidi));

        // Build >100 distinct non-ASCII verbatim scalars to force complete cache saturation.
        let thrash: String = (0x00A1_u32..=0x0180)
            .filter_map(char::from_u32)
            .filter(|ch| ch.escape_debug().len() == 1)
            .collect();
        assert!(thrash.chars().count() > VERBATIM_CACHE_LEN);

        let frames: Vec<String> = vec![
            "Î".to_string(),
            "\u{0301}".to_string(),
            "a\u{0301}".to_string(),
            "\u{0301}\u{0301}".to_string(),
            "Î\u{0301}Î".to_string(),
            "\u{0301}Î\u{0301}".to_string(),
            "\n\u{0301}".to_string(),
            "\"\u{0301}".to_string(),
            "\\\u{0301}".to_string(),
            format!("é\u{10e9}é\u{10e9}{bidi_collider}{bidi}{bidi_collider}"),
            format!("{bidi}{bidi_collider}{bidi}"),
            format!("{thrash}\u{0301}{thrash}"),
            format!("\u{0301}{thrash}"),
        ];

        // Exercise both single-shot (`write_preview`) and cross-frame shared cache (`--batch`).
        let mut wire = Vec::new();
        let mut expected_wire = Vec::new();
        for text in &frames {
            let expected = format!(
                "preview={text:?}\noriginal_bytes={}\ntruncated=false\n",
                text.len()
            );
            let mut single = Vec::new();
            write_preview(text.as_bytes(), &mut single, text.len()).unwrap();
            assert_eq!(single, expected.as_bytes(), "single mismatch for {text:?}");

            wire.extend(frame(text.as_bytes(), text.len() as u32));
            expected_wire.extend((expected.len() as u32).to_be_bytes());
            expected_wire.extend(expected.as_bytes());
        }

        let mut batch_out = Vec::new();
        write_batch(wire.as_slice(), &mut batch_out).unwrap();
        assert_eq!(batch_out, expected_wire);
    }

    #[test]
    fn stack_writer_handles_exact_boundaries_escaped_overflow_and_write_errors() {
        // 1. Escaped outputs expanding 2x..10x well beyond SINGLE_SHOT_OUT_BUF_BYTES (4224 B).
        let overflow_samples: Vec<(String, usize)> = vec![
            ("\x1b".repeat(1024), 1024),       // 6,144 B escaped preview
            ("\x01".repeat(1024), 1024),       // 5,120 B escaped preview
            ("\n".repeat(2500), 2500),         // 5,000 B escaped preview
            ("\u{202e}".repeat(1024), 3072),   // 8,192 B escaped preview (3-byte -> 8 B)
            ("\u{10ffff}".repeat(1024), 4096), // 10,240 B escaped preview (4-byte -> 10 B)
            ("a".repeat(16_384), 16_384),      // single plain run >> 4224 B
        ];
        for (sample, cap) in overflow_samples {
            let expected = format!(
                "preview={sample:?}\noriginal_bytes={}\ntruncated=false\n",
                sample.len()
            );
            assert!(
                expected.len() > SINGLE_SHOT_OUT_BUF_BYTES,
                "test case must exceed stack buffer"
            );
            let mut out = Vec::new();
            write_preview(sample.as_bytes(), &mut out, cap).unwrap();
            assert_eq!(out, expected.as_bytes());
        }

        // 2. Exact total output lengths around SINGLE_SHOT_OUT_BUF_BYTES (4223, 4224, 4225)
        //    and single plain run sizes around 4224 (4223, 4224, 4225).
        // Metadata for 4-digit length: `preview=""\noriginal_bytes=XXXX\ntruncated=false\n` = 47 B.
        for plain_len in [
            SINGLE_SHOT_OUT_BUF_BYTES - 48,
            SINGLE_SHOT_OUT_BUF_BYTES - 47,
            SINGLE_SHOT_OUT_BUF_BYTES - 46,
            SINGLE_SHOT_OUT_BUF_BYTES - 1,
            SINGLE_SHOT_OUT_BUF_BYTES,
            SINGLE_SHOT_OUT_BUF_BYTES + 1,
        ] {
            let sample = "a".repeat(plain_len);
            let expected =
                format!("preview={sample:?}\noriginal_bytes={plain_len}\ntruncated=false\n");
            let mut out = Vec::new();
            write_preview(sample.as_bytes(), &mut out, plain_len).unwrap();
            assert_eq!(out, expected.as_bytes(), "plain_len={plain_len}");
        }

        // 3. Propagate underlying Write errors during overflow flush, direct write, and
        //    inside StripPrefixedQuotes (after-start combining mark / non-printable scalar).
        struct FailAfter {
            budget: usize,
        }
        impl Write for FailAfter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if self.budget == 0 {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, "sink full"));
                }
                let take = buf.len().min(self.budget);
                self.budget -= take;
                Ok(take)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let escaped_overflow = "\x1b".repeat(1024);
        let err = write_preview(
            escaped_overflow.as_bytes(),
            FailAfter { budget: 100 },
            escaped_overflow.len(),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);

        // Trigger StripPrefixedQuotes error propagation mid-overflow (`a` + many `\u{202e}`).
        let bidi_overflow = format!("a{}", "\u{202e}".repeat(700));
        let err_bidi = write_preview(
            bidi_overflow.as_bytes(),
            FailAfter { budget: 500 },
            bidi_overflow.len(),
        )
        .unwrap_err();
        assert_eq!(err_bidi.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn batch_and_batch_size_bound_adversarial_edge_cases() {
        // `--batch-size-bound 0` is an invalid extra CLI argument and must not consume stdin.
        let mut remaining: &[u8] = b"untouched\xff";
        let mut out = Vec::new();
        let err = run_with_io(
            [OsString::from("--batch-size-bound"), OsString::from("0")].into_iter(),
            &mut remaining,
            &mut out,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(err.to_string(), USAGE);
        assert!(out.is_empty());
        assert_eq!(remaining, b"untouched\xff");

        for flag in ["--batch", "--batch-size-bound"] {
            // 1. Exact MAX_INPUT_BYTES (1_048_576) accepted vs MAX_INPUT_BYTES + 1 rejected.
            let exact_max = vec![b'x'; MAX_INPUT_BYTES];
            let wire_max = frame(&exact_max, 0);
            let mut out_max = Vec::new();
            run_with_io(
                [OsString::from(flag)].into_iter(),
                wire_max.as_slice(),
                &mut out_max,
            )
            .unwrap();
            let report_len = u32::from_be_bytes(out_max[..4].try_into().unwrap()) as usize;
            assert_eq!(
                &out_max[4..4 + report_len],
                format!("preview=\"\"\noriginal_bytes={MAX_INPUT_BYTES}\ntruncated=true\n")
                    .as_bytes()
            );

            let mut over_one = ((MAX_INPUT_BYTES + 1) as u32).to_be_bytes().to_vec();
            over_one.extend(u32::MAX.to_be_bytes());
            let mut out_over = Vec::new();
            let err_over = run_with_io(
                [OsString::from(flag)].into_iter(),
                over_one.as_slice(),
                &mut out_over,
            )
            .unwrap_err();
            assert_eq!(err_over.kind(), io::ErrorKind::InvalidData);
            assert!(out_over.is_empty());

            // 2. Trailing garbage after a valid frame: valid frame is flushed first, then error.
            let valid_frame = frame("café".as_bytes(), 3);
            let mut expected_first = Vec::new();
            write_batch(valid_frame.as_slice(), &mut expected_first).unwrap();

            for (garbage, expected_kind) in [
                (vec![0x01], io::ErrorKind::UnexpectedEof),
                (
                    vec![0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00],
                    io::ErrorKind::UnexpectedEof,
                ),
                (
                    [u32::MAX.to_be_bytes(), 0_u32.to_be_bytes()].concat(),
                    io::ErrorKind::InvalidData,
                ),
                (
                    [10_u32.to_be_bytes(), 4_u32.to_be_bytes()]
                        .concat()
                        .into_iter()
                        .chain(*b"short")
                        .collect::<Vec<u8>>(),
                    io::ErrorKind::UnexpectedEof,
                ),
                (frame(b"\xffinvalid", 0), io::ErrorKind::InvalidData),
            ] {
                let mut stream = valid_frame.clone();
                stream.extend_from_slice(&garbage);
                // Test both unfragmented slice and tiny-buffer fragmented BufReader.
                for buf_cap in [0_usize, 5] {
                    let mut actual = Vec::new();
                    let err = if buf_cap == 0 {
                        run_with_io(
                            [OsString::from(flag)].into_iter(),
                            stream.as_slice(),
                            &mut actual,
                        )
                        .unwrap_err()
                    } else {
                        let reader = io::BufReader::with_capacity(buf_cap, stream.as_slice());
                        run_with_io([OsString::from(flag)].into_iter(), reader, &mut actual)
                            .unwrap_err()
                    };
                    assert_eq!(err.kind(), expected_kind, "flag={flag}, buf_cap={buf_cap}");
                    assert_eq!(actual, expected_first, "flag={flag}, buf_cap={buf_cap}");
                }
            }

            // 3. Tiny cap budgets (0, 1, 2, 3) and u32::MAX on multi-byte & control inputs.
            let tiny_cases: &[(&[u8], u32)] = &[
                (b"a", 0),
                (b"a", 1),
                ("\x00\x1b".as_bytes(), 0),
                ("\x00\x1b".as_bytes(), 1),
                ("\x00\x1b".as_bytes(), 2),
                ("\u{0301}".as_bytes(), 0),
                ("\u{0301}".as_bytes(), 1),
                ("\u{0301}".as_bytes(), 2),
                ("\u{0301}".as_bytes(), u32::MAX),
                ("🦀".as_bytes(), 0),
                ("🦀".as_bytes(), 1),
                ("🦀".as_bytes(), 2),
                ("🦀".as_bytes(), 3),
                ("🦀".as_bytes(), 4),
                ("🦀".as_bytes(), u32::MAX),
            ];
            let mut tiny_wire = Vec::new();
            for &(payload, cap) in tiny_cases {
                tiny_wire.extend(frame(payload, cap));
            }
            let mut tiny_out = Vec::new();
            run_with_io(
                [OsString::from(flag)].into_iter(),
                tiny_wire.as_slice(),
                &mut tiny_out,
            )
            .unwrap();
            let mut cursor = tiny_out.as_slice();
            for &(payload, cap) in tiny_cases {
                let len = u32::from_be_bytes(cursor[..4].try_into().unwrap()) as usize;
                let report = &cursor[4..4 + len];
                cursor = &cursor[4 + len..];
                if cap as usize >= payload.len() {
                    assert!(len >= payload.len());
                }
                let mut single = Vec::new();
                write_preview(payload, &mut single, cap as usize).unwrap();
                assert_eq!(report, single.as_slice());
            }
            assert!(cursor.is_empty());
        }
    }
}

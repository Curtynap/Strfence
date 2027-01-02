//! The cases. rustfmt skips this file, which would get twice as long.
//!
//! A name with `/std` does the same with the standard library. Use the library only inside
//! the functions of `GROUPS`: `speed.py` leaves out those that an older library cannot build.

use std::ffi::CString;
use std::fmt::{self, Write as _};
use std::{hint::black_box, iter, mem::MaybeUninit, ptr::null_mut, str};

use super::{Group, Text, cut};
use strfence_ffi as ffi;

const PLAIN: Text = ("plain", "the quick brown fox jumps over the lazy dog ");
const UNICODE: Text = ("unicode", "Größe 👍 世界: naïve café! ");
const ESCAPES: Text = ("escapes", "{\"dir\": \"C:\\tmp\", \"html\": \"<b>'x' & y</b>\"},\n\u{1b}[1m");
const NULS: Text = ("nuls", "one field\0and another\0the third one\0");
const MARKDOWN: Text = ("markdown", "Run this:\n\n```sh\nmake all\nmake test TARGET=release\n```\n\n\
    - a list item with `code` and a [link](https://example.com)\n- and *another* item\n\n\
    ## A heading\n\nA paragraph of plain words that explains what the code above does.\n\n");

/// Bytes in a chunk, and in one read from a stream.
const CHUNK: usize = 16;
const READ: usize = 1000;

/// Calls a C function with null for the error details, and returns the result it fills in.
macro_rules! c {
    ($function:ident($($argument:expr),*)) => {{
        let mut result = Default::default();
        // SAFETY: Each pointer comes from a slice, and the length of that slice follows it.
        ok(unsafe { ffi::$function($($argument,)* &raw mut result, null_mut()) });
        result
    }};
}

pub const GROUPS: &[Group] = &[
    (&[PLAIN, UNICODE], &[
        ("truncate_str", |t, out| strfence::truncate_str(t, out.len()).text().len()),
        ("truncate_utf8", |t, out| strfence::truncate_utf8(t.as_bytes(), out.len()).unwrap().text().len()),
        ("truncate_utf8/std", |t, out| cut(str::from_utf8(t.as_bytes()).unwrap(), out.len()).len()),
        ("strfence_truncate_utf8", |t, out|
            c!(strfence_truncate_utf8(t.as_ptr(), t.len(), out.len())).retained_len),
    ]),
    (&[PLAIN, UNICODE], &[
        ("clamp_str_chars", |t, out| strfence::clamp_str_chars(t, out.len()).text().len()),
        ("clamp_str_chars/std", |t, out| length(t.chars().take(out.len()).collect())),
        ("clamp_utf8_chars", |t, out|
            strfence::clamp_utf8_chars(t.as_bytes(), out.len()).unwrap().text().len()),
    ]),
    (&[PLAIN, UNICODE], &[
        ("clamp_str_utf16", |t, out| strfence::utf16::clamp_str_utf16(t, out.len()).text().len()),
        ("clamp_str_utf16/std", |t, out| {
            let mut units = 0;
            let fits = |c: &char| { units += c.len_utf16(); units <= out.len() };
            t.chars().take_while(fits).map(char::len_utf8).sum()
        }),
        ("strfence_utf16_clamp", |t, out|
            c!(strfence_utf16_clamp(t.as_ptr(), t.len(), out.len())).retained_len),
    ]),
    (&[PLAIN, UNICODE], &[
        ("utf16_len", |t, _| strfence::utf16::utf16_len(t)),
        ("utf16_len/std", |t, _| t.encode_utf16().count()),
    ]),
    (&[PLAIN, UNICODE], &[
        ("clamp_str_words", |t, out| strfence::preview::clamp_str_words(t, out.len()).text().len()),
        ("clamp_str_words/std", |t, out| cut(t, out.len() + 1).rfind(char::is_whitespace).unwrap()),
    ]),
    (&[MARKDOWN], &[
        ("clamp_str_lines", |t, out| strfence::preview::clamp_str_lines(t, out.len()).text().len()),
        ("clamp_str_lines/std", |t, out| cut(t, out.len() + 1).rfind('\n').unwrap()),
    ]),
    // The limit is one line of the short text, and about half of the long one.
    (&[MARKDOWN], &[
        ("clamp_str_max_lines", |t, out|
            strfence::preview::clamp_str_max_lines(t, out.len() / 15, t.len()).text().len()),
        ("clamp_str_max_lines/std", |t, out|
            t.split_inclusive('\n').take(out.len() / 15).map(str::len).sum::<usize>() - 1),
    ]),
    (&[MARKDOWN], &[
        ("clamp_str_markdown", |t, out|
            strfence::markdown::clamp_str_markdown(t, out.len()).write_into(out).unwrap()),
        ("clamp_str_markdown/std", |t, out| copy(&t[..cut(t, out.len()).rfind("\n\n").unwrap()], out)),
        ("strfence_markdown_write_into", |t, out|
            c!(strfence_markdown_write_into(out.as_mut_ptr(), out.len(), t.as_ptr(), t.len())).rendered_len),
    ]),
    (&[MARKDOWN], &[
        ("chunk_str_markdown", |t, out| {
            let chunks = strfence::markdown::chunk_str_markdown(t, out.len().min(256)).unwrap();
            chunks.map(|chunk| chunk.write_into(out).map_or(0, |_| chunk.body().len())).sum()
        }),
        ("strfence_markdown_chunker_next", |t, out| {
            let (mut chunker, mut chunk) = (MaybeUninit::uninit(), ffi::StrfenceMarkdownChunk::default());
            let (chunker, to, size, mut found) = (chunker.as_mut_ptr(), out.as_mut_ptr(), out.len(), true);
            // SAFETY: The first call fills in the chunker, and `t` outlives it.
            unsafe {
                ok(ffi::strfence_markdown_chunker_init(chunker, t.as_ptr(), t.len(), size.min(256), null_mut()));
                while found {
                    let (chunk, found) = (&raw mut chunk, &raw mut found);
                    ok(ffi::strfence_markdown_chunker_next(chunker, to, size, chunk, found));
                }
            }
            chunk.offset
        }),
    ]),
    (&[UNICODE], &[
        ("chunk_str", |t, _| strfence::chunk_str(t, CHUNK).unwrap().map(black_box).count()),
        ("chunk_str/std", |t, _| {
            let mut rest = t;
            iter::from_fn(|| {
                let chunk = black_box(cut(rest, CHUNK));
                rest = &rest[chunk.len()..];
                (!chunk.is_empty()).then_some(chunk)
            }).count()
        }),
        ("strfence_chunk_cursor_next", |t, _| {
            let (mut cursor, mut span) = (MaybeUninit::uninit(), MaybeUninit::uninit());
            let (cursor, span, mut count, mut found) = (cursor.as_mut_ptr(), span.as_mut_ptr(), 0, true);
            // SAFETY: The first call fills in the cursor, and `t` outlives it.
            unsafe {
                ok(ffi::strfence_chunk_utf8_init(cursor, t.as_ptr(), t.len(), CHUNK, null_mut()));
                while found {
                    ok(ffi::strfence_chunk_cursor_next(cursor, span, &raw mut found));
                    count += usize::from(found);
                }
            }
            count
        }),
        ("StreamChunker", |t, _| {
            let (mut buffer, mut count) = ([0; CHUNK], 0);
            let mut emit = |chunk: &str| count += usize::from(!black_box(chunk).is_empty());
            let mut stream = strfence::stream::StreamChunker::new(&mut buffer).unwrap();
            t.as_bytes().chunks(READ).for_each(|read| stream.push(read, &mut emit).unwrap());
            stream.finish(&mut emit).unwrap();
            count
        }),
    ]),
    (&[PLAIN, UNICODE], &[
        ("Utf8StreamValidator", |t, _| {
            let mut stream = strfence::stream::Utf8StreamValidator::new();
            t.as_bytes().chunks(READ).for_each(|read| stream.push(read).unwrap());
            usize::try_from(stream.finish().unwrap()).unwrap()
        }),
        ("Utf8StreamValidator/std", |t, _| length(collect(t))),
    ]),
    (&[UNICODE], &[
        ("StreamClamper", |t, out| {
            let mut stream = strfence::stream::StreamClamper::new(out);
            t.as_bytes().chunks(READ).for_each(|read| stream.push(read).unwrap());
            stream.finish().unwrap().text().len()
        }),
        ("StreamClamper/std", |t, out| copy(cut(&collect(t), out.len()), out)),
        ("strfence_stream_clamper_push", |t, out| {
            let mut stream = MaybeUninit::uninit();
            let (stream, mut result) = (stream.as_mut_ptr(), ffi::StrfenceStreamClampResult::default());
            // SAFETY: The first call fills in the stream, and `out` outlives it.
            unsafe {
                ok(ffi::strfence_stream_clamper_init(stream, out.as_mut_ptr(), out.len()));
                for read in t.as_bytes().chunks(READ) {
                    ok(ffi::strfence_stream_clamper_push(stream, read.as_ptr(), read.len(), null_mut()));
                }
                ok(ffi::strfence_stream_clamper_finish(stream, &raw mut result, null_mut()));
                ffi::strfence_stream_clamper_deinit(stream);
            }
            result.retained_len
        }),
        ("clamp_reader", |t, out|
            copy(strfence::stream::clamp_reader(t.as_bytes(), out.len(), None).unwrap().text(), out)),
    ]),
    (&[PLAIN, ESCAPES], &[
        ("write_json_escaped_into", |t, out|
            strfence::json::write_json_escaped_into(out, t).written_bytes()),
        ("write_json_escaped_into/std", |t, out| escape_then_cut(t, out, |c, all| match c {
            '"' => all.push_str("\\\""),
            '\\' => all.push_str("\\\\"),
            '\n' => all.push_str("\\n"),
            '\0'..' ' => write!(all, "\\u{:04x}", u32::from(c)).unwrap(),
            _ => all.push(c),
        })),
        ("BoundedJsonWriter", |t, out| {
            let mut writer = strfence::stream_encode::BoundedJsonWriter::new(out);
            writer.write_str(t).map(|()| writer.finish().text().len()).unwrap()
        }),
        ("strfence_json_write_into", |t, out|
            c!(strfence_json_write_into(out.as_mut_ptr(), out.len(), t.as_ptr(), t.len())).written_bytes),
    ]),
    (&[ESCAPES], &[
        ("write_json_escaped", |t, _| written(t, |all| strfence::json::write_json_escaped(all, t))),
        ("json_escaped_len", |t, _| strfence::json::json_escaped_len(t)),
    ]),
    (&[PLAIN, UNICODE], &[
        ("write_percent_encoded_into", |t, out|
            strfence::url::write_percent_encoded_into(out, t).written_bytes()),
        ("write_percent_encoded_into/std", |t, out| escape_then_cut(t, out, |c, all| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '.' | '_' | '~' => all.push(c),
            _ => c.encode_utf8(&mut [0; 4]).bytes().for_each(|b| write!(all, "%{b:02X}").unwrap()),
        })),
        ("BoundedUrlWriter", |t, out| {
            let mut writer = strfence::stream_encode::BoundedUrlWriter::new(out);
            writer.write_str(t).map(|()| writer.finish().text().len()).unwrap()
        }),
    ]),
    (&[UNICODE], &[
        ("write_percent_encoded", |t, _| written(t, |all| strfence::url::write_percent_encoded(all, t))),
        ("percent_encoded_len", |t, _| strfence::url::percent_encoded_len(t)),
    ]),
    (&[PLAIN, ESCAPES], &[
        ("write_xml_escaped_into", |t, out| strfence::xml::write_xml_escaped_into(out, t).written_bytes()),
        ("BoundedXmlWriter", |t, out| {
            let mut writer = strfence::stream_encode::BoundedXmlWriter::new(out);
            writer.write_str(t).map(|()| writer.finish().text().len()).unwrap()
        }),
    ]),
    (&[PLAIN, ESCAPES], &[
        ("write_xml_escaped", |t, _| written(t, |all| strfence::xml::write_xml_escaped(all, t))),
        ("write_xml_escaped/std", |t, _| {
            let names = [('&', "&amp;"), ('<', "&lt;"), ('>', "&gt;"), ('"', "&quot;"), ('\'', "&#39;")];
            length(names.iter().fold(t.to_owned(), |all, (c, name)| all.replace(*c, name)))
        }),
        ("xml_escaped_len", |t, _| strfence::xml::xml_escaped_len(t)),
    ]),
    (&[PLAIN, ESCAPES], &[
        ("write_csv_field_into", |t, out| strfence::csv::write_csv_field_into(out, t).written_bytes()),
        ("write_csv_field_into/std", |t, out| {
            let quote = usize::from(t.contains([',', '"', '\r', '\n']));
            let inside = quote..out.len() - quote;
            out.fill(b'"');
            quote * 2 + escape_then_cut(t, &mut out[inside], |c, all| {
                if c == '"' { all.push_str("\"\""); } else { all.push(c); }
            })
        }),
    ]),
    (&[PLAIN, ESCAPES], &[
        ("write_csv_field", |t, _| written(t, |all| strfence::csv::write_csv_field(all, t))),
        ("write_csv_field/std", |t, _| {
            let quote = t.contains([',', '"', '\r', '\n']);
            length(if quote { format!("\"{}\"", t.replace('"', "\"\"")) } else { t.to_owned() })
        }),
        ("csv_field_len", |t, _| strfence::csv::csv_field_len(t)),
    ]),
    (&[UNICODE], &[
        ("write_cstr_prefix", |t, out| strfence::cstr::write_cstr_prefix(out, t).written_bytes()),
        ("write_cstr_prefix/std", |t, out|
            copy(CString::new(cut(t, out.len() - 1)).unwrap().to_bytes_with_nul(), out) - 1),
        ("strfence_cstr_write_prefix", |t, out|
            c!(strfence_cstr_write_prefix(out.as_mut_ptr(), out.len(), t.as_ptr(), t.len())).written_bytes),
    ]),
    (&[PLAIN, NULS], &[
        ("write_nul_sanitized", |t, out| strfence::cstr::write_nul_sanitized(out, t, true).written_bytes()),
        ("write_nul_sanitized/std", |t, out| copy(cut(&t.replace('\0', "\u{FFFD}"), out.len() - 1), out)),
        ("BoundedCStrWriter", |t, out| {
            let mut writer = strfence::stream_encode::BoundedCStrWriter::nul_sanitized(out);
            writer.write_str(t).map(|()| writer.finish().text().len()).unwrap()
        }),
    ]),
    (&[UNICODE], &[
        ("BoundedWriter", |t, out| {
            let mut writer = strfence::writer::BoundedWriter::with_suffix(out, "...");
            write!(writer, "error {}: {t}", 7).unwrap();
            writer.finish().text().len()
        }),
        ("BoundedWriter/std", |t, out| {
            let mut all = format!("error {}: {t}", 7);
            all.truncate(cut(&all, out.len() - 3).len());
            copy(all + "...", out)
        }),
    ]),
    // There is nothing to find in these texts, so every function reads all of them.
    (&[PLAIN, UNICODE], &[
        ("first_bidi_control", |t, _|
            strfence::hygiene::first_bidi_control(t).map_or(t.len(), |found| found.0)),
        ("first_bidi_control/std", |t, _| t.find(strfence::hygiene::BIDI_CONTROLS).unwrap_or(t.len())),
        ("first_unsafe_display_control", |t, _|
            strfence::hygiene::first_unsafe_display_control(t).map_or(t.len(), |found| found.0)),
        ("first_line_separator_control", |t, _|
            strfence::hygiene::first_line_separator_control(t).map_or(t.len(), |found| found.0)),
        ("first_bare_cr", |t, _| strfence::hygiene::first_bare_cr(t).unwrap_or(t.len())),
        ("strfence_hygiene_contains_unsafe_display_control", |t, _| {
            let found: bool = c!(strfence_hygiene_contains_unsafe_display_control(t.as_ptr(), t.len()));
            if found { 0 } else { t.len() }
        }),
    ]),
];

fn ok(status: ffi::StrfenceStatus) {
    assert_eq!(status, ffi::StrfenceStatus::Ok);
}

fn copy(text: impl AsRef<[u8]>, out: &mut [u8]) -> usize {
    let text = text.as_ref();
    out[..text.len()].copy_from_slice(text);
    text.len()
}

/// Keeps the compiler from leaving out a string of which only the length is used.
fn length(text: String) -> usize {
    black_box(text).len()
}

/// Reads a whole stream before it checks the text.
fn collect(text: &str) -> String {
    let mut all = Vec::new();
    text.as_bytes().chunks(READ).for_each(|read| all.extend_from_slice(read));
    String::from_utf8(all).unwrap()
}

/// Escapes all of `text`, then cuts after the last character that fits.
fn escape_then_cut(text: &str, out: &mut [u8], escape: impl Fn(char, &mut String)) -> usize {
    let (mut all, mut end) = (String::new(), 0);
    for c in text.chars() {
        escape(c, &mut all);
        if all.len() <= out.len() { end = all.len(); }
    }
    copy(&all[..end], out)
}

/// Writes all of `text` to a string with enough room, and returns the length.
fn written(text: &str, write: impl Fn(&mut String) -> fmt::Result) -> usize {
    let mut all = String::with_capacity(3 * text.len());
    write(&mut all).unwrap();
    length(all)
}

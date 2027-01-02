//! Shared cross-language test-vector schema for `tests/support/strfence-vectors.tsv`.
//!
//! Both the root crate's freshness test (`tests/vectors.rs`) and the C binding's
//! consumer (`bindings/c/tests/vectors_ffi.rs`) include this module by path, so
//! it must stay std-only and free of `strfence` calls. The generator that
//! derives every expected output from the public core API lives in
//! `tests/support/corpus.rs`, which only the root crate compiles. Every public
//! item and every field is read by both consumers; the C crate rejects unused
//! items under `-D warnings` because a `#[path]`-included module is private.

/// The schema block that leads the golden file; [`render`] emits it verbatim.
const SCHEMA: &str = "\
# strfence test vectors, schema v1 (tests/support/strfence-vectors.tsv)
#
# One record per line, TAB-separated, seven columns, LF newlines, no CR bytes:
#   op  input_hex  params  steps  expected  status  detail
# Lines starting with `#` are this schema; every other line is a record. The last
# schema line states how many records follow: a consumer that ran fewer, or that
# did not compare every cell of one, has not been verified against this file.
# - Hex is lowercase, two digits per byte, `-` for an empty byte string.
# - input_hex is the whole input of a single-call op and the concatenation of
#   every push/write payload of a script.
# - params is `-` or comma-separated key=value pairs. A value is a decimal
#   size, the token `max` (usize::MAX; used only where every value at or above
#   the input length gives the same output), `true`/`false`, or hex for keys
#   ending in `_hex` (always valid UTF-8; a suffix never contains NUL).
# - steps is `-` for a single-call op (and for a script whose constructor
#   alone fails), otherwise a comma-separated script over push:<hex> flush
#   finish recover write:<hex>: stream handles take push/flush/finish/recover
#   and incremental writers take write/finish. A validator, clamper or writer
#   consumes itself on finish, so a script over one ends with its finish; a
#   chunker script may continue after finish (every later call reports `err`,
#   and recover may still return text).
# - expected is key=value pairs joined by `;`, or `-` when a single call fails
#   (a script whose constructor alone fails is such a call). A script starts
#   with one bracketed result
#   per step joined by `>`: [a|b|c] lists what that step emitted, where an
#   element is a chunk in hex, `ok` (nothing emitted; the outcome is in the
#   final fields), or `err` (the step failed with this record's status and
#   detail; every later call on a failed or finished stream also reports
#   `err`). The final fields follow after `;`. Values are decimal,
#   `true`/`false`, hex for text, body and char, hex items joined by `|` for
#   chunks and bodies, or `true`/`false` joined by `|` for reopens and closes.
#   Every other key is the Rust accessor name; `text` is the bytes returned
#   or written (before any trailing NUL) and `total_bytes` is a handle's count
#   after its last push (equal to the value of a successful finish). Only the
#   keys an op produces are listed.
# - status is exactly one of the twelve strfence_status_name strings:
#   OK NULL_POINTER LENGTH_OVERFLOW INVALID_ARGUMENT INVALID_UTF8 ZERO_LIMIT
#   CHARACTER_TOO_WIDE BUFFER_TOO_SMALL OFFSET_OVERFLOW STREAM_FINISHED
#   INTERNAL_ERROR LIMIT_TOO_SMALL. This file is derived from the Rust core
#   through its public API, so it contains only OK, INVALID_UTF8, ZERO_LIMIT,
#   CHARACTER_TOO_WIDE, BUFFER_TOO_SMALL, STREAM_FINISHED and LIMIT_TOO_SMALL.
#   OFFSET_OVERFLOW is core-typed
#   (StreamChunkError::OffsetOverflow) but no public call can produce it.
#   NULL_POINTER, LENGTH_OVERFLOW, INVALID_ARGUMENT and INTERNAL_ERROR exist
#   only at the C boundary (bindings/c/tests/ffi_tests.rs and c_smoke.c cover
#   them); Python raises the builtin TypeError, BufferError, OverflowError or
#   ValueError for the same conditions. The vocabulary table is in
#   docs/architecture.md under Language bindings.
# - detail is `-` for OK, ZERO_LIMIT and STREAM_FINISHED;
#   `valid_up_to,error_len,is_incomplete` for INVALID_UTF8 (error_len is 0 when
#   is_incomplete is true); `offset,required,limit` for CHARACTER_TOO_WIDE and
#   LIMIT_TOO_SMALL; and `provided` for BUFFER_TOO_SMALL (a chunker buffer under 4 bytes; the
#   C-only strfence_stream_clamper_copy form carries no payload and is not in
#   this file).
#
# Rust has no retained-length accessor: the byte length of `text` is
# text().len() in Rust, retained_len in C result structs and, unless a suffix
# was applied, `end` on Python results.
#
# suffix_hex is the truncation suffix an op appends itself, copied as it is; `-`
# configures an empty one, which must change nothing. Such an op reports
# retained_prefix_bytes (raw input bytes retained, suffix excluded),
# written_bytes (bytes produced, suffix included) and suffix_applied.
# write_cstr_prefix_for_suffix, BoundedWriter and BoundedCStrWriter list all
# three in every record; the Rust BoundedCStrWriter names the first one
# retained_raw_bytes. BoundedJsonWriter, BoundedUrlWriter and BoundedXmlWriter
# list it as retained_raw_bytes, and add suffix_applied only to a record with a
# suffix_hex; StreamClamper adds all three only to such a record (there
# written_bytes is the byte length of `text`). Where suffix_applied is not
# listed, no suffix may be reported. `end` in Python and
# retained_prefix_bytes / retained_raw_bytes in C exclude an applied suffix;
# written_bytes and the C clamper's retained_len include it.
#
# Ops, params and expected keys. The clamp ops all list text, original_len,
# dropped_bytes and was_truncated; `->` marks the extra keys of an op.
#   truncate_utf8(max_bytes) clamp_utf8_for_suffix(max_bytes,suffix_bytes)
#   truncate_str(max_bytes) clamp_str_for_suffix(max_bytes,suffix_bytes)
#   clamp_str_chars(max_chars) clamp_str_chars_for_suffix(max_chars,suffix_chars)
#   clamp_utf8_chars(max_chars) clamp_utf8_chars_for_suffix(max_chars,suffix_chars)
#   clamp_str_lines(max_bytes) clamp_str_lines_for_suffix(max_bytes,suffix_bytes)
#   clamp_str_max_lines(max_lines,max_bytes) clamp_str_words(max_bytes)
#   clamp_utf8_max_lines_for_suffix(max_lines,max_bytes,suffix_bytes)
#   clamp_str_words_for_suffix(max_bytes,suffix_bytes)
#   clamp_utf8_until_nul(max_bytes) clamp_utf8_until_nul_plan(max_bytes)
#     -> stopped_at_nul
#   clamp_utf8_until_nul_for_suffix(max_bytes,suffix_bytes) -> stopped_at_nul
#   clamp_str_utf16(max_units) -> utf16_len
#   clamp_str_utf16_for_suffix(max_units,suffix_units) -> utf16_len
#   clamp_utf8_json_escaped(max_escaped_bytes) -> escaped_len
#   clamp_utf8_json_escaped_for_suffix(max_escaped_bytes,suffix_escaped_bytes) -> escaped_len
#   clamp_utf8_xml_escaped(max_escaped_bytes) -> escaped_len
#   clamp_utf8_xml_escaped_for_suffix(max_escaped_bytes,suffix_escaped_bytes) -> escaped_len
#   clamp_utf8_csv_field(max_encoded_bytes) -> encoded_len,needs_quoting
#   clamp_utf8_csv_field_for_suffix(max_encoded_bytes,suffix_bytes) -> encoded_len,needs_quoting
#   clamp_utf8_percent_encoded(max_encoded_bytes) -> encoded_len
#   clamp_utf8_percent_encoded_for_suffix(max_encoded_bytes,suffix_encoded_bytes) -> encoded_len
#   clamp_utf8_nul_sanitized(max_bytes) -> sanitized_len,had_nul
#   clamp_utf8_nul_sanitized_for_suffix(max_bytes,suffix_bytes) -> sanitized_len,had_nul
# Markdown, where text is the rendered output: the body and what was added to it.
#   clamp_str_markdown(max_bytes) clamp_str_markdown_for_suffix(max_bytes,suffix_bytes)
#   clamp_utf8_markdown(max_bytes) clamp_utf8_markdown_for_suffix(max_bytes,suffix_bytes)
#     -> body,rendered_len,closes_fence, next to the keys of the clamp ops
#   chunk_str_markdown(max_bytes) chunk_utf8_markdown(max_bytes) -> chunks,bodies,reopens,closes
#     with one item per chunk: its text, body, reopens_fence and closes_fence. Its
#     offset is the length of the bodies before it, and its rendered_len that of its text.
# Scalars and lists:
#   floor_char_boundary(index) -> boundary   chunk_utf8(max_bytes) -> chunks
#   utf16_len -> utf16_len   json_escaped_len -> escaped_len
#   xml_escaped_len -> escaped_len   csv_field_len -> encoded_len
#   percent_encoded_len -> encoded_len   needs_csv_quoting -> needs_quoting
# Writers into a dst of dst_len bytes (text is dst[..written_bytes]):
#   write_json_escaped_into(dst_len) -> written_bytes,raw_prefix_len,original_len,dropped_bytes,was_truncated
#   write_xml_escaped_into(dst_len) -> same keys as write_json_escaped_into
#   write_percent_encoded_into(dst_len) -> same keys as write_json_escaped_into
#   write_csv_field_into(dst_len) -> same keys plus quoted
#   write_cstr_prefix(dst_len) -> written_bytes,retained_prefix_bytes,original_len,dropped_bytes,nul_terminated,truncated_at_nul,was_truncated
#   write_cstr_prefix_for_suffix(dst_len,suffix_hex) -> same keys plus suffix_applied
#   write_nul_sanitized(dst_len,nul_terminate) -> written_bytes,raw_prefix_len,original_len,dropped_bytes,had_nul,nul_terminated,was_truncated
# Scripts (steps first, then `;` and the final fields):
#   Utf8StreamValidator() -> total_bytes
#   StreamClamper(max_bytes[,suffix_hex]) -> total_bytes; a successful finish adds text,original_len,dropped_bytes,was_truncated and, with a suffix_hex, retained_prefix_bytes,written_bytes,suffix_applied
#   StreamChunker(max_bytes) -> no final fields; max_bytes < 4 fails the constructor alone (BUFFER_TOO_SMALL, steps `-`)
#   BoundedWriter(dst_len[,suffix_hex]) -> text,written_bytes,retained_prefix_bytes,original_len,dropped_bytes,was_truncated,suffix_applied
#   BoundedJsonWriter(dst_len[,suffix_hex]) BoundedUrlWriter(dst_len[,suffix_hex]) BoundedXmlWriter(dst_len[,suffix_hex]) -> text,written_bytes,retained_raw_bytes,original_len,dropped_bytes,was_truncated and, with a suffix_hex, suffix_applied
#   BoundedCStrWriter(dst_len,nul_sanitized[,suffix_hex]) -> text,written_bytes,retained_prefix_bytes,original_len,dropped_bytes,was_truncated,nul_terminated,had_nul,suffix_applied
# Hygiene (first_* adds offset and char, or offset alone for first_bare_cr):
#   first_bidi_control first_unsafe_display_control first_line_separator_control -> found
#   first_bare_cr -> found   contains_bidi_control contains_unsafe_display_control
#   contains_line_separator_control contains_bare_cr -> found
#   is_bidi_control is_unsafe_display_control is_line_separator_control: input_hex is one scalar -> result
";

/// The header line after [`SCHEMA`] that states the record count, so that neither a file cut
/// short nor a parser that drops lines passes for the whole corpus.
const COUNT: &str = "# records: ";

/// A call parameter (`params` column).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Param {
    /// A decimal size; `usize::MAX` renders as the token `max`.
    Num(usize),
    /// A byte string rendered as lowercase hex, `-` when empty (keys ending in `_hex`).
    Bytes(Vec<u8>),
    /// `true` or `false`.
    Bool(bool),
}

/// One step of a script (`steps` column); `-` means the record has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// `push:<hex>`: feed bytes to a stream handle.
    Push(Vec<u8>),
    /// `flush`: deliver buffered complete text, keeping a partial scalar.
    Flush,
    /// `finish`: close the stream or finalize the writer.
    Finish,
    /// `recover`: take the valid undelivered text of a failed chunker once.
    Recover,
    /// `write:<hex>`: write text to an incremental writer.
    Write(Vec<u8>),
}

/// One element of a per-step result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// `ok`: the step succeeded without emitting anything.
    Ok,
    /// `err`: the step failed with the record's `status` and `detail`.
    Err,
    /// A chunk the step emitted, as hex.
    Bytes(Vec<u8>),
}

/// An expected final field value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// A decimal count.
    Num(usize),
    /// `true` or `false`.
    Bool(bool),
    /// Text-like bytes as hex, `-` when empty.
    Bytes(Vec<u8>),
    /// Chunks as hex joined by `|`, `-` when empty.
    List(Vec<Vec<u8>>),
    /// One `true` or `false` per chunk joined by `|`, `-` when empty.
    Flags(Vec<bool>),
    /// The per-step results of a script: one bracketed list per step, joined by `>`.
    Steps(Vec<Vec<Item>>),
}

/// One vector line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// The core function or type name.
    pub op: String,
    /// The whole input, or every push/write payload concatenated.
    pub input: Vec<u8>,
    /// The call parameters in file order.
    pub params: Vec<(String, Param)>,
    /// The script steps; empty for a single-call op.
    pub steps: Vec<Step>,
    /// The expected outputs in file order, the per-step results first.
    pub expected: Vec<(String, Value)>,
    /// One of the twelve `strfence_status_name` strings.
    pub status: String,
    /// The error payload: `-`, `valid_up_to,error_len,is_incomplete`,
    /// `offset,required,limit` or `provided`.
    pub detail: String,
}

/// The lowercase hex digits.
const DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Returns the lowercase hex form of `bytes`, `-` when empty.
pub fn hex(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::from("-");
    }
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0x0F)] as char);
    }
    out
}

/// Decodes [`hex`] output; `-` is empty.
fn unhex(text: &str) -> Vec<u8> {
    if text == "-" {
        return Vec::new();
    }
    assert!(text.len() % 2 == 0, "odd hex length in {text:?}");
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let pair = core::str::from_utf8(pair).expect("hex digits are ASCII");
            u8::from_str_radix(pair, 16).unwrap_or_else(|_| panic!("non-hex digit in {text:?}"))
        })
        .collect()
}

/// Splits a comma-separated field into its non-empty items.
fn split_multi(text: &str) -> Vec<&str> {
    if text == "-" {
        Vec::new()
    } else {
        text.split(',').collect()
    }
}

/// Parses one `key=value` pair.
fn parse_pair(text: &str) -> (&str, &str) {
    let (key, value) = text
        .split_once('=')
        .unwrap_or_else(|| panic!("missing '=' in {text:?}"));
    (key, value)
}

/// Parses a parameter value by key: `_hex` keys are bytes, `true`/`false` are booleans.
fn parse_param(key: &str, value: &str) -> Param {
    if key.ends_with("_hex") {
        Param::Bytes(unhex(value))
    } else if value == "true" {
        Param::Bool(true)
    } else if value == "false" {
        Param::Bool(false)
    } else {
        Param::Num(parse_size(value))
    }
}

/// Parses a decimal size or the `max` token.
fn parse_size(text: &str) -> usize {
    if text == "max" {
        usize::MAX
    } else {
        text.parse()
            .unwrap_or_else(|_| panic!("invalid size {text:?}"))
    }
}

/// Parses one bracketed per-step result such as `[]`, `[ok]` or `[6162|err]`.
fn parse_step_result(text: &str) -> Vec<Item> {
    let inner = text
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or_else(|| panic!("step result {text:?} is not bracketed"));
    if inner.is_empty() {
        return Vec::new();
    }
    inner
        .split('|')
        .map(|item| match item {
            "ok" => Item::Ok,
            "err" => Item::Err,
            hex => Item::Bytes(unhex(hex)),
        })
        .collect()
}

/// Splits a list joined by `|`; `-` is empty.
fn split_items(text: &str) -> impl Iterator<Item = &str> {
    text.split('|').filter(move |_| text != "-")
}

/// Parses an expected value by key; `true`/`false` are booleans and every other
/// value is a decimal size.
fn parse_value(key: &str, value: &str) -> Value {
    match key {
        "text" | "body" | "char" => Value::Bytes(unhex(value)),
        "chunks" | "bodies" => Value::List(split_items(value).map(unhex).collect()),
        "reopens" | "closes" => Value::Flags(
            split_items(value)
                .map(|flag| {
                    flag.parse()
                        .unwrap_or_else(|_| panic!("{key} holds {flag:?}"))
                })
                .collect(),
        ),
        "steps" => Value::Steps(value.split('>').map(parse_step_result).collect()),
        _ if value == "true" => Value::Bool(true),
        _ if value == "false" => Value::Bool(false),
        _ => Value::Num(parse_size(value)),
    }
}

/// Parses the `params` column.
fn parse_params(text: &str) -> Vec<(String, Param)> {
    split_multi(text)
        .into_iter()
        .map(|item| {
            let (key, value) = parse_pair(item);
            (key.to_owned(), parse_param(key, value))
        })
        .collect()
}

/// Parses the `steps` column.
fn parse_steps(text: &str) -> Vec<Step> {
    split_multi(text)
        .into_iter()
        .map(|item| match item.split_once(':') {
            Some(("push", hex)) => Step::Push(unhex(hex)),
            Some(("write", hex)) => Step::Write(unhex(hex)),
            None => match item {
                "flush" => Step::Flush,
                "finish" => Step::Finish,
                "recover" => Step::Recover,
                other => panic!("unknown step {other:?}"),
            },
            _ => panic!("unknown step {item:?}"),
        })
        .collect()
}

/// Every push and write payload of a script, concatenated.
pub fn payloads(steps: &[Step]) -> Vec<u8> {
    steps
        .iter()
        .filter_map(|step| match step {
            Step::Push(bytes) | Step::Write(bytes) => Some(bytes.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect()
}

/// Parses the `expected` column; the per-step results come first and unkeyed.
fn parse_expected(text: &str) -> Vec<(String, Value)> {
    if text == "-" {
        return Vec::new();
    }
    text.split(';')
        .enumerate()
        .map(|(index, item)| {
            if index == 0 && item.starts_with('[') {
                return (String::from("steps"), parse_value("steps", item));
            }
            let (key, value) = parse_pair(item);
            (key.to_owned(), parse_value(key, value))
        })
        .collect()
}

/// Parses the golden file; `#` lines and blank lines are skipped, `\r` is tolerated.
///
/// # Panics
///
/// Panics on any malformed record, and unless there are as many records as the header states.
pub fn parse(text: &str) -> Vec<Record> {
    let stated = text
        .lines()
        .find_map(|line| line.strip_prefix(COUNT))
        .map(|count| parse_size(count.trim_end()))
        .expect("the header states the record count");
    let records: Vec<Record> = text
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let cells: Vec<&str> = line.split('\t').collect();
            assert_eq!(cells.len(), 7, "record needs seven cells: {line:?}");
            let op = cells[0].to_owned();
            let input = unhex(cells[1]);
            let (steps, expected) = if cells[3] == "-" && cells[4] == "-" {
                (Vec::new(), Vec::new())
            } else if cells[3] == "-" {
                (Vec::new(), parse_expected(cells[4]))
            } else {
                let steps = parse_steps(cells[3]);
                let expected = parse_expected(cells[4]);
                match expected.first() {
                    Some((key, Value::Steps(results))) => {
                        assert_eq!(key, "steps", "a script lists its results first: {op}");
                        assert_eq!(results.len(), steps.len(), "one result per step in {op}");
                    }
                    _ => panic!("script {op:?} lacks per-step results"),
                }
                assert_eq!(
                    payloads(&steps),
                    input,
                    "input_hex joins the payloads: {op}"
                );
                (steps, expected)
            };
            Record {
                op,
                input,
                params: parse_params(cells[2]),
                steps,
                expected,
                status: cells[5].to_owned(),
                detail: cells[6].to_owned(),
            }
        })
        .collect();
    assert_eq!(records.len(), stated, "records held against records stated");
    records
}

/// Renders the `params` column.
fn render_params(params: &[(String, Param)]) -> String {
    if params.is_empty() {
        return String::from("-");
    }
    params
        .iter()
        .map(|(key, value)| {
            let value = match value {
                Param::Num(usize::MAX) => String::from("max"),
                Param::Num(n) => n.to_string(),
                Param::Bytes(bytes) => hex(bytes),
                Param::Bool(flag) => flag.to_string(),
            };
            format!("{key}={value}")
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Renders the `steps` column.
fn render_steps(steps: &[Step]) -> String {
    if steps.is_empty() {
        return String::from("-");
    }
    steps
        .iter()
        .map(|step| match step {
            Step::Push(bytes) => format!("push:{}", hex(bytes)),
            Step::Flush => String::from("flush"),
            Step::Finish => String::from("finish"),
            Step::Recover => String::from("recover"),
            Step::Write(bytes) => format!("write:{}", hex(bytes)),
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Renders one bracketed per-step result.
fn render_step_result(items: &[Item]) -> String {
    let inner = items
        .iter()
        .map(|item| match item {
            Item::Ok => String::from("ok"),
            Item::Err => String::from("err"),
            Item::Bytes(bytes) => hex(bytes),
        })
        .collect::<Vec<_>>()
        .join("|");
    format!("[{inner}]")
}

/// Renders a field value.
fn render_value(value: &Value) -> String {
    match value {
        Value::Num(usize::MAX) => String::from("max"),
        Value::Num(n) => n.to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Bytes(bytes) => hex(bytes),
        Value::List(chunks) if chunks.is_empty() => String::from("-"),
        Value::List(chunks) => chunks
            .iter()
            .map(|chunk| hex(chunk))
            .collect::<Vec<_>>()
            .join("|"),
        Value::Flags(flags) if flags.is_empty() => String::from("-"),
        Value::Flags(flags) => flags
            .iter()
            .map(bool::to_string)
            .collect::<Vec<_>>()
            .join("|"),
        Value::Steps(results) => results
            .iter()
            .map(|items| render_step_result(items))
            .collect::<Vec<_>>()
            .join(">"),
    }
}

/// Renders the `expected` column; the per-step results lead unkeyed.
fn render_expected(expected: &[(String, Value)]) -> String {
    if expected.is_empty() {
        return String::from("-");
    }
    expected
        .iter()
        .map(|(key, value)| match value {
            Value::Steps(_) => render_value(value),
            _ => format!("{key}={}", render_value(value)),
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// Renders records in the golden file's exact form: the schema block, the record
/// count, then one record per line with a fixed field order and LF newlines.
pub fn render(records: &[Record]) -> String {
    let mut out = format!("{SCHEMA}{COUNT}{}\n", records.len());
    for record in records {
        let params = render_params(&record.params);
        let steps = render_steps(&record.steps);
        let expected = render_expected(&record.expected);
        out.push_str(&record.op);
        out.push('\t');
        out.push_str(&hex(&record.input));
        out.push('\t');
        out.push_str(&params);
        out.push('\t');
        out.push_str(&steps);
        out.push('\t');
        out.push_str(&expected);
        out.push('\t');
        out.push_str(&record.status);
        out.push('\t');
        out.push_str(&record.detail);
        out.push('\n');
    }
    out
}

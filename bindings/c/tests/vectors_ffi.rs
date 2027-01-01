//! C consumer of the shared test-vector file.
//!
//! Every record of `tests/support/strfence-vectors.tsv` is driven through
//! `strfence_ffi` and compared against the parsed golden only, never against
//! freshly computed core output, so this crate is checked against the same
//! known outputs as the Rust core and the Python binding. Handles and writers
//! are built in aligned stack storage exactly as `ffi_tests.rs` does, the
//! chunker runs in callback mode over a caller buffer, and the `*_trusted`
//! entry points serve the str-named ops, whose input the golden guarantees to
//! be valid UTF-8.

#[path = "../../../tests/support/vectors.rs"]
mod vectors;

use core::ffi::{CStr, c_void};
use core::ptr;
use core::slice;
use std::string::String;
use std::vec::Vec;

use strfence_ffi::*;
use vectors::{Item, Param, Record, Step, Value};

const GOLDEN: &str = include_str!("../../../tests/support/strfence-vectors.tsv");

/// The byte every destination is prefilled with, so a zero can only be a terminator.
const FILL: u8 = 0xAA;

/// What the C surface produced for one field.
#[derive(Debug, PartialEq, Eq)]
enum Observed {
    Num(usize),
    Bool(bool),
    Bytes(Vec<u8>),
    List(Vec<Vec<u8>>),
}

/// Panics with the record's identity unless `condition` holds.
macro_rules! require {
    ($record:expr, $condition:expr, $($arg:tt)+) => {
        assert!($condition, "{}: {}", describe($record), format!($($arg)+))
    };
}

fn describe(record: &Record) -> String {
    let params = record
        .params
        .iter()
        .map(|(key, value)| {
            let value = match value {
                Param::Num(usize::MAX) => String::from("max"),
                Param::Num(n) => n.to_string(),
                Param::Bytes(bytes) => vectors::hex(bytes),
                Param::Bool(flag) => flag.to_string(),
            };
            format!("{key}={value}")
        })
        .collect::<Vec<_>>()
        .join(",");
    let steps = record
        .steps
        .iter()
        .map(|step| match step {
            Step::Push(bytes) => format!("push:{}", vectors::hex(bytes)),
            Step::Flush => String::from("flush"),
            Step::Finish => String::from("finish"),
            Step::Recover => String::from("recover"),
            Step::Write(bytes) => format!("write:{}", vectors::hex(bytes)),
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{} input={} params={} steps={}",
        record.op,
        vectors::hex(&record.input),
        if params.is_empty() { "-" } else { &params },
        if steps.is_empty() { "-" } else { &steps }
    )
}

fn param<'a>(record: &'a Record, key: &str) -> &'a Param {
    record
        .params
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
        .unwrap_or_else(|| panic!("{}: missing param {key}", describe(record)))
}

fn size(record: &Record, key: &str) -> usize {
    match param(record, key) {
        Param::Num(value) => *value,
        other => panic!("{}: {key} is not a size: {other:?}", describe(record)),
    }
}

fn byte_param<'a>(record: &'a Record, key: &str) -> &'a [u8] {
    match param(record, key) {
        Param::Bytes(value) => value,
        other => panic!("{}: {key} is not hex: {other:?}", describe(record)),
    }
}

fn boolean(record: &Record, key: &str) -> bool {
    match param(record, key) {
        Param::Bool(value) => *value,
        other => panic!("{}: {key} is not a boolean: {other:?}", describe(record)),
    }
}

/// The expected per-step items of a script, or `None` for a single call.
fn step_items(record: &Record, index: usize) -> Option<&[Item]> {
    match record.expected.first() {
        Some((key, Value::Steps(results))) => {
            assert_eq!(key, "steps", "{}", describe(record));
            Some(&results[index])
        }
        _ => None,
    }
}

/// Compares one returned status with the record: `OK` unless the step reports `err`.
fn step_ok(record: &Record, status: StrfenceStatus, items: Option<&[Item]>) -> bool {
    let failed = items.is_some_and(|items| items.last() == Some(&Item::Err));
    let name = unsafe { CStr::from_ptr(strfence_status_name(status as u32)) }
        .to_str()
        .expect("status names are ASCII");
    if failed {
        assert_eq!(name, record.status, "{}", describe(record));
    } else {
        assert_eq!(
            status,
            StrfenceStatus::Ok,
            "{}: unexpected {name}",
            describe(record)
        );
    }
    !failed
}

/// Checks the status of a single call: `OK`, or the record's error with its payload.
fn call_ok(record: &Record, status: StrfenceStatus, err: &StrfenceUtf8Error) -> bool {
    let name = unsafe { CStr::from_ptr(strfence_status_name(status as u32)) }
        .to_str()
        .expect("status names are ASCII");
    assert_eq!(name, record.status, "{}", describe(record));
    if status == StrfenceStatus::Ok {
        return true;
    }
    if status == StrfenceStatus::InvalidUtf8 {
        check_utf8_error(record, err);
    }
    false
}

/// Checks `valid_up_to,error_len,is_incomplete` against a slice error.
fn check_utf8_error(record: &Record, err: &StrfenceUtf8Error) {
    assert_eq!(record.status, "INVALID_UTF8", "{}", describe(record));
    let parts = detail_parts(record);
    require!(record, err.valid_up_to == parts[0], "valid_up_to");
    require!(
        record,
        err.is_incomplete == (record.detail.ends_with("true")),
        "is_incomplete"
    );
    require!(record, usize::from(err.error_len) == parts[1], "error_len");
}

/// Checks `valid_up_to,error_len,is_incomplete` against a stream error.
fn check_stream_error(record: &Record, err: &StrfenceStreamUtf8Error) {
    if record.status != "INVALID_UTF8" {
        return;
    }
    let parts = detail_parts(record);
    require!(record, err.valid_up_to as usize == parts[0], "valid_up_to");
    require!(
        record,
        err.is_incomplete == record.detail.ends_with("true"),
        "is_incomplete"
    );
    require!(record, usize::from(err.error_len) == parts[1], "error_len");
}

/// Checks the status of `strfence_chunk_utf8_init` against the record: `OK`,
/// or the record's error (`utf8`, `offset,required,limit`, or no payload).
fn chunk_ok(record: &Record, status: StrfenceStatus, err: &StrfenceChunkError) -> bool {
    let name = unsafe { CStr::from_ptr(strfence_status_name(status as u32)) }
        .to_str()
        .expect("status names are ASCII");
    assert_eq!(name, record.status, "{}", describe(record));
    if status == StrfenceStatus::Ok {
        return true;
    }
    if status == StrfenceStatus::InvalidUtf8 {
        check_utf8_error(record, &err.utf8);
    } else if status == StrfenceStatus::CharacterTooWide {
        let parts = detail_parts(record);
        require!(record, err.offset == parts[0], "offset");
        require!(record, err.required == parts[1], "required");
        require!(record, err.limit == parts[2], "limit");
    }
    false
}

/// The numeric cells of `detail` (`error_len` is 0 when incomplete; the
/// trailing `is_incomplete` flag is read separately).
fn detail_parts(record: &Record) -> Vec<usize> {
    record
        .detail
        .split(',')
        .filter(|part| part != &"true" && part != &"false")
        .map(|part| {
            part.parse()
                .unwrap_or_else(|_| panic!("{}: bad detail", describe(record)))
        })
        .collect()
}

/// Compares every expected field of the record with what the C surface produced.
fn check_fields(record: &Record, observed: &[(&str, Observed)]) {
    for (key, value) in &record.expected {
        if key == "steps" {
            continue;
        }
        let actual = observed
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, actual)| actual)
            .unwrap_or_else(|| panic!("{}: nothing observed for {key}", describe(record)));
        check_value(record, key, value, actual);
    }
}

/// Compares one expected field, when the record lists it.
fn check_field(record: &Record, key: &str, actual: &Observed) {
    if let Some((_, value)) = record.expected.iter().find(|(name, _)| name == key) {
        check_value(record, key, value, actual);
    }
}

/// Compares one expected value with what the C surface produced.
fn check_value(record: &Record, key: &str, value: &Value, actual: &Observed) {
    match (value, actual) {
        (Value::Num(expected), Observed::Num(actual)) => {
            assert_eq!(expected, actual, "{}: {key}", describe(record));
        }
        (Value::Bool(expected), Observed::Bool(actual)) => {
            assert_eq!(expected, actual, "{}: {key}", describe(record));
        }
        (Value::Bytes(expected), Observed::Bytes(actual)) => {
            assert_eq!(expected, actual, "{}: {key}", describe(record));
        }
        (Value::List(expected), Observed::List(actual)) => {
            assert_eq!(expected, actual, "{}: {key}", describe(record));
        }
        (expected, actual) => {
            panic!(
                "{}: {key} is {expected:?}, observed {actual:?}",
                describe(record)
            )
        }
    }
}

/// The fields of a `StrfenceClampResult`: the text is the input prefix.
fn clamp_observed(input: &[u8], res: &StrfenceClampResult) -> Vec<(&'static str, Observed)> {
    vec![
        ("text", Observed::Bytes(input[..res.retained_len].to_vec())),
        ("original_len", Observed::Num(res.original_len)),
        ("dropped_bytes", Observed::Num(res.dropped_bytes)),
        ("was_truncated", Observed::Bool(res.was_truncated)),
    ]
}

/// A destination of `dst_len` bytes for a writer.
fn destination(record: &Record) -> Vec<u8> {
    vec![FILL; size(record, "dst_len")]
}

/// Checks that a NUL-terminated destination holds the payload, the `\0`, and
/// nothing else.
fn check_terminator(record: &Record, dst: &[u8], written: usize, nul_terminated: bool) {
    if nul_terminated {
        require!(
            record,
            dst[written] == 0,
            "the terminator must follow the payload"
        );
    }
    let tail = &dst[written + usize::from(nul_terminated)..];
    require!(
        record,
        tail.iter().all(|&byte| byte == FILL),
        "nothing past the payload"
    );
}

/// Copies bytes behind a raw pointer the library handed out.
unsafe fn borrowed<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    unsafe { slice::from_raw_parts(ptr, len) }
}

/// Decodes the single scalar the predicate ops take.
fn codepoint(record: &Record) -> u32 {
    let text = core::str::from_utf8(&record.input).expect("predicate input is UTF-8");
    let mut chars = text.chars();
    let scalar = chars.next().expect("predicate input is one scalar");
    assert!(chars.next().is_none(), "{}", describe(record));
    u32::from(scalar)
}

fn aligned_storage<const N: usize>() -> [u64; N] {
    [0_u64; N]
}

#[test]
fn golden_parse_round_trips_through_render() {
    let records = vectors::parse(GOLDEN);
    assert!(!records.is_empty());
    assert_eq!(vectors::render(&records), GOLDEN);
}

#[test]
fn every_vector_matches_the_c_surface() {
    let records = vectors::parse(GOLDEN);
    let mut statuses = Vec::new();
    for record in &records {
        run_record(record);
        statuses.push(record.status.as_str());
    }
    // The generator can only produce these six; the other five names are pinned by ffi_tests.rs.
    for status in [
        "OK",
        "INVALID_UTF8",
        "ZERO_LIMIT",
        "CHARACTER_TOO_WIDE",
        "BUFFER_TOO_SMALL",
        "STREAM_FINISHED",
    ] {
        assert!(statuses.contains(&status), "no vector exercises {status}");
    }
}

fn run_record(record: &Record) {
    match record.op.as_str() {
        "Utf8StreamValidator" => run_validator(record),
        "StreamClamper" => run_clamper(record),
        "StreamChunker" => run_chunker(record),
        "BoundedWriter" | "BoundedJsonWriter" | "BoundedUrlWriter" | "BoundedXmlWriter"
        | "BoundedCStrWriter" => run_writer(record),
        _ if record.op.starts_with("first_")
            || record.op.starts_with("contains_")
            || record.op.starts_with("is_") =>
        {
            run_hygiene(record)
        }
        "json_escaped_len"
        | "clamp_utf8_json_escaped"
        | "clamp_utf8_json_escaped_for_suffix"
        | "write_json_escaped_into"
        | "xml_escaped_len"
        | "clamp_utf8_xml_escaped"
        | "clamp_utf8_xml_escaped_for_suffix"
        | "write_xml_escaped_into"
        | "csv_field_len"
        | "needs_csv_quoting"
        | "clamp_utf8_csv_field"
        | "clamp_utf8_csv_field_for_suffix"
        | "write_csv_field_into"
        | "percent_encoded_len"
        | "clamp_utf8_percent_encoded"
        | "clamp_utf8_percent_encoded_for_suffix"
        | "write_percent_encoded_into" => run_wire(record),
        "clamp_utf8_until_nul"
        | "clamp_utf8_until_nul_plan"
        | "clamp_utf8_until_nul_for_suffix"
        | "write_cstr_prefix"
        | "write_cstr_prefix_for_suffix"
        | "clamp_utf8_nul_sanitized"
        | "clamp_utf8_nul_sanitized_for_suffix"
        | "write_nul_sanitized" => run_cstr(record),
        "clamp_str_lines"
        | "clamp_str_lines_for_suffix"
        | "clamp_str_max_lines"
        | "clamp_str_words"
        | "clamp_str_words_for_suffix"
        | "utf16_len"
        | "clamp_str_utf16"
        | "clamp_str_utf16_for_suffix" => run_preview_utf16(record),
        "truncate_utf8"
        | "clamp_utf8_for_suffix"
        | "truncate_str"
        | "clamp_str_for_suffix"
        | "clamp_str_chars"
        | "clamp_str_chars_for_suffix"
        | "floor_char_boundary"
        | "chunk_utf8" => run_core(record),
        other => panic!("no C mapping for op {other}"),
    }
}

/// Truncation, scalar clamping, boundaries and chunking. The str-named ops go
/// through the `*_trusted` entry points because their input is known valid.
fn run_core(record: &Record) {
    let input = record.input.as_slice();
    let mut err = StrfenceUtf8Error::default();
    let mut res = StrfenceClampResult::default();
    let observed = match record.op.as_str() {
        "truncate_utf8" => {
            let status = unsafe {
                strfence_truncate_utf8(
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_bytes"),
                    &mut res,
                    &mut err,
                )
            };
            if !call_ok(record, status, &err) {
                return;
            }
            clamp_observed(input, &res)
        }
        "clamp_utf8_for_suffix" => {
            let status = unsafe {
                strfence_clamp_utf8_for_suffix(
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_bytes"),
                    size(record, "suffix_bytes"),
                    &mut res,
                    &mut err,
                )
            };
            if !call_ok(record, status, &err) {
                return;
            }
            clamp_observed(input, &res)
        }
        "truncate_str" => {
            let status = unsafe {
                strfence_truncate_utf8_trusted(
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_bytes"),
                    &mut res,
                )
            };
            assert!(step_ok(record, status, None), "{}", describe(record));
            clamp_observed(input, &res)
        }
        "clamp_str_for_suffix" => {
            let status = unsafe {
                strfence_clamp_utf8_for_suffix_trusted(
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_bytes"),
                    size(record, "suffix_bytes"),
                    &mut res,
                )
            };
            assert!(step_ok(record, status, None), "{}", describe(record));
            clamp_observed(input, &res)
        }
        "clamp_str_chars" => {
            let status = unsafe {
                strfence_clamp_chars_trusted(
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_chars"),
                    &mut res,
                )
            };
            assert!(step_ok(record, status, None), "{}", describe(record));
            clamp_observed(input, &res)
        }
        "clamp_str_chars_for_suffix" => {
            let status = unsafe {
                strfence_clamp_chars_for_suffix_trusted(
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_chars"),
                    size(record, "suffix_chars"),
                    &mut res,
                )
            };
            assert!(step_ok(record, status, None), "{}", describe(record));
            clamp_observed(input, &res)
        }
        "floor_char_boundary" => {
            let mut boundary = 0;
            let status = unsafe {
                strfence_floor_char_boundary_trusted(
                    input.as_ptr(),
                    input.len(),
                    size(record, "index"),
                    &mut boundary,
                )
            };
            assert!(step_ok(record, status, None), "{}", describe(record));
            vec![("boundary", Observed::Num(boundary))]
        }
        "chunk_utf8" => {
            let mut cursor = StrfenceChunkCursor {
                base: ptr::null(),
                total_len: 0,
                offset: 0,
                max_bytes: 0,
                magic: 0,
            };
            let mut chunk_err = StrfenceChunkError::default();
            let status = unsafe {
                strfence_chunk_utf8_init(
                    &mut cursor,
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_bytes"),
                    &mut chunk_err,
                )
            };
            if !chunk_ok(record, status, &chunk_err) {
                return;
            }
            let mut chunks = Vec::new();
            loop {
                let mut span = StrfenceChunkSpan {
                    ptr: ptr::null(),
                    offset: 0,
                    len: 0,
                };
                let mut has_chunk = false;
                assert_eq!(
                    unsafe { strfence_chunk_cursor_next(&mut cursor, &mut span, &mut has_chunk) },
                    StrfenceStatus::Ok
                );
                if !has_chunk {
                    break;
                }
                chunks.push(unsafe { borrowed(span.ptr, span.len) }.to_vec());
            }
            vec![("chunks", Observed::List(chunks))]
        }
        other => panic!("no core mapping for {other}"),
    };
    check_fields(record, &observed);
}

/// Line and word previews plus UTF-16 budgets; all of them validate the whole buffer.
fn run_preview_utf16(record: &Record) {
    let input = record.input.as_slice();
    let mut err = StrfenceUtf8Error::default();
    let mut res = StrfenceClampResult::default();
    let (status, observed) = match record.op.as_str() {
        "clamp_str_lines" => {
            let status = unsafe {
                strfence_preview_clamp_lines(
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_bytes"),
                    &mut res,
                    &mut err,
                )
            };
            (status, clamp_observed(input, &res))
        }
        "clamp_str_lines_for_suffix" => {
            let status = unsafe {
                strfence_preview_clamp_lines_for_suffix(
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_bytes"),
                    size(record, "suffix_bytes"),
                    &mut res,
                    &mut err,
                )
            };
            (status, clamp_observed(input, &res))
        }
        "clamp_str_max_lines" => {
            let status = unsafe {
                strfence_preview_clamp_max_lines(
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_lines"),
                    size(record, "max_bytes"),
                    &mut res,
                    &mut err,
                )
            };
            (status, clamp_observed(input, &res))
        }
        "clamp_str_words" => {
            let status = unsafe {
                strfence_preview_clamp_words(
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_bytes"),
                    &mut res,
                    &mut err,
                )
            };
            (status, clamp_observed(input, &res))
        }
        "clamp_str_words_for_suffix" => {
            let status = unsafe {
                strfence_preview_clamp_words_for_suffix(
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_bytes"),
                    size(record, "suffix_bytes"),
                    &mut res,
                    &mut err,
                )
            };
            (status, clamp_observed(input, &res))
        }
        "utf16_len" => {
            let mut units = 0;
            let status =
                unsafe { strfence_utf16_len(input.as_ptr(), input.len(), &mut units, &mut err) };
            (status, vec![("utf16_len", Observed::Num(units))])
        }
        "clamp_str_utf16" => {
            let mut res = StrfenceUtf16ClampResult::default();
            let status = unsafe {
                strfence_utf16_clamp(
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_units"),
                    &mut res,
                    &mut err,
                )
            };
            (status, utf16_observed(input, &res))
        }
        "clamp_str_utf16_for_suffix" => {
            let mut res = StrfenceUtf16ClampResult::default();
            let max = size(record, "max_units");
            let suffix = size(record, "suffix_units");
            let status = unsafe {
                strfence_utf16_clamp_for_suffix(
                    input.as_ptr(),
                    input.len(),
                    max,
                    suffix,
                    &mut res,
                    &mut err,
                )
            };
            (status, utf16_observed(input, &res))
        }
        other => panic!("no preview/utf16 mapping for {other}"),
    };
    if !call_ok(record, status, &err) {
        return;
    }
    check_fields(record, &observed);
}

/// The fields of a `StrfenceUtf16ClampResult`.
fn utf16_observed(input: &[u8], res: &StrfenceUtf16ClampResult) -> Vec<(&'static str, Observed)> {
    vec![
        ("text", Observed::Bytes(input[..res.retained_len].to_vec())),
        ("utf16_len", Observed::Num(res.utf16_len)),
        ("original_len", Observed::Num(res.original_len)),
        ("dropped_bytes", Observed::Num(res.dropped_bytes)),
        ("was_truncated", Observed::Bool(res.was_truncated)),
    ]
}

/// The JSON, XML, CSV and URL budgets.
fn run_wire(record: &Record) {
    let input = record.input.as_slice();
    let mut err = StrfenceUtf8Error::default();
    let (status, observed) = match record.op.as_str() {
        "json_escaped_len" => {
            let mut len = 0;
            let status = unsafe {
                strfence_json_escaped_len(input.as_ptr(), input.len(), &mut len, &mut err)
            };
            (status, vec![("escaped_len", Observed::Num(len))])
        }
        "xml_escaped_len" => {
            let mut len = 0;
            let status = unsafe {
                strfence_xml_escaped_len(input.as_ptr(), input.len(), &mut len, &mut err)
            };
            (status, vec![("escaped_len", Observed::Num(len))])
        }
        "csv_field_len" => {
            let mut len = 0;
            let status =
                unsafe { strfence_csv_field_len(input.as_ptr(), input.len(), &mut len, &mut err) };
            (status, vec![("encoded_len", Observed::Num(len))])
        }
        "percent_encoded_len" => {
            let mut len = 0;
            let status = unsafe {
                strfence_url_percent_encoded_len(input.as_ptr(), input.len(), &mut len, &mut err)
            };
            (status, vec![("encoded_len", Observed::Num(len))])
        }
        "needs_csv_quoting" => {
            let mut needs = false;
            let status = unsafe {
                strfence_csv_needs_quoting(input.as_ptr(), input.len(), &mut needs, &mut err)
            };
            (status, vec![("needs_quoting", Observed::Bool(needs))])
        }
        "clamp_utf8_json_escaped" => {
            let mut res = StrfenceEscapedClampResult::default();
            let max = size(record, "max_escaped_bytes");
            let status = unsafe {
                strfence_json_clamp(input.as_ptr(), input.len(), max, &mut res, &mut err)
            };
            (status, escaped_observed(input, &res))
        }
        "clamp_utf8_json_escaped_for_suffix" => {
            let mut res = StrfenceEscapedClampResult::default();
            let max = size(record, "max_escaped_bytes");
            let suffix = size(record, "suffix_escaped_bytes");
            let status = unsafe {
                strfence_json_clamp_for_suffix(
                    input.as_ptr(),
                    input.len(),
                    max,
                    suffix,
                    &mut res,
                    &mut err,
                )
            };
            (status, escaped_observed(input, &res))
        }
        "clamp_utf8_xml_escaped" => {
            let mut res = StrfenceXmlClampResult::default();
            let max = size(record, "max_escaped_bytes");
            let status =
                unsafe { strfence_xml_clamp(input.as_ptr(), input.len(), max, &mut res, &mut err) };
            (status, xml_clamp_observed(input, &res))
        }
        "clamp_utf8_xml_escaped_for_suffix" => {
            let mut res = StrfenceXmlClampResult::default();
            let max = size(record, "max_escaped_bytes");
            let suffix = size(record, "suffix_escaped_bytes");
            let status = unsafe {
                strfence_xml_clamp_for_suffix(
                    input.as_ptr(),
                    input.len(),
                    max,
                    suffix,
                    &mut res,
                    &mut err,
                )
            };
            (status, xml_clamp_observed(input, &res))
        }
        "clamp_utf8_csv_field" => {
            let mut res = StrfenceCsvClampResult::default();
            let max = size(record, "max_encoded_bytes");
            let status =
                unsafe { strfence_csv_clamp(input.as_ptr(), input.len(), max, &mut res, &mut err) };
            (status, csv_observed(input, &res))
        }
        "clamp_utf8_csv_field_for_suffix" => {
            let mut res = StrfenceCsvClampResult::default();
            let max = size(record, "max_encoded_bytes");
            let suffix = size(record, "suffix_bytes");
            let status = unsafe {
                strfence_csv_clamp_for_suffix(
                    input.as_ptr(),
                    input.len(),
                    max,
                    suffix,
                    &mut res,
                    &mut err,
                )
            };
            (status, csv_observed(input, &res))
        }
        "clamp_utf8_percent_encoded" => {
            let mut res = StrfenceUrlClampResult::default();
            let max = size(record, "max_encoded_bytes");
            let status =
                unsafe { strfence_url_clamp(input.as_ptr(), input.len(), max, &mut res, &mut err) };
            (status, url_observed(input, &res))
        }
        "clamp_utf8_percent_encoded_for_suffix" => {
            let mut res = StrfenceUrlClampResult::default();
            let max = size(record, "max_encoded_bytes");
            let suffix = size(record, "suffix_encoded_bytes");
            let status = unsafe {
                strfence_url_clamp_for_suffix(
                    input.as_ptr(),
                    input.len(),
                    max,
                    suffix,
                    &mut res,
                    &mut err,
                )
            };
            (status, url_observed(input, &res))
        }
        "write_json_escaped_into" => {
            let mut dst = destination(record);
            let mut res = StrfenceEscapedWriteResult::default();
            let status = unsafe {
                strfence_json_write_into(
                    dst.as_mut_ptr(),
                    dst.len(),
                    input.as_ptr(),
                    input.len(),
                    &mut res,
                    &mut err,
                )
            };
            (
                status,
                escaped_write_observed(
                    &dst,
                    res.written_bytes,
                    res.raw_prefix_len,
                    res.original_len,
                    res.dropped_bytes,
                    res.was_truncated,
                ),
            )
        }
        "write_xml_escaped_into" => {
            let mut dst = destination(record);
            let mut res = StrfenceXmlWriteResult::default();
            let status = unsafe {
                strfence_xml_write_into(
                    dst.as_mut_ptr(),
                    dst.len(),
                    input.as_ptr(),
                    input.len(),
                    &mut res,
                    &mut err,
                )
            };
            (
                status,
                escaped_write_observed(
                    &dst,
                    res.written_bytes,
                    res.raw_prefix_len,
                    res.original_len,
                    res.dropped_bytes,
                    res.was_truncated,
                ),
            )
        }
        "write_csv_field_into" => {
            let mut dst = destination(record);
            let mut res = StrfenceCsvWriteResult::default();
            let status = unsafe {
                strfence_csv_write_into(
                    dst.as_mut_ptr(),
                    dst.len(),
                    input.as_ptr(),
                    input.len(),
                    &mut res,
                    &mut err,
                )
            };
            (status, csv_write_observed(&dst, &res))
        }
        "write_percent_encoded_into" => {
            let mut dst = destination(record);
            let mut res = StrfenceUrlWriteResult::default();
            let status = unsafe {
                strfence_url_write_into(
                    dst.as_mut_ptr(),
                    dst.len(),
                    input.as_ptr(),
                    input.len(),
                    &mut res,
                    &mut err,
                )
            };
            (
                status,
                escaped_write_observed(
                    &dst,
                    res.written_bytes,
                    res.raw_prefix_len,
                    res.original_len,
                    res.dropped_bytes,
                    res.was_truncated,
                ),
            )
        }
        other => panic!("no wire mapping for {other}"),
    };
    if !call_ok(record, status, &err) {
        return;
    }
    check_fields(record, &observed);
}

/// The `StrfenceEscapedClampResult` fields (JSON).
fn escaped_observed(
    input: &[u8],
    res: &StrfenceEscapedClampResult,
) -> Vec<(&'static str, Observed)> {
    vec![
        ("text", Observed::Bytes(input[..res.retained_len].to_vec())),
        ("escaped_len", Observed::Num(res.escaped_len)),
        ("original_len", Observed::Num(res.original_len)),
        ("dropped_bytes", Observed::Num(res.dropped_bytes)),
        ("was_truncated", Observed::Bool(res.was_truncated)),
    ]
}

/// The `StrfenceXmlClampResult` fields.
fn xml_clamp_observed(input: &[u8], res: &StrfenceXmlClampResult) -> Vec<(&'static str, Observed)> {
    vec![
        ("text", Observed::Bytes(input[..res.retained_len].to_vec())),
        ("escaped_len", Observed::Num(res.escaped_len)),
        ("original_len", Observed::Num(res.original_len)),
        ("dropped_bytes", Observed::Num(res.dropped_bytes)),
        ("was_truncated", Observed::Bool(res.was_truncated)),
    ]
}

/// The `StrfenceCsvClampResult` fields.
fn csv_observed(input: &[u8], res: &StrfenceCsvClampResult) -> Vec<(&'static str, Observed)> {
    vec![
        ("text", Observed::Bytes(input[..res.retained_len].to_vec())),
        ("encoded_len", Observed::Num(res.encoded_len)),
        ("needs_quoting", Observed::Bool(res.needs_quoting)),
        ("original_len", Observed::Num(res.original_len)),
        ("dropped_bytes", Observed::Num(res.dropped_bytes)),
        ("was_truncated", Observed::Bool(res.was_truncated)),
    ]
}

/// The `StrfenceUrlClampResult` fields.
fn url_observed(input: &[u8], res: &StrfenceUrlClampResult) -> Vec<(&'static str, Observed)> {
    vec![
        ("text", Observed::Bytes(input[..res.retained_len].to_vec())),
        ("encoded_len", Observed::Num(res.encoded_len)),
        ("original_len", Observed::Num(res.original_len)),
        ("dropped_bytes", Observed::Num(res.dropped_bytes)),
        ("was_truncated", Observed::Bool(res.was_truncated)),
    ]
}

/// The shared shape of the JSON, URL and XML write results.
fn escaped_write_observed(
    dst: &[u8],
    written_bytes: usize,
    raw_prefix_len: usize,
    original_len: usize,
    dropped_bytes: usize,
    was_truncated: bool,
) -> Vec<(&'static str, Observed)> {
    vec![
        ("text", Observed::Bytes(dst[..written_bytes].to_vec())),
        ("written_bytes", Observed::Num(written_bytes)),
        ("raw_prefix_len", Observed::Num(raw_prefix_len)),
        ("original_len", Observed::Num(original_len)),
        ("dropped_bytes", Observed::Num(dropped_bytes)),
        ("was_truncated", Observed::Bool(was_truncated)),
    ]
}

/// The `StrfenceCsvWriteResult` fields.
fn csv_write_observed(dst: &[u8], res: &StrfenceCsvWriteResult) -> Vec<(&'static str, Observed)> {
    vec![
        ("text", Observed::Bytes(dst[..res.written_bytes].to_vec())),
        ("written_bytes", Observed::Num(res.written_bytes)),
        ("raw_prefix_len", Observed::Num(res.raw_prefix_len)),
        ("original_len", Observed::Num(res.original_len)),
        ("dropped_bytes", Observed::Num(res.dropped_bytes)),
        ("quoted", Observed::Bool(res.quoted)),
        ("was_truncated", Observed::Bool(res.was_truncated)),
    ]
}

/// The NUL-fenced and NUL-sanitized C-FFI family.
fn run_cstr(record: &Record) {
    let input = record.input.as_slice();
    let mut err = StrfenceUtf8Error::default();
    let (status, observed) = match record.op.as_str() {
        "clamp_utf8_until_nul" => {
            let mut res = StrfenceClampResult::default();
            let status = unsafe {
                strfence_cstr_clamp_until_nul(
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_bytes"),
                    &mut res,
                    &mut err,
                )
            };
            (status, clamp_observed(input, &res))
        }
        "clamp_utf8_until_nul_plan" | "clamp_utf8_until_nul_for_suffix" => {
            let mut res = StrfenceUntilNulPlan::default();
            let max = size(record, "max_bytes");
            let status = if record.op == "clamp_utf8_until_nul_plan" {
                unsafe {
                    strfence_cstr_clamp_until_nul_plan(
                        input.as_ptr(),
                        input.len(),
                        max,
                        &mut res,
                        &mut err,
                    )
                }
            } else {
                let suffix = size(record, "suffix_bytes");
                unsafe {
                    strfence_cstr_clamp_until_nul_for_suffix(
                        input.as_ptr(),
                        input.len(),
                        max,
                        suffix,
                        &mut res,
                        &mut err,
                    )
                }
            };
            (status, until_nul_observed(input, &res))
        }
        "clamp_utf8_nul_sanitized" | "clamp_utf8_nul_sanitized_for_suffix" => {
            let mut res = StrfenceNulSanitizedPlan::default();
            let max = size(record, "max_bytes");
            let status = if record.op == "clamp_utf8_nul_sanitized" {
                unsafe {
                    strfence_cstr_clamp_nul_sanitized(
                        input.as_ptr(),
                        input.len(),
                        max,
                        &mut res,
                        &mut err,
                    )
                }
            } else {
                let suffix = size(record, "suffix_bytes");
                unsafe {
                    strfence_cstr_clamp_nul_sanitized_for_suffix(
                        input.as_ptr(),
                        input.len(),
                        max,
                        suffix,
                        &mut res,
                        &mut err,
                    )
                }
            };
            (status, nul_sanitized_observed(input, &res))
        }
        "write_cstr_prefix" | "write_cstr_prefix_for_suffix" => {
            let mut dst = destination(record);
            let mut res = StrfenceCStrWriteResult::default();
            let status = if record.op == "write_cstr_prefix" {
                unsafe {
                    strfence_cstr_write_prefix(
                        dst.as_mut_ptr(),
                        dst.len(),
                        input.as_ptr(),
                        input.len(),
                        &mut res,
                        &mut err,
                    )
                }
            } else {
                let suffix = byte_param(record, "suffix_hex");
                unsafe {
                    strfence_cstr_write_prefix_for_suffix(
                        dst.as_mut_ptr(),
                        dst.len(),
                        input.as_ptr(),
                        input.len(),
                        suffix.as_ptr(),
                        suffix.len(),
                        &mut res,
                        &mut err,
                    )
                }
            };
            if status == StrfenceStatus::Ok {
                check_terminator(record, &dst, res.written_bytes, res.nul_terminated);
            }
            (status, cstr_write_observed(&dst, &res))
        }
        "write_nul_sanitized" => {
            let mut dst = destination(record);
            let mut res = StrfenceNulSanitizedWriteResult::default();
            let status = unsafe {
                strfence_cstr_write_nul_sanitized(
                    dst.as_mut_ptr(),
                    dst.len(),
                    input.as_ptr(),
                    input.len(),
                    boolean(record, "nul_terminate"),
                    &mut res,
                    &mut err,
                )
            };
            if status == StrfenceStatus::Ok {
                check_terminator(record, &dst, res.written_bytes, res.nul_terminated);
            }
            (status, nul_sanitized_write_observed(&dst, &res))
        }
        other => panic!("no cstr mapping for {other}"),
    };
    if !call_ok(record, status, &err) {
        return;
    }
    check_fields(record, &observed);
}

/// The `StrfenceUntilNulPlan` fields.
fn until_nul_observed(input: &[u8], res: &StrfenceUntilNulPlan) -> Vec<(&'static str, Observed)> {
    vec![
        ("text", Observed::Bytes(input[..res.retained_len].to_vec())),
        ("original_len", Observed::Num(res.original_len)),
        ("dropped_bytes", Observed::Num(res.dropped_bytes)),
        ("was_truncated", Observed::Bool(res.was_truncated)),
        ("stopped_at_nul", Observed::Bool(res.stopped_at_nul)),
    ]
}

/// The `StrfenceNulSanitizedPlan` fields.
fn nul_sanitized_observed(
    input: &[u8],
    res: &StrfenceNulSanitizedPlan,
) -> Vec<(&'static str, Observed)> {
    vec![
        ("text", Observed::Bytes(input[..res.retained_len].to_vec())),
        ("sanitized_len", Observed::Num(res.sanitized_len)),
        ("original_len", Observed::Num(res.original_len)),
        ("dropped_bytes", Observed::Num(res.dropped_bytes)),
        ("had_nul", Observed::Bool(res.had_nul)),
        ("was_truncated", Observed::Bool(res.was_truncated)),
    ]
}

/// The `StrfenceCStrWriteResult` fields.
fn cstr_write_observed(dst: &[u8], res: &StrfenceCStrWriteResult) -> Vec<(&'static str, Observed)> {
    vec![
        ("text", Observed::Bytes(dst[..res.written_bytes].to_vec())),
        ("written_bytes", Observed::Num(res.written_bytes)),
        (
            "retained_prefix_bytes",
            Observed::Num(res.retained_prefix_bytes),
        ),
        ("original_len", Observed::Num(res.original_len)),
        ("dropped_bytes", Observed::Num(res.dropped_bytes)),
        ("nul_terminated", Observed::Bool(res.nul_terminated)),
        ("truncated_at_nul", Observed::Bool(res.truncated_at_nul)),
        ("was_truncated", Observed::Bool(res.was_truncated)),
        ("suffix_applied", Observed::Bool(res.suffix_applied)),
    ]
}

/// The `StrfenceNulSanitizedWriteResult` fields.
fn nul_sanitized_write_observed(
    dst: &[u8],
    res: &StrfenceNulSanitizedWriteResult,
) -> Vec<(&'static str, Observed)> {
    vec![
        ("text", Observed::Bytes(dst[..res.written_bytes].to_vec())),
        ("written_bytes", Observed::Num(res.written_bytes)),
        ("raw_prefix_len", Observed::Num(res.raw_prefix_len)),
        ("original_len", Observed::Num(res.original_len)),
        ("dropped_bytes", Observed::Num(res.dropped_bytes)),
        ("had_nul", Observed::Bool(res.had_nul)),
        ("nul_terminated", Observed::Bool(res.nul_terminated)),
        ("was_truncated", Observed::Bool(res.was_truncated)),
    ]
}

/// The hygiene scans and the per-scalar predicates.
fn run_hygiene(record: &Record) {
    let input = record.input.as_slice();
    let mut err = StrfenceUtf8Error::default();
    let mut found = false;
    let mut matched = StrfenceHygieneMatch::default();
    let status = match record.op.as_str() {
        "first_bidi_control" => unsafe {
            strfence_hygiene_first_bidi_control(input.as_ptr(), input.len(), &mut matched, &mut err)
        },
        "contains_bidi_control" => unsafe {
            strfence_hygiene_contains_bidi_control(
                input.as_ptr(),
                input.len(),
                &mut found,
                &mut err,
            )
        },
        "first_unsafe_display_control" => unsafe {
            strfence_hygiene_first_unsafe_display_control(
                input.as_ptr(),
                input.len(),
                &mut matched,
                &mut err,
            )
        },
        "contains_unsafe_display_control" => unsafe {
            strfence_hygiene_contains_unsafe_display_control(
                input.as_ptr(),
                input.len(),
                &mut found,
                &mut err,
            )
        },
        "first_line_separator_control" => unsafe {
            strfence_hygiene_first_line_separator_control(
                input.as_ptr(),
                input.len(),
                &mut matched,
                &mut err,
            )
        },
        "contains_line_separator_control" => unsafe {
            strfence_hygiene_contains_line_separator_control(
                input.as_ptr(),
                input.len(),
                &mut found,
                &mut err,
            )
        },
        "first_bare_cr" => unsafe {
            strfence_hygiene_first_bare_cr(input.as_ptr(), input.len(), &mut matched, &mut err)
        },
        "contains_bare_cr" => unsafe {
            strfence_hygiene_contains_bare_cr(input.as_ptr(), input.len(), &mut found, &mut err)
        },
        "is_bidi_control" => unsafe {
            strfence_hygiene_is_bidi_control(codepoint(record), &mut found)
        },
        "is_unsafe_display_control" => unsafe {
            strfence_hygiene_is_unsafe_display_control(codepoint(record), &mut found)
        },
        "is_line_separator_control" => unsafe {
            strfence_hygiene_is_line_separator_control(codepoint(record), &mut found)
        },
        other => panic!("no hygiene mapping for {other}"),
    };
    if !call_ok(record, status, &err) {
        return;
    }
    let observed = match record.op.as_str() {
        op if op.starts_with("is_") => vec![("result", Observed::Bool(found))],
        op if op.starts_with("contains_") => vec![("found", Observed::Bool(found))],
        "first_bare_cr" => vec![
            ("found", Observed::Bool(matched.found)),
            ("offset", Observed::Num(matched.byte_offset)),
        ],
        _ => {
            let mut scalar = [0_u8; 4];
            let encoded = char::from_u32(matched.codepoint)
                .unwrap_or('\0')
                .encode_utf8(&mut scalar)
                .as_bytes()
                .to_vec();
            vec![
                ("found", Observed::Bool(matched.found)),
                ("offset", Observed::Num(matched.byte_offset)),
                ("char", Observed::Bytes(encoded)),
            ]
        }
    };
    check_fields(record, &observed);
}

/// Narrows a `u64` stream count; every vector stream is a few bytes long.
fn narrow(value: u64) -> usize {
    usize::try_from(value).expect("vector counts fit usize")
}

/// Checks the chunks one chunker step emitted against its expected items.
fn check_emitted(record: &Record, index: usize, items: &[Item], emitted: &[Vec<u8>]) {
    let expected: Vec<&[u8]> = items
        .iter()
        .filter_map(|item| match item {
            Item::Bytes(bytes) => Some(bytes.as_slice()),
            Item::Err => None,
            Item::Ok => panic!("{}: a chunker step lists chunks, not ok", describe(record)),
        })
        .collect();
    let actual: Vec<&[u8]> = emitted.iter().map(Vec::as_slice).collect();
    assert_eq!(actual, expected, "{}: step {index}", describe(record));
}

/// `Utf8StreamValidator`: an in-place handle over push steps and at most one finish.
fn run_validator(record: &Record) {
    let mut store = aligned_storage::<16>();
    let vptr = store.as_mut_ptr().cast::<StrfenceUtf8Validator>();
    assert_eq!(
        unsafe { strfence_utf8_validator_init(vptr) },
        StrfenceStatus::Ok,
        "{}",
        describe(record)
    );
    let mut serr = StrfenceStreamUtf8Error::default();
    let last_push = record
        .steps
        .iter()
        .rposition(|step| matches!(step, Step::Push(_)));
    for (index, step) in record.steps.iter().enumerate() {
        let status = match step {
            Step::Push(bytes) => unsafe {
                strfence_utf8_validator_push(vptr, bytes.as_ptr(), bytes.len(), &mut serr)
            },
            Step::Finish => {
                let mut total = 0;
                unsafe { strfence_utf8_validator_finish(vptr, &mut total, &mut serr) }
            }
            other => panic!("{}: {other:?} is not a validator step", describe(record)),
        };
        if !step_ok(record, status, step_items(record, index)) {
            check_stream_error(record, &serr);
        }
        if Some(index) == last_push {
            let mut total = 0;
            assert_eq!(
                unsafe { strfence_utf8_validator_total_bytes(vptr, &mut total) },
                StrfenceStatus::Ok
            );
            check_field(record, "total_bytes", &Observed::Num(narrow(total)));
        }
    }
    unsafe { strfence_utf8_validator_deinit(vptr) };
}

/// `StreamClamper`: an in-place handle borrowing a prefix buffer of `max_bytes` bytes.
fn run_clamper(record: &Record) {
    let mut prefix = vec![FILL; size(record, "max_bytes")];
    let mut store = aligned_storage::<24>();
    let cptr = store.as_mut_ptr().cast::<StrfenceStreamClamper>();
    assert_eq!(
        unsafe { strfence_stream_clamper_init(cptr, prefix.as_mut_ptr(), prefix.len()) },
        StrfenceStatus::Ok,
        "{}",
        describe(record)
    );
    let mut serr = StrfenceStreamUtf8Error::default();
    let mut res = StrfenceStreamClampResult::default();
    let last_push = record
        .steps
        .iter()
        .rposition(|step| matches!(step, Step::Push(_)));
    let mut total = 0;
    for (index, step) in record.steps.iter().enumerate() {
        let status = match step {
            Step::Push(bytes) => unsafe {
                strfence_stream_clamper_push(cptr, bytes.as_ptr(), bytes.len(), &mut serr)
            },
            Step::Finish => unsafe { strfence_stream_clamper_finish(cptr, &mut res, &mut serr) },
            other => panic!("{}: {other:?} is not a clamper step", describe(record)),
        };
        if !step_ok(record, status, step_items(record, index)) {
            check_stream_error(record, &serr);
        }
        if Some(index) == last_push {
            assert_eq!(
                unsafe { strfence_stream_clamper_total_bytes(cptr, &mut total) },
                StrfenceStatus::Ok
            );
        }
    }
    if record.status == "OK" && matches!(record.steps.last(), Some(Step::Finish)) {
        let mut dptr: *const u8 = ptr::null();
        let mut dlen = 0;
        assert_eq!(
            unsafe { strfence_stream_clamper_data(cptr, &mut dptr, &mut dlen) },
            StrfenceStatus::Ok
        );
        let data = unsafe { borrowed(dptr, dlen) }.to_vec();
        check_fields(
            record,
            &[
                ("text", Observed::Bytes(data)),
                ("original_len", Observed::Num(narrow(res.original_len))),
                ("dropped_bytes", Observed::Num(narrow(res.dropped_bytes))),
                ("was_truncated", Observed::Bool(res.was_truncated)),
                ("total_bytes", Observed::Num(narrow(total))),
            ],
        );
    } else {
        check_field(record, "total_bytes", &Observed::Num(narrow(total)));
    }
    unsafe { strfence_stream_clamper_deinit(cptr) };
}

/// Appends one emitted chunk to the collector behind `user_data`.
unsafe extern "C" fn record_chunk(chunk: *const u8, chunk_len: usize, user_data: *mut c_void) {
    let emitted = unsafe { &mut *user_data.cast::<Vec<Vec<u8>>>() };
    emitted.push(unsafe { borrowed(chunk, chunk_len) }.to_vec());
}

/// `StreamChunker`: an in-place handle over a caller chunk buffer in callback mode.
fn run_chunker(record: &Record) {
    let mut chunk_buf = vec![0_u8; size(record, "max_bytes")];
    let mut store = aligned_storage::<24>();
    let kptr = store.as_mut_ptr().cast::<StrfenceStreamChunker>();
    let mut scerr = StrfenceStreamChunkError::default();
    let status = unsafe {
        strfence_stream_chunker_init(kptr, chunk_buf.as_mut_ptr(), chunk_buf.len(), &mut scerr)
    };
    if record.steps.is_empty() {
        let name = unsafe { CStr::from_ptr(strfence_status_name(status as u32)) }
            .to_str()
            .expect("status names are ASCII");
        assert_eq!(name, record.status, "{}", describe(record));
        assert_eq!(
            scerr.provided_bytes,
            detail_parts(record)[0],
            "{}: provided",
            describe(record)
        );
        return;
    }
    assert_eq!(status, StrfenceStatus::Ok, "{}", describe(record));
    for (index, step) in record.steps.iter().enumerate() {
        let items = step_items(record, index).unwrap_or(&[]);
        let mut emitted: Vec<Vec<u8>> = Vec::new();
        let user = (&mut emitted as *mut Vec<Vec<u8>>).cast::<c_void>();
        let status = match step {
            Step::Push(bytes) => unsafe {
                strfence_stream_chunker_push(
                    kptr,
                    bytes.as_ptr(),
                    bytes.len(),
                    Some(record_chunk),
                    user,
                    &mut scerr,
                )
            },
            Step::Flush => unsafe {
                strfence_stream_chunker_flush(kptr, Some(record_chunk), user, &mut scerr)
            },
            Step::Finish => unsafe {
                strfence_stream_chunker_finish(kptr, Some(record_chunk), user, &mut scerr)
            },
            Step::Recover => {
                let mut rptr: *const u8 = ptr::null();
                let mut rlen = 0;
                let mut has = false;
                let status = unsafe {
                    strfence_stream_chunker_recover(kptr, &mut rptr, &mut rlen, &mut has)
                };
                if has {
                    emitted.push(unsafe { borrowed(rptr, rlen) }.to_vec());
                }
                status
            }
            Step::Write(_) => panic!("{}: write is not a chunker step", describe(record)),
        };
        if !step_ok(record, status, Some(items)) {
            check_stream_error(record, &scerr.utf8);
        }
        check_emitted(record, index, items, &emitted);
    }
    unsafe { strfence_stream_chunker_deinit(kptr) };
}

/// Drives the `write` and `finish` steps of an incremental writer; `finish`
/// is the last step and the caller reads the result afterwards.
fn drive_writer(
    record: &Record,
    mut write_step: impl FnMut(&[u8]) -> StrfenceStatus,
    mut finish_step: impl FnMut() -> StrfenceStatus,
) {
    for (index, step) in record.steps.iter().enumerate() {
        let status = match step {
            Step::Write(bytes) => write_step(bytes),
            Step::Finish => finish_step(),
            other => panic!("{}: {other:?} is not a writer step", describe(record)),
        };
        step_ok(record, status, step_items(record, index));
    }
}

/// The five in-place writers over caller storage and a caller buffer.
fn run_writer(record: &Record) {
    let mut dst = destination(record);
    let mut store = aligned_storage::<12>();
    let wptr = store.as_mut_ptr().cast::<StrfenceBoundedWriter>();
    let mut err = StrfenceUtf8Error::default();
    let observed = match record.op.as_str() {
        "BoundedWriter" => {
            let suffix = byte_param_opt(record, "suffix_hex").unwrap_or(&[]);
            assert_eq!(
                unsafe {
                    strfence_bounded_writer_init(
                        wptr,
                        dst.as_mut_ptr(),
                        dst.len(),
                        suffix.as_ptr(),
                        suffix.len(),
                        &mut err,
                    )
                },
                StrfenceStatus::Ok,
                "{}",
                describe(record)
            );
            let write = |bytes: &[u8]| unsafe {
                strfence_bounded_writer_write(wptr, bytes.as_ptr(), bytes.len(), &mut err)
            };
            let mut res = StrfenceBoundedWriteResult::default();
            let finish = || unsafe { strfence_bounded_writer_finish(wptr, &mut res) };
            drive_writer(record, write, finish);
            vec![
                ("text", Observed::Bytes(dst[..res.written_bytes].to_vec())),
                ("written_bytes", Observed::Num(res.written_bytes)),
                (
                    "retained_prefix_bytes",
                    Observed::Num(res.retained_prefix_bytes),
                ),
                ("original_len", Observed::Num(res.original_len)),
                ("dropped_bytes", Observed::Num(res.dropped_bytes)),
                ("was_truncated", Observed::Bool(res.was_truncated)),
                ("suffix_applied", Observed::Bool(res.suffix_applied)),
            ]
        }
        "BoundedJsonWriter" | "BoundedUrlWriter" | "BoundedXmlWriter" => {
            let jptr = wptr.cast::<StrfenceJsonWriter>();
            let uptr = wptr.cast::<StrfenceUrlWriter>();
            let xptr = wptr.cast::<StrfenceXmlWriter>();
            let init = match record.op.as_str() {
                "BoundedJsonWriter" => unsafe {
                    strfence_json_writer_init(jptr, dst.as_mut_ptr(), dst.len())
                },
                "BoundedUrlWriter" => unsafe {
                    strfence_url_writer_init(uptr, dst.as_mut_ptr(), dst.len())
                },
                _ => unsafe { strfence_xml_writer_init(xptr, dst.as_mut_ptr(), dst.len()) },
            };
            assert_eq!(init, StrfenceStatus::Ok, "{}", describe(record));
            let write = |bytes: &[u8]| match record.op.as_str() {
                "BoundedJsonWriter" => unsafe {
                    strfence_json_writer_write(jptr, bytes.as_ptr(), bytes.len(), &mut err)
                },
                "BoundedUrlWriter" => unsafe {
                    strfence_url_writer_write(uptr, bytes.as_ptr(), bytes.len(), &mut err)
                },
                _ => unsafe {
                    strfence_xml_writer_write(xptr, bytes.as_ptr(), bytes.len(), &mut err)
                },
            };
            let mut res = StrfenceEncodedWriteResult::default();
            let finish = || match record.op.as_str() {
                "BoundedJsonWriter" => unsafe { strfence_json_writer_finish(jptr, &mut res) },
                "BoundedUrlWriter" => unsafe { strfence_url_writer_finish(uptr, &mut res) },
                _ => unsafe { strfence_xml_writer_finish(xptr, &mut res) },
            };
            drive_writer(record, write, finish);
            vec![
                ("text", Observed::Bytes(dst[..res.written_bytes].to_vec())),
                ("written_bytes", Observed::Num(res.written_bytes)),
                ("retained_raw_bytes", Observed::Num(res.retained_raw_bytes)),
                ("original_len", Observed::Num(res.original_len)),
                ("dropped_bytes", Observed::Num(res.dropped_bytes)),
                ("was_truncated", Observed::Bool(res.was_truncated)),
            ]
        }
        "BoundedCStrWriter" => {
            let cptr = wptr.cast::<StrfenceCStrWriter>();
            let sanitized = boolean(record, "nul_sanitized");
            let init = match byte_param_opt(record, "suffix_hex") {
                Some(suffix) => unsafe {
                    strfence_cstr_writer_init_with_suffix(
                        cptr,
                        dst.as_mut_ptr(),
                        dst.len(),
                        sanitized,
                        suffix.as_ptr(),
                        suffix.len(),
                        &mut err,
                    )
                },
                None => unsafe {
                    strfence_cstr_writer_init(cptr, dst.as_mut_ptr(), dst.len(), sanitized)
                },
            };
            assert_eq!(init, StrfenceStatus::Ok, "{}", describe(record));
            let write = |bytes: &[u8]| unsafe {
                strfence_cstr_writer_write(cptr, bytes.as_ptr(), bytes.len(), &mut err)
            };
            let mut res = StrfenceBoundedCStrResult::default();
            let finish = || unsafe { strfence_cstr_writer_finish(cptr, &mut res) };
            drive_writer(record, write, finish);
            check_terminator(record, &dst, res.written_bytes, res.nul_terminated);
            vec![
                ("text", Observed::Bytes(dst[..res.written_bytes].to_vec())),
                ("written_bytes", Observed::Num(res.written_bytes)),
                (
                    "retained_prefix_bytes",
                    Observed::Num(res.retained_raw_bytes),
                ),
                ("original_len", Observed::Num(res.original_len)),
                ("dropped_bytes", Observed::Num(res.dropped_bytes)),
                ("was_truncated", Observed::Bool(res.was_truncated)),
                ("nul_terminated", Observed::Bool(res.nul_terminated)),
                ("had_nul", Observed::Bool(res.had_nul)),
                ("suffix_applied", Observed::Bool(res.suffix_applied)),
            ]
        }
        other => panic!("no writer mapping for {other}"),
    };
    check_fields(record, &observed);
}

/// The bytes of an optional hex parameter.
fn byte_param_opt<'a>(record: &'a Record, key: &str) -> Option<&'a [u8]> {
    record
        .params
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| match value {
            Param::Bytes(bytes) => bytes.as_slice(),
            other => panic!("{}: {key} is not hex: {other:?}", describe(record)),
        })
}

//! C consumer of the shared test-vector file.
//!
//! Every record of `tests/support/strfence-vectors.tsv` is driven through
//! `strfence_ffi` and compared against the parsed golden only, never against
//! freshly computed core output, so this crate is checked against the same
//! known outputs as the Rust core and the Python binding. Handles and writers
//! are built in aligned stack storage exactly as `ffi_tests.rs` does, the
//! chunker runs in callback mode over a caller buffer, and every `*_trusted`
//! entry point runs next to its validating twin on the input that twin accepts.
//! A record passes only once every parameter and field it holds has been read,
//! so one this consumer does not know fails instead of going unseen.

#[path = "../../../tests/support/vectors.rs"]
mod vectors;

use core::cell::RefCell;
use core::ffi::{CStr, c_void};
use core::fmt::Debug;
use core::ops::Deref;
use core::ptr;
use core::slice;
use std::panic::catch_unwind;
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
    Flags(Vec<bool>),
    Steps(Vec<Vec<Item>>),
}

/// A record and what nobody has read from it yet; see [`run_record`].
struct Vector<'a> {
    record: &'a Record,
    unread: RefCell<Vec<(&'static str, &'a str)>>,
}

impl Deref for Vector<'_> {
    type Target = Record;

    fn deref(&self) -> &Record {
        self.record
    }
}

impl<'a> Vector<'a> {
    fn new(record: &'a Record) -> Self {
        let params = record.params.iter().map(|(key, _)| ("param", key.as_str()));
        let fields = record
            .expected
            .iter()
            .map(|(key, _)| ("field", key.as_str()));
        Self {
            record,
            unread: RefCell::new(params.chain(fields).collect()),
        }
    }

    fn read(&self, kind: &str, key: &str) {
        let mut unread = self.unread.borrow_mut();
        if let Some(index) = unread.iter().position(|unread| *unread == (kind, key)) {
            unread.remove(index);
        }
    }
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

fn param<'a>(record: &'a Vector<'_>, key: &str) -> &'a Param {
    record.read("param", key);
    record
        .params
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
        .unwrap_or_else(|| panic!("{}: missing param {key}", describe(record)))
}

fn size(record: &Vector<'_>, key: &str) -> usize {
    match param(record, key) {
        Param::Num(value) => *value,
        other => panic!("{}: {key} is not a size: {other:?}", describe(record)),
    }
}

fn byte_param<'a>(record: &'a Vector<'_>, key: &str) -> &'a [u8] {
    match param(record, key) {
        Param::Bytes(value) => value,
        other => panic!("{}: {key} is not hex: {other:?}", describe(record)),
    }
}

/// The bytes of an optional hex parameter.
fn byte_param_opt<'a>(record: &'a Vector<'_>, key: &str) -> Option<&'a [u8]> {
    let listed = record.params.iter().any(|(name, _)| name == key);
    listed.then(|| byte_param(record, key))
}

fn boolean(record: &Vector<'_>, key: &str) -> bool {
    match param(record, key) {
        Param::Bool(value) => *value,
        other => panic!("{}: {key} is not a boolean: {other:?}", describe(record)),
    }
}

/// Compares a status and the payload of its error with the last two cells of the record.
fn check_status(record: &Vector<'_>, status: StrfenceStatus, detail: &str) {
    let name = unsafe { CStr::from_ptr(strfence_status_name(status as u32)) }
        .to_str()
        .expect("status names are ASCII");
    assert_eq!(
        (name, detail),
        (record.status.as_str(), record.detail.as_str()),
        "{}",
        describe(record)
    );
}

/// The `valid_up_to,error_len,is_incomplete` payload of a slice error.
fn utf8_detail(err: &StrfenceUtf8Error) -> String {
    format!(
        "{},{},{}",
        err.valid_up_to, err.error_len, err.is_incomplete
    )
}

/// The `valid_up_to,error_len,is_incomplete` payload of a stream error.
fn stream_detail(err: &StrfenceStreamUtf8Error) -> String {
    format!(
        "{},{},{}",
        err.valid_up_to, err.error_len, err.is_incomplete
    )
}

/// Checks the status of a single call and returns whether there are fields to
/// compare; a failed call has none.
fn call_ok(record: &Vector<'_>, status: StrfenceStatus, err: &StrfenceUtf8Error) -> bool {
    let detail = match status {
        StrfenceStatus::InvalidUtf8 => utf8_detail(err),
        _ => String::from("-"),
    };
    check_status(record, status, &detail);
    status == StrfenceStatus::Ok
}

/// Runs the `*_trusted` twin of a call, which needs input that the call accepted
/// and must then agree with it.
fn check_twin<T: Debug + Default + PartialEq>(
    record: &Vector<'_>,
    status: StrfenceStatus,
    validated: &T,
    trusted: impl FnOnce(&mut T) -> StrfenceStatus,
) {
    if status == StrfenceStatus::Ok {
        let mut twin = T::default();
        let status = trusted(&mut twin);
        require!(record, status == StrfenceStatus::Ok, "trusted: {status:?}");
        assert_eq!(&twin, validated, "{}: trusted", describe(record));
    }
}

/// Compares what the C surface produced with the record, which must list exactly that.
fn check_fields(record: &Vector<'_>, observed: &[(&str, Observed)]) {
    for (key, actual) in observed {
        record.read("field", key);
        let (_, value) = record
            .expected
            .iter()
            .find(|(name, _)| name == key)
            .unwrap_or_else(|| panic!("{}: {key} is not listed", describe(record)));
        check_value(record, key, value, actual);
    }
}

/// Compares one expected value with what the C surface produced.
fn check_value(record: &Vector<'_>, key: &str, value: &Value, actual: &Observed) {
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
        (Value::Flags(expected), Observed::Flags(actual)) => {
            assert_eq!(expected, actual, "{}: {key}", describe(record));
        }
        (Value::Steps(expected), Observed::Steps(actual)) => {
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

/// Compares a whole script: its steps, its fields, and `OK` if no step failed.
/// Every failing step has already compared its own status.
fn check_script(
    record: &Vector<'_>,
    steps: Vec<Vec<Item>>,
    mut fields: Vec<(&'static str, Observed)>,
) {
    if !steps.iter().flatten().any(|item| *item == Item::Err) {
        check_status(record, StrfenceStatus::Ok, "-");
    }
    fields.push(("steps", Observed::Steps(steps)));
    check_fields(record, &fields);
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
fn destination(record: &Vector<'_>) -> Vec<u8> {
    vec![FILL; size(record, "dst_len")]
}

/// Checks that a NUL-terminated destination holds the payload, the `\0`, and
/// nothing else.
fn check_terminator(record: &Vector<'_>, dst: &[u8], written: usize, nul_terminated: bool) {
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
fn codepoint(record: &Vector<'_>) -> u32 {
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
    // Counted without the parser, which a consumer could call on part of the file.
    let held = GOLDEN
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .count();
    assert_eq!(statuses.len(), held, "records run against records held");
    // The generator can only produce these seven; ffi_tests.rs pins the other five names.
    for status in [
        "OK",
        "INVALID_UTF8",
        "ZERO_LIMIT",
        "CHARACTER_TOO_WIDE",
        "BUFFER_TOO_SMALL",
        "STREAM_FINISHED",
        "LIMIT_TOO_SMALL",
    ] {
        assert!(statuses.contains(&status), "no vector exercises {status}");
    }
}

/// A consumer that skips what it does not know passes for a surface it never checked.
#[test]
fn a_record_this_consumer_cannot_check_fails() {
    const CLAMP: &str = "truncate_utf8\t6162\tmax_bytes=1\t-\t\
        text=61;original_len=2;dropped_bytes=1;was_truncated=true\tOK\t-";
    const REFUSED: &str = "truncate_utf8\tff\tmax_bytes=1\t-\t-\tINVALID_UTF8\t0,1,false";
    const SCRIPT: &str =
        "Utf8StreamValidator\t61\t-\tpush:61,finish\t[ok]>[ok];total_bytes=1\tOK\t-";
    let parse = |line: &str| vectors::parse(&format!("# records: 1\n{line}\n")).remove(0);
    const CHUNKS: &str = "chunk_utf8_markdown\t6162\tmax_bytes=1\t-\t\
        chunks=61|62;bodies=61|62;reopens=false|false;closes=false|false\tOK\t-";
    for intact in [CLAMP, REFUSED, SCRIPT, CHUNKS] {
        run_record(&parse(intact));
    }
    for (intact, old, new, complaint) in [
        (CLAMP, "truncate_utf8", "truncate", "no C mapping for op"),
        (CLAMP, "=1\t", "=1,end=1\t", r#"[("param", "end")]"#),
        (CLAMP, "text=", "end=1;text=", r#"[("field", "end")]"#),
        (CLAMP, "\tOK", ";text=62\tOK", r#"[("field", "text")]"#),
        (CLAMP, "original_len=2;", "", "original_len is not listed"),
        (CLAMP, "OK\t-", "OK\t0,1,false", r#"("OK", "0,1,false")"#),
        (REFUSED, "-\tI", "text=-\tI", r#"[("field", "text")]"#),
        (REFUSED, "false", "true", r#"("INVALID_UTF8", "0,1,true")"#),
        (SCRIPT, "61\t-", "61\tend=1", r#"[("param", "end")]"#),
        (SCRIPT, "=1\t", "=1;end=1\t", r#"[("field", "end")]"#),
        (SCRIPT, "[ok]>", "[err]>", "[[Err], [Ok]]"),
        (SCRIPT, "OK\t-", "STREAM_FINISHED\t-", "STREAM_FINISHED"),
        (CHUNKS, "closes=false", "closes=true", "closes"),
    ] {
        let doctored = intact.replace(old, new);
        assert_ne!(doctored, intact, "{old:?} is not in the record");
        let record = parse(&doctored);
        let panic = catch_unwind(|| run_record(&record)).expect_err(&doctored);
        let message = panic.downcast::<String>().expect("a formatted panic");
        assert!(message.contains(complaint), "{doctored:?}: {message}");
    }
}

/// Drives one record through the C surface, which fails if anything in it is left unread.
fn run_record(record: &Record) {
    let vector = Vector::new(record);
    run_op(&vector);
    let unread = vector.unread.into_inner();
    assert!(
        unread.is_empty(),
        "{}: unknown to this consumer: {unread:?}",
        describe(record)
    );
}

fn run_op(record: &Vector<'_>) {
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
        | "clamp_utf8_max_lines_for_suffix"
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
        | "clamp_utf8_chars"
        | "clamp_utf8_chars_for_suffix"
        | "floor_char_boundary" => run_core(record),
        "chunk_utf8" => run_chunks(record),
        "clamp_str_markdown"
        | "clamp_str_markdown_for_suffix"
        | "clamp_utf8_markdown"
        | "clamp_utf8_markdown_for_suffix" => run_markdown(record),
        "chunk_str_markdown" | "chunk_utf8_markdown" => run_markdown_chunks(record),
        other => panic!("no C mapping for op {other}"),
    }
}

/// Truncation, scalar clamping and boundaries, each with its `*_trusted` twin.
fn run_core(record: &Vector<'_>) {
    let input = record.input.as_slice();
    let (data, len) = (input.as_ptr(), input.len());
    let mut err = StrfenceUtf8Error::default();
    let mut res = StrfenceClampResult::default();
    let (status, observed) = match record.op.as_str() {
        "truncate_utf8" | "truncate_str" => {
            let max = size(record, "max_bytes");
            let status = unsafe { strfence_truncate_utf8(data, len, max, &mut res, &mut err) };
            check_twin(record, status, &res, |twin| unsafe {
                strfence_truncate_utf8_trusted(data, len, max, twin)
            });
            (status, clamp_observed(input, &res))
        }
        "clamp_utf8_for_suffix" | "clamp_str_for_suffix" => {
            let max = size(record, "max_bytes");
            let suffix = size(record, "suffix_bytes");
            let status = unsafe {
                strfence_clamp_utf8_for_suffix(data, len, max, suffix, &mut res, &mut err)
            };
            check_twin(record, status, &res, |twin| unsafe {
                strfence_clamp_utf8_for_suffix_trusted(data, len, max, suffix, twin)
            });
            (status, clamp_observed(input, &res))
        }
        "clamp_utf8_chars" | "clamp_str_chars" => {
            let max = size(record, "max_chars");
            let status = unsafe { strfence_clamp_chars(data, len, max, &mut res, &mut err) };
            check_twin(record, status, &res, |twin| unsafe {
                strfence_clamp_chars_trusted(data, len, max, twin)
            });
            (status, clamp_observed(input, &res))
        }
        "clamp_utf8_chars_for_suffix" | "clamp_str_chars_for_suffix" => {
            let max = size(record, "max_chars");
            let suffix = size(record, "suffix_chars");
            let status = unsafe {
                strfence_clamp_chars_for_suffix(data, len, max, suffix, &mut res, &mut err)
            };
            check_twin(record, status, &res, |twin| unsafe {
                strfence_clamp_chars_for_suffix_trusted(data, len, max, suffix, twin)
            });
            (status, clamp_observed(input, &res))
        }
        "floor_char_boundary" => {
            let index = size(record, "index");
            let mut boundary = 0;
            let status =
                unsafe { strfence_floor_char_boundary(data, len, index, &mut boundary, &mut err) };
            check_twin(record, status, &boundary, |twin| unsafe {
                strfence_floor_char_boundary_trusted(data, len, index, twin)
            });
            (status, vec![("boundary", Observed::Num(boundary))])
        }
        other => panic!("no core mapping for {other}"),
    };
    if !call_ok(record, status, &err) {
        return;
    }
    check_fields(record, &observed);
}

/// Checks the status of a chunking call and returns whether there are chunks to compare.
fn chunks_ok(record: &Vector<'_>, status: StrfenceStatus, err: &StrfenceChunkError) -> bool {
    let detail = match status {
        StrfenceStatus::InvalidUtf8 => utf8_detail(&err.utf8),
        StrfenceStatus::CharacterTooWide | StrfenceStatus::LimitTooSmall => {
            format!("{},{},{}", err.offset, err.required, err.limit)
        }
        _ => String::from("-"),
    };
    check_status(record, status, &detail);
    status == StrfenceStatus::Ok
}

/// Complete-input chunking through the cursor.
fn run_chunks(record: &Vector<'_>) {
    let input = record.input.as_slice();
    let mut cursor = StrfenceChunkCursor {
        base: ptr::null(),
        total_len: 0,
        offset: 0,
        max_bytes: 0,
        magic: 0,
    };
    let mut err = StrfenceChunkError::default();
    let status = unsafe {
        strfence_chunk_utf8_init(
            &mut cursor,
            input.as_ptr(),
            input.len(),
            size(record, "max_bytes"),
            &mut err,
        )
    };
    if !chunks_ok(record, status, &err) {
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
    check_fields(record, &[("chunks", Observed::List(chunks))]);
}

/// Markdown previews: the plan, and the writer that has to follow the same plan.
fn run_markdown(record: &Vector<'_>) {
    let input = record.input.as_slice();
    let (data, len) = (input.as_ptr(), input.len());
    let max = size(record, "max_bytes");
    let suffix = if record.op.ends_with("_for_suffix") {
        Some(size(record, "suffix_bytes"))
    } else {
        None
    };
    let mut err = StrfenceUtf8Error::default();
    let mut plan = StrfenceMarkdownClampResult::default();
    let status = match suffix {
        None => unsafe { strfence_markdown_clamp(data, len, max, &mut plan, &mut err) },
        Some(suffix) => unsafe {
            strfence_markdown_clamp_for_suffix(data, len, max, suffix, &mut plan, &mut err)
        },
    };
    if !call_ok(record, status, &err) {
        return;
    }
    // Input that fits is kept whole, so a larger budget than its length changes nothing.
    let mut dst = vec![FILL; max.min(len)];
    let (out, room) = (dst.as_mut_ptr(), dst.len());
    let mut res = StrfenceMarkdownClampResult::default();
    let status = match suffix {
        None => unsafe { strfence_markdown_write_into(out, room, data, len, &mut res, &mut err) },
        Some(suffix) => unsafe {
            strfence_markdown_write_into_for_suffix(
                out, room, data, len, suffix, &mut res, &mut err,
            )
        },
    };
    require!(
        record,
        status == StrfenceStatus::Ok && res == plan,
        "the writer: {status:?}, {res:?}"
    );
    check_terminator(record, &dst, res.rendered_len, false);
    check_fields(
        record,
        &[
            ("text", Observed::Bytes(dst[..res.rendered_len].to_vec())),
            ("body", Observed::Bytes(input[..res.retained_len].to_vec())),
            ("rendered_len", Observed::Num(res.rendered_len)),
            ("original_len", Observed::Num(res.original_len)),
            ("dropped_bytes", Observed::Num(res.dropped_bytes)),
            ("was_truncated", Observed::Bool(res.was_truncated)),
            ("closes_fence", Observed::Bool(res.closes_fence)),
        ],
    );
}

/// Markdown chunking, with every chunk first refused for lack of room.
fn run_markdown_chunks(record: &Vector<'_>) {
    let input = record.input.as_slice();
    let max = size(record, "max_bytes");
    let mut storage = aligned_storage::<{ MARKDOWN_CHUNKER_STORAGE_SIZE / 8 }>();
    let chunker = storage.as_mut_ptr().cast::<StrfenceMarkdownChunker>();
    let mut err = StrfenceChunkError::default();
    let status = unsafe {
        strfence_markdown_chunker_init(chunker, input.as_ptr(), input.len(), max, &mut err)
    };
    if !chunks_ok(record, status, &err) {
        return;
    }
    let next = |dst: &mut [u8]| {
        let (mut chunk, mut has_chunk) = (StrfenceMarkdownChunk::default(), false);
        let (out, room) = (dst.as_mut_ptr(), dst.len());
        let status = unsafe {
            strfence_markdown_chunker_next(chunker, out, room, &mut chunk, &mut has_chunk)
        };
        (status, chunk, has_chunk)
    };
    let (mut chunks, mut bodies) = (Vec::new(), Vec::new());
    let (mut reopens, mut closes) = (Vec::new(), Vec::new());
    let mut offset = 0;
    loop {
        let (status, chunk, has_chunk) = next(&mut []);
        require!(
            record,
            chunk.offset == offset,
            "a body starts there: {chunk:?}"
        );
        if !has_chunk {
            require!(
                record,
                status == StrfenceStatus::Ok,
                "at the end: {status:?}"
            );
            break;
        }
        require!(
            record,
            status == StrfenceStatus::BufferTooSmall && chunk.rendered_len <= max,
            "without room: {status:?}, {chunk:?}"
        );
        let mut dst = vec![FILL; chunk.rendered_len + 1];
        let written = next(&mut dst);
        require!(
            record,
            written == (StrfenceStatus::Ok, chunk, true),
            "with room: {written:?}, sized {chunk:?}"
        );
        check_terminator(record, &dst, chunk.rendered_len, false);
        dst.truncate(chunk.rendered_len);
        chunks.push(dst);
        bodies.push(input[offset..offset + chunk.body_len].to_vec());
        offset += chunk.body_len;
        reopens.push(chunk.reopens_fence);
        closes.push(chunk.closes_fence);
    }
    require!(record, offset == input.len(), "the bodies are the input");
    check_fields(
        record,
        &[
            ("chunks", Observed::List(chunks)),
            ("bodies", Observed::List(bodies)),
            ("reopens", Observed::Flags(reopens)),
            ("closes", Observed::Flags(closes)),
        ],
    );
}

/// Line and word previews plus UTF-16 budgets; all of them validate the whole buffer.
fn run_preview_utf16(record: &Vector<'_>) {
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
        "clamp_utf8_max_lines_for_suffix" => {
            let status = unsafe {
                strfence_preview_clamp_max_lines_for_suffix(
                    input.as_ptr(),
                    input.len(),
                    size(record, "max_lines"),
                    size(record, "max_bytes"),
                    size(record, "suffix_bytes"),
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
fn run_wire(record: &Vector<'_>) {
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
fn run_cstr(record: &Vector<'_>) {
    let input = record.input.as_slice();
    let mut err = StrfenceUtf8Error::default();
    let (status, observed) = match record.op.as_str() {
        "clamp_utf8_until_nul" => {
            let mut res = StrfenceClampResult::default();
            let (data, len) = (input.as_ptr(), input.len());
            let max = size(record, "max_bytes");
            let status =
                unsafe { strfence_cstr_clamp_until_nul(data, len, max, &mut res, &mut err) };
            check_twin(record, status, &res, |twin| unsafe {
                strfence_cstr_clamp_until_nul_trusted(data, len, max, twin)
            });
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
            let mut observed = cstr_write_observed(&dst, &res);
            if record.op == "write_cstr_prefix" {
                require!(record, !res.suffix_applied, "no suffix was configured");
            } else {
                observed.push(("suffix_applied", Observed::Bool(res.suffix_applied)));
            }
            (status, observed)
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

/// The `StrfenceCStrWriteResult` fields both prefix writers report.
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
fn run_hygiene(record: &Vector<'_>) {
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
    let op = record.op.as_str();
    let observed = if op.starts_with("is_") {
        vec![("result", Observed::Bool(found))]
    } else if op.starts_with("contains_") {
        vec![("found", Observed::Bool(found))]
    } else if matched.found {
        let scalar = char::from_u32(matched.codepoint).expect("a match is a scalar value");
        let mut observed = vec![
            ("found", Observed::Bool(true)),
            ("offset", Observed::Num(matched.byte_offset)),
        ];
        if op == "first_bare_cr" {
            require!(record, scalar == '\r', "a bare CR, got {scalar:?}");
        } else {
            observed.push(("char", Observed::Bytes(scalar.to_string().into_bytes())));
        }
        observed
    } else {
        let miss = StrfenceHygieneMatch::default();
        assert_eq!(matched, miss, "{}: a miss is zeroed", describe(record));
        vec![("found", Observed::Bool(false))]
    };
    check_fields(record, &observed);
}

/// Narrows a `u64` stream count; every vector stream is a few bytes long.
fn narrow(value: u64) -> usize {
    usize::try_from(value).expect("vector counts fit usize")
}

/// What a step without chunks reports: `ok`, or `err` after comparing the error.
fn step_item(
    record: &Vector<'_>,
    status: StrfenceStatus,
    err: &StrfenceStreamUtf8Error,
) -> Vec<Item> {
    if status == StrfenceStatus::Ok {
        return vec![Item::Ok];
    }
    check_status(record, status, &stream_detail(err));
    vec![Item::Err]
}

/// `Utf8StreamValidator`: an in-place handle over push steps and at most one finish.
fn run_validator(record: &Vector<'_>) {
    let mut store = aligned_storage::<16>();
    let vptr = store.as_mut_ptr().cast::<StrfenceUtf8Validator>();
    assert_eq!(
        unsafe { strfence_utf8_validator_init(vptr) },
        StrfenceStatus::Ok,
        "{}",
        describe(record)
    );
    let mut serr = StrfenceStreamUtf8Error::default();
    let mut total = 0;
    let mut steps = Vec::new();
    for step in &record.steps {
        let status = match step {
            Step::Push(bytes) => {
                let status = unsafe {
                    strfence_utf8_validator_push(vptr, bytes.as_ptr(), bytes.len(), &mut serr)
                };
                assert_eq!(
                    unsafe { strfence_utf8_validator_total_bytes(vptr, &mut total) },
                    StrfenceStatus::Ok
                );
                status
            }
            Step::Finish => {
                let mut finished = 0;
                let status =
                    unsafe { strfence_utf8_validator_finish(vptr, &mut finished, &mut serr) };
                if status == StrfenceStatus::Ok {
                    assert_eq!(finished, total, "{}", describe(record));
                }
                status
            }
            other => panic!("{}: {other:?} is not a validator step", describe(record)),
        };
        steps.push(step_item(record, status, &serr));
    }
    unsafe { strfence_utf8_validator_deinit(vptr) };
    let fields = vec![("total_bytes", Observed::Num(narrow(total)))];
    check_script(record, steps, fields);
}

/// `StreamClamper`: an in-place handle borrowing a prefix buffer of `max_bytes`
/// bytes and an optional suffix.
fn run_clamper(record: &Vector<'_>) {
    let mut prefix = vec![FILL; size(record, "max_bytes")];
    let suffix = byte_param_opt(record, "suffix_hex");
    let mut store = aligned_storage::<24>();
    let cptr = store.as_mut_ptr().cast::<StrfenceStreamClamper>();
    let init = match suffix {
        Some(suffix) => unsafe {
            strfence_stream_clamper_init_with_suffix(
                cptr,
                prefix.as_mut_ptr(),
                prefix.len(),
                suffix.as_ptr(),
                suffix.len(),
                ptr::null_mut(),
            )
        },
        None => unsafe { strfence_stream_clamper_init(cptr, prefix.as_mut_ptr(), prefix.len()) },
    };
    assert_eq!(init, StrfenceStatus::Ok, "{}", describe(record));
    let mut serr = StrfenceStreamUtf8Error::default();
    let mut total = 0;
    let mut clamped = Vec::new();
    let mut steps = Vec::new();
    for step in &record.steps {
        let status = match step {
            Step::Push(bytes) => {
                let status = unsafe {
                    strfence_stream_clamper_push(cptr, bytes.as_ptr(), bytes.len(), &mut serr)
                };
                assert_eq!(
                    unsafe { strfence_stream_clamper_total_bytes(cptr, &mut total) },
                    StrfenceStatus::Ok
                );
                status
            }
            Step::Finish => {
                let mut res = StrfenceStreamClampResult::default();
                let status = unsafe { strfence_stream_clamper_finish(cptr, &mut res, &mut serr) };
                if status == StrfenceStatus::Ok {
                    clamped = stream_clamp_observed(record, cptr, &res, suffix.is_some());
                }
                status
            }
            other => panic!("{}: {other:?} is not a clamper step", describe(record)),
        };
        steps.push(step_item(record, status, &serr));
    }
    unsafe { strfence_stream_clamper_deinit(cptr) };
    let mut fields = vec![("total_bytes", Observed::Num(narrow(total)))];
    fields.extend(clamped);
    check_script(record, steps, fields);
}

/// The `StrfenceStreamClampResult` fields and the text behind a finished clamper.
fn stream_clamp_observed(
    record: &Vector<'_>,
    cptr: *const StrfenceStreamClamper,
    res: &StrfenceStreamClampResult,
    suffixed: bool,
) -> Vec<(&'static str, Observed)> {
    let mut dptr: *const u8 = ptr::null();
    let mut dlen = 0;
    assert_eq!(
        unsafe { strfence_stream_clamper_data(cptr, &mut dptr, &mut dlen) },
        StrfenceStatus::Ok
    );
    require!(record, res.retained_len == dlen, "retained_len");
    let mut observed = vec![
        (
            "text",
            Observed::Bytes(unsafe { borrowed(dptr, dlen) }.to_vec()),
        ),
        ("original_len", Observed::Num(narrow(res.original_len))),
        ("dropped_bytes", Observed::Num(narrow(res.dropped_bytes))),
        ("was_truncated", Observed::Bool(res.was_truncated)),
    ];
    if suffixed {
        observed.extend([
            (
                "retained_prefix_bytes",
                Observed::Num(res.retained_prefix_bytes),
            ),
            ("written_bytes", Observed::Num(res.retained_len)),
            ("suffix_applied", Observed::Bool(res.suffix_applied)),
        ]);
    } else {
        require!(record, !res.suffix_applied, "no suffix was configured");
        require!(record, res.retained_prefix_bytes == dlen, "no suffix");
    }
    observed
}

/// Appends one emitted chunk to the collector behind `user_data`.
unsafe extern "C" fn record_chunk(chunk: *const u8, chunk_len: usize, user_data: *mut c_void) {
    let emitted = unsafe { &mut *user_data.cast::<Vec<Vec<u8>>>() };
    emitted.push(unsafe { borrowed(chunk, chunk_len) }.to_vec());
}

/// `StreamChunker`: an in-place handle over a caller chunk buffer in callback mode.
fn run_chunker(record: &Vector<'_>) {
    let mut chunk_buf = vec![0_u8; size(record, "max_bytes")];
    let mut store = aligned_storage::<24>();
    let kptr = store.as_mut_ptr().cast::<StrfenceStreamChunker>();
    let mut scerr = StrfenceStreamChunkError::default();
    let status = unsafe {
        strfence_stream_chunker_init(kptr, chunk_buf.as_mut_ptr(), chunk_buf.len(), &mut scerr)
    };
    let detail = |status, err: &StrfenceStreamChunkError| match status {
        StrfenceStatus::InvalidUtf8 => stream_detail(&err.utf8),
        StrfenceStatus::BufferTooSmall => err.provided_bytes.to_string(),
        _ => String::from("-"),
    };
    if status != StrfenceStatus::Ok {
        check_status(record, status, &detail(status, &scerr));
        return;
    }
    let mut steps = Vec::new();
    for step in &record.steps {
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
        let mut items: Vec<Item> = emitted.into_iter().map(Item::Bytes).collect();
        if status != StrfenceStatus::Ok {
            check_status(record, status, &detail(status, &scerr));
            items.push(Item::Err);
        }
        steps.push(items);
    }
    unsafe { strfence_stream_chunker_deinit(kptr) };
    check_script(record, steps, Vec::new());
}

/// Drives the `write` and `finish` steps of an incremental writer, none of which
/// can fail; `finish` is the last step and the caller reads the result afterwards.
fn drive_writer(
    record: &Vector<'_>,
    mut write_step: impl FnMut(&[u8]) -> StrfenceStatus,
    mut finish_step: impl FnMut() -> StrfenceStatus,
) -> Vec<Vec<Item>> {
    let mut steps = Vec::new();
    for step in &record.steps {
        let status = match step {
            Step::Write(bytes) => write_step(bytes),
            Step::Finish => finish_step(),
            other => panic!("{}: {other:?} is not a writer step", describe(record)),
        };
        assert_eq!(status, StrfenceStatus::Ok, "{}", describe(record));
        steps.push(vec![Item::Ok]);
    }
    steps
}

/// The five in-place writers over caller storage and a caller buffer.
fn run_writer(record: &Vector<'_>) {
    let mut dst = destination(record);
    let mut store = aligned_storage::<12>();
    let wptr = store.as_mut_ptr().cast::<StrfenceBoundedWriter>();
    let mut err = StrfenceUtf8Error::default();
    let suffix = byte_param_opt(record, "suffix_hex");
    let (steps, observed) = match record.op.as_str() {
        "BoundedWriter" => {
            let suffix = suffix.unwrap_or(&[]);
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
            let steps = drive_writer(record, write, finish);
            let observed = vec![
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
            ];
            (steps, observed)
        }
        "BoundedJsonWriter" | "BoundedUrlWriter" | "BoundedXmlWriter" => {
            let jptr = wptr.cast::<StrfenceJsonWriter>();
            let uptr = wptr.cast::<StrfenceUrlWriter>();
            let xptr = wptr.cast::<StrfenceXmlWriter>();
            let (out, cap) = (dst.as_mut_ptr(), dst.len());
            let init = match (record.op.as_str(), suffix) {
                ("BoundedJsonWriter", None) => unsafe { strfence_json_writer_init(jptr, out, cap) },
                ("BoundedUrlWriter", None) => unsafe { strfence_url_writer_init(uptr, out, cap) },
                (_, None) => unsafe { strfence_xml_writer_init(xptr, out, cap) },
                (op, Some(suffix)) => {
                    let (data, len) = (suffix.as_ptr(), suffix.len());
                    match op {
                        "BoundedJsonWriter" => unsafe {
                            strfence_json_writer_init_with_suffix(
                                jptr, out, cap, data, len, &mut err,
                            )
                        },
                        "BoundedUrlWriter" => unsafe {
                            strfence_url_writer_init_with_suffix(
                                uptr, out, cap, data, len, &mut err,
                            )
                        },
                        _ => unsafe {
                            strfence_xml_writer_init_with_suffix(
                                xptr, out, cap, data, len, &mut err,
                            )
                        },
                    }
                }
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
            let steps = drive_writer(record, write, finish);
            let mut observed = vec![
                ("text", Observed::Bytes(dst[..res.written_bytes].to_vec())),
                ("written_bytes", Observed::Num(res.written_bytes)),
                ("retained_raw_bytes", Observed::Num(res.retained_raw_bytes)),
                ("original_len", Observed::Num(res.original_len)),
                ("dropped_bytes", Observed::Num(res.dropped_bytes)),
                ("was_truncated", Observed::Bool(res.was_truncated)),
            ];
            if suffix.is_some() {
                observed.push(("suffix_applied", Observed::Bool(res.suffix_applied)));
            } else {
                require!(record, !res.suffix_applied, "no suffix was configured");
            }
            (steps, observed)
        }
        "BoundedCStrWriter" => {
            let cptr = wptr.cast::<StrfenceCStrWriter>();
            let sanitized = boolean(record, "nul_sanitized");
            let init = match suffix {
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
            let steps = drive_writer(record, write, finish);
            check_terminator(record, &dst, res.written_bytes, res.nul_terminated);
            let observed = vec![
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
            ];
            (steps, observed)
        }
        other => panic!("no writer mapping for {other}"),
    };
    check_script(record, steps, observed);
}

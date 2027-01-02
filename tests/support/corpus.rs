//! Generator for `tests/support/strfence-vectors.tsv`.
//!
//! [`corpus`] lists every vector in a fixed order and [`evaluate`] derives each
//! expected output through the public `strfence` API only, never crate
//! internals, so a core behaviour change fails the freshness test in
//! `tests/vectors.rs` instead of silently updating an expectation. [`oracle`]
//! works every answer out a second time without the core and the two must agree,
//! so regenerating the file cannot turn a core bug into an expectation. Only
//! this module needs the core; the schema it renders lives in `vectors`.

use core::fmt;
use core::str::{Utf8Error, from_utf8};
use std::string::String;
use std::vec::Vec;

use strfence::cstr::{CStrWriteResult, NulSanitizedPlan, NulSanitizedWriteResult, UntilNulPlan};
use strfence::csv::{CsvClampResult, CsvWriteResult};
use strfence::json::{EscapedClampResult, EscapedWriteResult};
use strfence::markdown::{MarkdownChunkError, MarkdownChunks, MarkdownPiece};
use strfence::stream::{
    StreamChunkError, StreamChunker, StreamClampResult, StreamClamper, StreamUtf8Error,
    Utf8StreamValidator,
};
use strfence::stream_encode::{
    BoundedCStrResult, BoundedCStrWriter, BoundedJsonWriter, BoundedUrlWriter, BoundedXmlWriter,
    EncodedWriteResult,
};
use strfence::url::{UrlClampResult, UrlWriteResult};
use strfence::utf16::Utf16ClampResult;
use strfence::writer::{BoundedWriteResult, BoundedWriter};
use strfence::xml::{XmlClampResult, XmlWriteResult};
use strfence::{
    ChunkError, ClampResult, chunk_utf8, clamp_str_chars, clamp_str_chars_for_suffix,
    clamp_str_for_suffix, clamp_utf8, clamp_utf8_chars, clamp_utf8_chars_for_suffix,
    clamp_utf8_for_suffix, cstr, csv, floor_char_boundary, hygiene, json, markdown, preview,
    truncate_str, url, utf16, xml,
};

use crate::vectors::{self, Item, Param, Record, Step, Value};

/// The byte every writer destination is prefilled with, so a zero byte can only
/// come from a written terminator.
const FILL: u8 = 0xAA;

/// One vector to evaluate: a single call or a script over one handle.
#[derive(Debug)]
pub struct Case {
    op: &'static str,
    input: Vec<u8>,
    params: Vec<(&'static str, Param)>,
    steps: Vec<Step>,
}

/// What the core produced for a case, before it is shaped into a [`Record`].
pub struct Expected {
    /// One result list per script step; empty for a single call.
    pub steps: Vec<Vec<Item>>,
    /// The final `key=value` fields.
    pub fields: Vec<(String, Value)>,
    /// The status name; `OK` unless a call failed.
    pub status: &'static str,
    /// The error payload, `-` for `OK`.
    pub detail: String,
}

type Fields = Vec<(String, Value)>;
type Outcome = Result<Fields, Failure>;

/// A core error mapped to the status vocabulary.
enum Failure {
    Utf8(Utf8Error),
    StreamUtf8(StreamUtf8Error),
    Chunk(ChunkError),
    StreamChunk(StreamChunkError),
    Markdown(MarkdownChunkError),
}

impl From<Utf8Error> for Failure {
    fn from(error: Utf8Error) -> Self {
        Self::Utf8(error)
    }
}

impl From<ChunkError> for Failure {
    fn from(error: ChunkError) -> Self {
        Self::Chunk(error)
    }
}

impl From<StreamUtf8Error> for Failure {
    fn from(error: StreamUtf8Error) -> Self {
        Self::StreamUtf8(error)
    }
}

impl From<StreamChunkError> for Failure {
    fn from(error: StreamChunkError) -> Self {
        Self::StreamChunk(error)
    }
}

impl From<MarkdownChunkError> for Failure {
    fn from(error: MarkdownChunkError) -> Self {
        Self::Markdown(error)
    }
}

impl Failure {
    /// The `strfence_status_name` string of the error.
    fn status(&self) -> &'static str {
        match self {
            Self::Utf8(_)
            | Self::StreamUtf8(_)
            | Self::Chunk(ChunkError::InvalidUtf8(_))
            | Self::StreamChunk(StreamChunkError::InvalidUtf8(_))
            | Self::Markdown(MarkdownChunkError::InvalidUtf8(_)) => "INVALID_UTF8",
            Self::Chunk(ChunkError::ZeroLimit) | Self::Markdown(MarkdownChunkError::ZeroLimit) => {
                "ZERO_LIMIT"
            }
            Self::Chunk(ChunkError::CharacterTooWide { .. }) => "CHARACTER_TOO_WIDE",
            Self::Markdown(MarkdownChunkError::LimitTooSmall { .. }) => "LIMIT_TOO_SMALL",
            Self::StreamChunk(StreamChunkError::BufferTooSmall { .. }) => "BUFFER_TOO_SMALL",
            Self::StreamChunk(StreamChunkError::Finished) => "STREAM_FINISHED",
            Self::StreamChunk(StreamChunkError::OffsetOverflow) => {
                panic!("OFFSET_OVERFLOW is not realizable through the public API")
            }
        }
    }

    /// The `detail` cell in the schema's fixed shapes.
    fn detail(&self) -> String {
        let utf8 = |valid_up_to: usize, error_len: Option<usize>| {
            format!(
                "{valid_up_to},{},{}",
                error_len.unwrap_or(0),
                error_len.is_none()
            )
        };
        let incomplete = |valid_up_to: u64, error_len: Option<u8>| {
            utf8(narrow(valid_up_to), error_len.map(usize::from))
        };
        match self {
            Self::Utf8(error) => utf8(error.valid_up_to(), error.error_len()),
            Self::StreamUtf8(error) => incomplete(error.valid_up_to(), error.error_len()),
            Self::Chunk(ChunkError::InvalidUtf8(error))
            | Self::Markdown(MarkdownChunkError::InvalidUtf8(error)) => {
                utf8(error.valid_up_to(), error.error_len())
            }
            Self::StreamChunk(StreamChunkError::InvalidUtf8(error)) => {
                incomplete(error.valid_up_to(), error.error_len())
            }
            Self::Chunk(ChunkError::CharacterTooWide {
                offset,
                required,
                limit,
            })
            | Self::Markdown(MarkdownChunkError::LimitTooSmall {
                offset,
                required,
                limit,
            }) => format!("{offset},{required},{limit}"),
            Self::StreamChunk(StreamChunkError::BufferTooSmall { provided }) => {
                provided.to_string()
            }
            _ => String::from("-"),
        }
    }
}

/// Builds a single-call case.
fn call(op: &'static str, input: &[u8], params: Vec<(&'static str, Param)>) -> Case {
    Case {
        op,
        input: input.to_vec(),
        params,
        steps: Vec::new(),
    }
}

/// Builds a script case: `input` is every push and write payload concatenated.
/// A validator, clamper or writer consumes itself on `finish`, so `finish` is
/// the last step of those scripts; only the chunker takes calls after it.
fn script(op: &'static str, params: Vec<(&'static str, Param)>, steps: Vec<Step>) -> Case {
    if op != "StreamChunker" {
        if let Some(position) = steps.iter().position(|step| matches!(step, Step::Finish)) {
            assert_eq!(
                position,
                steps.len() - 1,
                "{op}: finish must be the last step"
            );
        }
    }
    Case {
        op,
        input: vectors::payloads(&steps),
        params,
        steps,
    }
}

fn n(value: usize) -> Param {
    Param::Num(value)
}

fn bx(value: &[u8]) -> Param {
    Param::Bytes(value.to_vec())
}

fn flag(value: bool) -> Param {
    Param::Bool(value)
}

fn push(bytes: &[u8]) -> Step {
    Step::Push(bytes.to_vec())
}

fn write(bytes: &[u8]) -> Step {
    Step::Write(bytes.to_vec())
}

fn f(key: &str, value: usize) -> (String, Value) {
    (key.to_owned(), Value::Num(value))
}

fn f_text(text: &str) -> (String, Value) {
    ("text".to_owned(), Value::Bytes(text.as_bytes().to_vec()))
}

fn f_payload(bytes: &[u8]) -> (String, Value) {
    ("text".to_owned(), Value::Bytes(bytes.to_vec()))
}

fn f_bool(key: &str, value: bool) -> (String, Value) {
    (key.to_owned(), Value::Bool(value))
}

/// Narrows a `u64` stream count; the corpus streams are a few bytes long.
fn narrow(value: u64) -> usize {
    usize::try_from(value).expect("vector counts fit usize")
}

/// The `ClampResult` accessors.
fn clamp_fields(result: &ClampResult<'_>) -> Fields {
    vec![
        f_text(result.text()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("was_truncated", result.was_truncated()),
    ]
}

/// The `Utf16ClampResult` accessors.
fn utf16_fields(result: &Utf16ClampResult<'_>) -> Fields {
    vec![
        f_text(result.text()),
        f("utf16_len", result.utf16_len()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("was_truncated", result.was_truncated()),
    ]
}

/// The `EscapedClampResult` accessors.
fn json_fields(result: &EscapedClampResult<'_>) -> Fields {
    vec![
        f_text(result.text()),
        f("escaped_len", result.escaped_len()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("was_truncated", result.was_truncated()),
    ]
}

/// The `XmlClampResult` accessors.
fn xml_fields(result: &XmlClampResult<'_>) -> Fields {
    vec![
        f_text(result.text()),
        f("escaped_len", result.escaped_len()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("was_truncated", result.was_truncated()),
    ]
}

/// The `CsvClampResult` accessors.
fn csv_fields(result: &CsvClampResult<'_>) -> Fields {
    vec![
        f_text(result.text()),
        f("encoded_len", result.encoded_len()),
        f_bool("needs_quoting", result.needs_quoting()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("was_truncated", result.was_truncated()),
    ]
}

/// The `UrlClampResult` accessors.
fn url_fields(result: &UrlClampResult<'_>) -> Fields {
    vec![
        f_text(result.text()),
        f("encoded_len", result.encoded_len()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("was_truncated", result.was_truncated()),
    ]
}

/// The `EscapedWriteResult` accessors plus `dst[..written_bytes]`.
fn json_write_fields(result: &EscapedWriteResult, dst: &[u8]) -> Fields {
    vec![
        f_payload(&dst[..result.written_bytes()]),
        f("written_bytes", result.written_bytes()),
        f("raw_prefix_len", result.raw_prefix_len()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("was_truncated", result.was_truncated()),
    ]
}

/// The `XmlWriteResult` accessors plus `dst[..written_bytes]`.
fn xml_write_fields(result: &XmlWriteResult, dst: &[u8]) -> Fields {
    vec![
        f_payload(&dst[..result.written_bytes()]),
        f("written_bytes", result.written_bytes()),
        f("raw_prefix_len", result.raw_prefix_len()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("was_truncated", result.was_truncated()),
    ]
}

/// The `UrlWriteResult` accessors plus `dst[..written_bytes]`.
fn url_write_fields(result: &UrlWriteResult, dst: &[u8]) -> Fields {
    vec![
        f_payload(&dst[..result.written_bytes()]),
        f("written_bytes", result.written_bytes()),
        f("raw_prefix_len", result.raw_prefix_len()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("was_truncated", result.was_truncated()),
    ]
}

/// The `CsvWriteResult` accessors plus `dst[..written_bytes]`.
fn csv_write_fields(result: &CsvWriteResult, dst: &[u8]) -> Fields {
    vec![
        f_payload(&dst[..result.written_bytes()]),
        f("written_bytes", result.written_bytes()),
        f("raw_prefix_len", result.raw_prefix_len()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("quoted", result.quoted()),
        f_bool("was_truncated", result.was_truncated()),
    ]
}

/// The `CStrWriteResult` accessors plus the payload before the `\0`.
fn cstr_fields(result: &CStrWriteResult, dst: &[u8]) -> Fields {
    vec![
        f_payload(&dst[..result.written_bytes()]),
        f("written_bytes", result.written_bytes()),
        f("retained_prefix_bytes", result.retained_prefix_bytes()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("nul_terminated", result.nul_terminated()),
        f_bool("truncated_at_nul", result.truncated_at_nul()),
        f_bool("was_truncated", result.was_truncated()),
    ]
}

/// The `NulSanitizedPlan` accessors.
fn nul_sanitized_fields(result: &NulSanitizedPlan<'_>) -> Fields {
    vec![
        f_text(result.text()),
        f("sanitized_len", result.sanitized_len()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("had_nul", result.had_nul()),
        f_bool("was_truncated", result.was_truncated()),
    ]
}

/// The `NulSanitizedWriteResult` accessors plus the payload.
fn nul_sanitized_write_fields(result: &NulSanitizedWriteResult, dst: &[u8]) -> Fields {
    vec![
        f_payload(&dst[..result.written_bytes()]),
        f("written_bytes", result.written_bytes()),
        f("raw_prefix_len", result.raw_prefix_len()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("had_nul", result.had_nul()),
        f_bool("nul_terminated", result.nul_terminated()),
        f_bool("was_truncated", result.was_truncated()),
    ]
}

/// The `UntilNulPlan` accessors.
fn until_nul_fields(result: &UntilNulPlan<'_>) -> Fields {
    vec![
        f_text(result.text()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("was_truncated", result.was_truncated()),
        f_bool("stopped_at_nul", result.stopped_at_nul()),
    ]
}

/// The `BoundedWriteResult` accessors; `suffix_applied` is always listed
/// because the writer is suffix-capable.
fn bounded_fields(result: &BoundedWriteResult<'_>) -> Fields {
    vec![
        f_text(result.text()),
        f("written_bytes", result.written_bytes()),
        f("retained_prefix_bytes", result.retained_prefix_bytes()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("was_truncated", result.was_truncated()),
        f_bool("suffix_applied", result.suffix_applied()),
    ]
}

/// The `EncodedWriteResult` accessors; `suffix_applied` is listed only for a
/// case that configures a suffix.
fn encoded_fields(result: &EncodedWriteResult<'_>, suffix: Option<&str>) -> Fields {
    let mut fields = vec![
        f_text(result.text()),
        f("written_bytes", result.written_bytes()),
        f("retained_raw_bytes", result.retained_raw_bytes()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("was_truncated", result.was_truncated()),
    ];
    if suffix.is_some() {
        fields.push(f_bool("suffix_applied", result.suffix_applied()));
    } else {
        assert!(!result.suffix_applied(), "no suffix was configured");
    }
    fields
}

/// The `BoundedCStrResult` accessors; the raw byte count is listed as
/// `retained_prefix_bytes` like every suffix-capable op, and `suffix_applied`
/// is always listed.
fn cstr_writer_fields(result: &BoundedCStrResult<'_>) -> Fields {
    vec![
        f_text(result.text()),
        f("written_bytes", result.written_bytes()),
        f("retained_prefix_bytes", result.retained_raw_bytes()),
        f("original_len", result.original_len()),
        f("dropped_bytes", result.dropped_bytes()),
        f_bool("was_truncated", result.was_truncated()),
        f_bool("nul_terminated", result.nul_terminated()),
        f_bool("had_nul", result.had_nul()),
        f_bool("suffix_applied", result.suffix_applied()),
    ]
}

/// The `StreamClampResult` accessors; the three about a suffix are listed only
/// for a case that configures one.
fn stream_clamp_fields(result: &StreamClampResult<'_>, suffix: Option<&str>) -> Fields {
    let mut fields = vec![
        f_text(result.text()),
        f("original_len", narrow(result.original_len())),
        f("dropped_bytes", narrow(result.dropped_bytes())),
        f_bool("was_truncated", result.was_truncated()),
    ];
    if suffix.is_some() {
        fields.extend([
            f("retained_prefix_bytes", result.retained_prefix_bytes()),
            f("written_bytes", result.text().len()),
            f_bool("suffix_applied", result.suffix_applied()),
        ]);
    } else {
        assert!(!result.suffix_applied(), "no suffix was configured");
        assert_eq!(result.retained_prefix_bytes(), result.text().len());
    }
    fields
}

/// A fresh destination of `dst_len` bytes for a writer.
fn destination(case: &Case) -> Vec<u8> {
    vec![FILL; case.num("dst_len")]
}

/// Checks the writer contract shared by every destination: the payload is
/// followed by a `\0` exactly when the result says so.
fn check_terminator(dst: &[u8], written: usize, nul_terminated: bool) {
    if nul_terminated {
        assert_eq!(dst[written], 0, "the terminator must follow the payload");
    }
    assert!(
        dst[written + usize::from(nul_terminated)..]
            .iter()
            .all(|&byte| byte == FILL),
        "nothing may be written past the payload"
    );
}

/// What `write` puts into a destination of exactly `len` bytes, which has to be the `shown` text.
fn rendered(shown: &str, len: usize, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> Vec<u8> {
    let mut dst = vec![FILL; len];
    assert_eq!(write(&mut dst), Some(len), "rendered_len is what it takes");
    assert_eq!(dst, shown.as_bytes(), "write_into and Display agree");
    dst
}

fn markdown_fields(piece: &MarkdownPiece<'_>) -> Fields {
    let text = rendered(&piece.to_string(), piece.rendered_len(), |dst| {
        piece.write_into(dst)
    });
    vec![
        f_payload(&text),
        (
            "body".to_owned(),
            Value::Bytes(piece.body().as_bytes().to_vec()),
        ),
        f("rendered_len", piece.rendered_len()),
        f("original_len", piece.original_len()),
        f("dropped_bytes", piece.dropped_bytes()),
        f_bool("was_truncated", piece.was_truncated()),
        f_bool("closes_fence", piece.closes_fence()),
    ]
}

fn markdown_chunk_fields(chunks: &MarkdownChunks<'_>) -> Fields {
    let (mut texts, mut bodies) = (Vec::new(), Vec::new());
    let (mut reopens, mut closes) = (Vec::new(), Vec::new());
    let mut offset = 0;
    for chunk in chunks.clone() {
        assert_eq!(chunk.offset(), offset, "the bodies follow each other");
        offset += chunk.body().len();
        texts.push(rendered(&chunk.to_string(), chunk.rendered_len(), |dst| {
            chunk.write_into(dst)
        }));
        bodies.push(chunk.body().as_bytes().to_vec());
        reopens.push(chunk.reopens_fence());
        closes.push(chunk.closes_fence());
    }
    vec![
        ("chunks".to_owned(), Value::List(texts)),
        ("bodies".to_owned(), Value::List(bodies)),
        ("reopens".to_owned(), Value::Flags(reopens)),
        ("closes".to_owned(), Value::Flags(closes)),
    ]
}

impl Case {
    fn num(&self, key: &str) -> usize {
        match self.params.iter().find(|(name, _)| *name == key) {
            Some((_, Param::Num(value))) => *value,
            _ => panic!("{}: missing numeric param {key}", self.op),
        }
    }

    fn boolean(&self, key: &str) -> bool {
        match self.params.iter().find(|(name, _)| *name == key) {
            Some((_, Param::Bool(value))) => *value,
            _ => panic!("{}: missing boolean param {key}", self.op),
        }
    }

    /// The UTF-8 suffix of a `suffix_hex` param, when the case has one.
    fn suffix(&self) -> Option<&str> {
        self.params
            .iter()
            .find(|(name, _)| *name == "suffix_hex")
            .map(|(_, value)| match value {
                Param::Bytes(bytes) => from_utf8(bytes).expect("suffix_hex is valid UTF-8"),
                _ => panic!("{}: suffix_hex must be hex", self.op),
            })
    }

    /// The UTF-8 text of a str-named op; the corpus only pairs them with valid input.
    fn text(&self) -> &str {
        from_utf8(&self.input).expect("str-named ops take valid UTF-8")
    }
}

/// Lists every vector in a fixed order.
pub fn corpus() -> Vec<Case> {
    let mut cases = Vec::new();
    cases.extend(core_cases());
    cases.extend(stream_cases());
    cases.extend(preview_utf16_cases());
    cases.extend(wire_cases());
    cases.extend(cstr_cases());
    cases.extend(hygiene_cases());
    cases.extend(writer_cases());
    cases.extend(markdown_cases());
    cases.extend(fuzz_cases());
    cases
}

/// Renders the whole corpus through the core: the generator proper. Every answer
/// of the core has to be the one the oracle gives.
pub fn records() -> Vec<Record> {
    corpus()
        .into_iter()
        .map(|case| {
            let expected = evaluate(&case);
            oracle::check(&case, &expected);
            let mut pairs = Vec::new();
            if !expected.steps.is_empty() {
                pairs.push(("steps".to_owned(), Value::Steps(expected.steps.clone())));
            }
            pairs.extend(expected.fields.iter().cloned());
            Record {
                op: case.op.to_owned(),
                input: case.input,
                params: case
                    .params
                    .into_iter()
                    .map(|(key, value)| (key.to_owned(), value))
                    .collect(),
                steps: case.steps,
                expected: pairs,
                status: expected.status.to_owned(),
                detail: expected.detail,
            }
        })
        .collect()
}

/// Evaluates one case through the public core API.
pub fn evaluate(case: &Case) -> Expected {
    match case.op {
        "Utf8StreamValidator" => evaluate_validator(case),
        "StreamClamper" => evaluate_clamper(case),
        "StreamChunker" => evaluate_chunker(case),
        "BoundedWriter" | "BoundedJsonWriter" | "BoundedUrlWriter" | "BoundedXmlWriter"
        | "BoundedCStrWriter" => evaluate_writer(case),
        _ => {
            let outcome = evaluate_core(case)
                .or_else(|| evaluate_preview_utf16(case))
                .or_else(|| evaluate_wire(case))
                .or_else(|| evaluate_cstr(case))
                .or_else(|| evaluate_hygiene(case))
                .or_else(|| evaluate_markdown(case))
                .unwrap_or_else(|| panic!("unknown op {}", case.op));
            finish(outcome)
        }
    }
}

/// Shapes a single-call outcome.
fn finish(outcome: Outcome) -> Expected {
    match outcome {
        Ok(fields) => Expected {
            steps: Vec::new(),
            fields,
            status: "OK",
            detail: String::from("-"),
        },
        Err(failure) => Expected {
            steps: Vec::new(),
            fields: Vec::new(),
            status: failure.status(),
            detail: failure.detail(),
        },
    }
}

/// Shapes a script outcome; a later failure must repeat the first one exactly.
fn finish_script(steps: Vec<Vec<Item>>, fields: Fields, failure: Option<Failure>) -> Expected {
    match failure {
        None => Expected {
            steps,
            fields,
            status: "OK",
            detail: String::from("-"),
        },
        Some(first) => Expected {
            steps,
            fields,
            status: first.status(),
            detail: first.detail(),
        },
    }
}

/// The items of a step that emits nothing on success: `[ok]` or `[err]`.
fn record_step(result: Result<(), Failure>, failure: &mut Option<Failure>) -> Vec<Item> {
    match result {
        Ok(()) => vec![Item::Ok],
        Err(error) => {
            latch(error, failure);
            vec![Item::Err]
        }
    }
}

/// Latches `error` as the script failure, or checks that it repeats the first one.
fn latch(error: Failure, failure: &mut Option<Failure>) {
    match failure {
        None => *failure = Some(error),
        Some(first) => assert!(
            first.status() == error.status() && first.detail() == error.detail(),
            "a latched error must repeat the first one"
        ),
    }
}

/// Maps a fallible core result to fields, converting the error into a [`Failure`].
macro_rules! try_fields {
    ($result:expr, $fields:expr) => {
        match $result {
            Ok(value) => Ok($fields(&value)),
            Err(error) => Err(Failure::from(error)),
        }
    };
}

/// `truncate_*`, `clamp_*_chars*`, `floor_char_boundary` and `chunk_utf8`.
fn evaluate_core(case: &Case) -> Option<Outcome> {
    let input = case.input.as_slice();
    Some(match case.op {
        "truncate_utf8" => try_fields!(clamp_utf8(input, case.num("max_bytes")), clamp_fields),
        "clamp_utf8_for_suffix" => try_fields!(
            clamp_utf8_for_suffix(input, case.num("max_bytes"), case.num("suffix_bytes")),
            clamp_fields
        ),
        "truncate_str" => Ok(clamp_fields(&truncate_str(
            case.text(),
            case.num("max_bytes"),
        ))),
        "clamp_str_for_suffix" => Ok(clamp_fields(&clamp_str_for_suffix(
            case.text(),
            case.num("max_bytes"),
            case.num("suffix_bytes"),
        ))),
        "clamp_str_chars" => Ok(clamp_fields(&clamp_str_chars(
            case.text(),
            case.num("max_chars"),
        ))),
        "clamp_str_chars_for_suffix" => Ok(clamp_fields(&clamp_str_chars_for_suffix(
            case.text(),
            case.num("max_chars"),
            case.num("suffix_chars"),
        ))),
        "clamp_utf8_chars" => {
            try_fields!(clamp_utf8_chars(input, case.num("max_chars")), clamp_fields)
        }
        "clamp_utf8_chars_for_suffix" => try_fields!(
            clamp_utf8_chars_for_suffix(input, case.num("max_chars"), case.num("suffix_chars")),
            clamp_fields
        ),
        "floor_char_boundary" => Ok(vec![f(
            "boundary",
            floor_char_boundary(case.text(), case.num("index")),
        )]),
        "chunk_utf8" => try_fields!(
            chunk_utf8(input, case.num("max_bytes")),
            |chunks: &strfence::Chunks<'_>| {
                vec![(
                    "chunks".to_owned(),
                    Value::List(
                        chunks
                            .clone()
                            .map(|chunk| chunk.as_bytes().to_vec())
                            .collect(),
                    ),
                )]
            }
        ),
        _ => return None,
    })
}

/// Whether `op` is one of the `evaluate_preview_utf16` ops that take `&str` input.
fn is_preview_utf16_op(op: &str) -> bool {
    matches!(
        op,
        "clamp_str_lines"
            | "clamp_str_lines_for_suffix"
            | "clamp_str_max_lines"
            | "clamp_str_words"
            | "clamp_str_words_for_suffix"
            | "utf16_len"
            | "clamp_str_utf16"
            | "clamp_str_utf16_for_suffix"
    )
}

/// `preview::*` and `utf16::*`.
fn evaluate_preview_utf16(case: &Case) -> Option<Outcome> {
    if case.op == "clamp_utf8_max_lines_for_suffix" {
        return Some(try_fields!(
            preview::clamp_utf8_max_lines_for_suffix(
                &case.input,
                case.num("max_lines"),
                case.num("max_bytes"),
                case.num("suffix_bytes"),
            ),
            clamp_fields
        ));
    }
    if !is_preview_utf16_op(case.op) {
        return None;
    }
    let text = case.text();
    Some(match case.op {
        "clamp_str_lines" => Ok(clamp_fields(&preview::clamp_str_lines(
            text,
            case.num("max_bytes"),
        ))),
        "clamp_str_lines_for_suffix" => Ok(clamp_fields(&preview::clamp_str_lines_for_suffix(
            text,
            case.num("max_bytes"),
            case.num("suffix_bytes"),
        ))),
        "clamp_str_max_lines" => Ok(clamp_fields(&preview::clamp_str_max_lines(
            text,
            case.num("max_lines"),
            case.num("max_bytes"),
        ))),
        "clamp_str_words" => Ok(clamp_fields(&preview::clamp_str_words(
            text,
            case.num("max_bytes"),
        ))),
        "clamp_str_words_for_suffix" => Ok(clamp_fields(&preview::clamp_str_words_for_suffix(
            text,
            case.num("max_bytes"),
            case.num("suffix_bytes"),
        ))),
        "utf16_len" => Ok(vec![f("utf16_len", utf16::utf16_len(text))]),
        "clamp_str_utf16" => Ok(utf16_fields(&utf16::clamp_str_utf16(
            text,
            case.num("max_units"),
        ))),
        "clamp_str_utf16_for_suffix" => Ok(utf16_fields(&utf16::clamp_str_utf16_for_suffix(
            text,
            case.num("max_units"),
            case.num("suffix_units"),
        ))),
        _ => return None,
    })
}

/// The JSON, XML, CSV and URL budgets.
fn evaluate_wire(case: &Case) -> Option<Outcome> {
    let input = case.input.as_slice();
    let text = Case::text;
    Some(match case.op {
        "json_escaped_len" => Ok(vec![f("escaped_len", json::json_escaped_len(text(case)))]),
        "clamp_utf8_json_escaped" => try_fields!(
            json::clamp_utf8_json_escaped(input, case.num("max_escaped_bytes")),
            json_fields
        ),
        "clamp_utf8_json_escaped_for_suffix" => try_fields!(
            json::clamp_utf8_json_escaped_for_suffix(
                input,
                case.num("max_escaped_bytes"),
                case.num("suffix_escaped_bytes"),
            ),
            json_fields
        ),
        "write_json_escaped_into" => {
            let mut dst = destination(case);
            let result = json::write_json_escaped_into(&mut dst, text(case));
            Ok(json_write_fields(&result, &dst))
        }
        "xml_escaped_len" => Ok(vec![f("escaped_len", xml::xml_escaped_len(text(case)))]),
        "clamp_utf8_xml_escaped" => try_fields!(
            xml::clamp_utf8_xml_escaped(input, case.num("max_escaped_bytes")),
            xml_fields
        ),
        "clamp_utf8_xml_escaped_for_suffix" => try_fields!(
            xml::clamp_utf8_xml_escaped_for_suffix(
                input,
                case.num("max_escaped_bytes"),
                case.num("suffix_escaped_bytes"),
            ),
            xml_fields
        ),
        "write_xml_escaped_into" => {
            let mut dst = destination(case);
            let result = xml::write_xml_escaped_into(&mut dst, text(case));
            Ok(xml_write_fields(&result, &dst))
        }
        "csv_field_len" => Ok(vec![f("encoded_len", csv::csv_field_len(text(case)))]),
        "needs_csv_quoting" => Ok(vec![f_bool(
            "needs_quoting",
            csv::needs_csv_quoting(text(case)),
        )]),
        "clamp_utf8_csv_field" => try_fields!(
            csv::clamp_utf8_csv_field(input, case.num("max_encoded_bytes")),
            csv_fields
        ),
        "clamp_utf8_csv_field_for_suffix" => try_fields!(
            csv::clamp_utf8_csv_field_for_suffix(
                input,
                case.num("max_encoded_bytes"),
                case.num("suffix_bytes"),
            ),
            csv_fields
        ),
        "write_csv_field_into" => {
            let mut dst = destination(case);
            let result = csv::write_csv_field_into(&mut dst, text(case));
            Ok(csv_write_fields(&result, &dst))
        }
        "percent_encoded_len" => Ok(vec![f("encoded_len", url::percent_encoded_len(text(case)))]),
        "clamp_utf8_percent_encoded" => try_fields!(
            url::clamp_utf8_percent_encoded(input, case.num("max_encoded_bytes")),
            url_fields
        ),
        "clamp_utf8_percent_encoded_for_suffix" => try_fields!(
            url::clamp_utf8_percent_encoded_for_suffix(
                input,
                case.num("max_encoded_bytes"),
                case.num("suffix_encoded_bytes"),
            ),
            url_fields
        ),
        "write_percent_encoded_into" => {
            let mut dst = destination(case);
            let result = url::write_percent_encoded_into(&mut dst, text(case));
            Ok(url_write_fields(&result, &dst))
        }
        _ => return None,
    })
}

/// The NUL-fenced C-FFI family.
fn evaluate_cstr(case: &Case) -> Option<Outcome> {
    let input = case.input.as_slice();
    let text = Case::text;
    Some(match case.op {
        "clamp_utf8_until_nul" => try_fields!(
            cstr::clamp_utf8_until_nul(input, case.num("max_bytes")),
            clamp_fields
        ),
        "clamp_utf8_until_nul_plan" => try_fields!(
            cstr::clamp_utf8_until_nul_plan(input, case.num("max_bytes")),
            until_nul_fields
        ),
        "clamp_utf8_until_nul_for_suffix" => try_fields!(
            cstr::clamp_utf8_until_nul_for_suffix(
                input,
                case.num("max_bytes"),
                case.num("suffix_bytes"),
            ),
            until_nul_fields
        ),
        "write_cstr_prefix" => {
            let mut dst = destination(case);
            let result = cstr::write_cstr_prefix(&mut dst, text(case));
            check_terminator(&dst, result.written_bytes(), result.nul_terminated());
            Ok(cstr_fields(&result, &dst))
        }
        "write_cstr_prefix_for_suffix" => {
            let mut dst = destination(case);
            let suffix = case.suffix().unwrap_or_default();
            let result = cstr::write_cstr_prefix_for_suffix(&mut dst, text(case), suffix);
            check_terminator(&dst, result.written_bytes(), result.nul_terminated());
            let mut fields = cstr_fields(&result, &dst);
            fields.push(f_bool("suffix_applied", result.suffix_applied()));
            Ok(fields)
        }
        "clamp_utf8_nul_sanitized" => try_fields!(
            cstr::clamp_utf8_nul_sanitized(input, case.num("max_bytes")),
            nul_sanitized_fields
        ),
        "clamp_utf8_nul_sanitized_for_suffix" => try_fields!(
            cstr::clamp_utf8_nul_sanitized_for_suffix(
                input,
                case.num("max_bytes"),
                case.num("suffix_bytes"),
            ),
            nul_sanitized_fields
        ),
        "write_nul_sanitized" => {
            let mut dst = destination(case);
            let result =
                cstr::write_nul_sanitized(&mut dst, text(case), case.boolean("nul_terminate"));
            check_terminator(&dst, result.written_bytes(), result.nul_terminated());
            Ok(nul_sanitized_write_fields(&result, &dst))
        }
        _ => return None,
    })
}

/// Whether `op` is one of the hygiene scans or predicates, which take `&str`.
fn evaluate_markdown(case: &Case) -> Option<Outcome> {
    let input = case.input.as_slice();
    let max_bytes = || case.num("max_bytes");
    let suffix_bytes = || case.num("suffix_bytes");
    Some(match case.op {
        "clamp_str_markdown" => Ok(markdown_fields(&markdown::clamp_str_markdown(
            case.text(),
            max_bytes(),
        ))),
        "clamp_str_markdown_for_suffix" => Ok(markdown_fields(
            &markdown::clamp_str_markdown_for_suffix(case.text(), max_bytes(), suffix_bytes()),
        )),
        "clamp_utf8_markdown" => try_fields!(
            markdown::clamp_utf8_markdown(input, max_bytes()),
            markdown_fields
        ),
        "clamp_utf8_markdown_for_suffix" => try_fields!(
            markdown::clamp_utf8_markdown_for_suffix(input, max_bytes(), suffix_bytes()),
            markdown_fields
        ),
        "chunk_str_markdown" => try_fields!(
            markdown::chunk_str_markdown(case.text(), max_bytes()),
            markdown_chunk_fields
        ),
        "chunk_utf8_markdown" => try_fields!(
            markdown::chunk_utf8_markdown(input, max_bytes()),
            markdown_chunk_fields
        ),
        _ => return None,
    })
}

fn is_hygiene_op(op: &str) -> bool {
    op.starts_with("first_") || op.starts_with("contains_") || op.starts_with("is_")
}

/// The hygiene scans and the per-scalar predicates.
fn evaluate_hygiene(case: &Case) -> Option<Outcome> {
    if !is_hygiene_op(case.op) {
        return None;
    }
    let text = case.text();
    let found = |offset: Option<usize>| match offset {
        None => vec![f_bool("found", false)],
        Some(offset) => vec![f_bool("found", true), f("offset", offset)],
    };
    let found_char = |hit: Option<(usize, char)>| match hit {
        None => vec![f_bool("found", false)],
        Some((offset, scalar)) => {
            let mut encoded = [0_u8; 4];
            vec![
                f_bool("found", true),
                f("offset", offset),
                (
                    "char".to_owned(),
                    Value::Bytes(scalar.encode_utf8(&mut encoded).as_bytes().to_vec()),
                ),
            ]
        }
    };
    let scalar = || {
        let mut chars = text.chars();
        let scalar = chars.next().expect("a predicate takes one scalar");
        assert!(
            chars.next().is_none(),
            "a predicate takes exactly one scalar"
        );
        scalar
    };
    Some(match case.op {
        "first_bidi_control" => Ok(found_char(hygiene::first_bidi_control(text))),
        "contains_bidi_control" => Ok(vec![f_bool("found", hygiene::contains_bidi_control(text))]),
        "first_unsafe_display_control" => {
            Ok(found_char(hygiene::first_unsafe_display_control(text)))
        }
        "contains_unsafe_display_control" => Ok(vec![f_bool(
            "found",
            hygiene::contains_unsafe_display_control(text),
        )]),
        "first_line_separator_control" => {
            Ok(found_char(hygiene::first_line_separator_control(text)))
        }
        "contains_line_separator_control" => Ok(vec![f_bool(
            "found",
            hygiene::contains_line_separator_control(text),
        )]),
        "first_bare_cr" => Ok(found(hygiene::first_bare_cr(text))),
        "contains_bare_cr" => Ok(vec![f_bool("found", hygiene::contains_bare_cr(text))]),
        "is_bidi_control" => Ok(vec![f_bool("result", hygiene::is_bidi_control(scalar()))]),
        "is_unsafe_display_control" => Ok(vec![f_bool(
            "result",
            hygiene::is_unsafe_display_control(scalar()),
        )]),
        "is_line_separator_control" => Ok(vec![f_bool(
            "result",
            hygiene::is_line_separator_control(scalar()),
        )]),
        _ => return None,
    })
}

/// `Utf8StreamValidator`: push steps, then at most one finish. `total_bytes` is
/// read after every push, so it is the count after the last one.
fn evaluate_validator(case: &Case) -> Expected {
    let mut validator = Some(Utf8StreamValidator::new());
    let mut steps = Vec::new();
    let mut fields = Vec::new();
    let mut failure = None;
    for step in &case.steps {
        let items = match step {
            Step::Push(bytes) => {
                let live = validator.as_mut().expect("no step after finish");
                let result = live.push(bytes);
                fields = vec![f("total_bytes", narrow(live.total_bytes()))];
                record_step(result.map_err(Failure::StreamUtf8), &mut failure)
            }
            Step::Finish => {
                let result = validator.take().expect("finish once").finish();
                record_step(
                    result.map(|_| ()).map_err(Failure::StreamUtf8),
                    &mut failure,
                )
            }
            other => panic!("{other:?} is not a validator step"),
        };
        steps.push(items);
    }
    finish_script(steps, fields, failure)
}

/// `StreamClamper` over a prefix buffer of `max_bytes` bytes, with an optional
/// suffix; a successful finish adds the `StreamClampResult` accessors.
fn evaluate_clamper(case: &Case) -> Expected {
    let mut prefix = vec![FILL; case.num("max_bytes")];
    let suffix = case.suffix();
    let mut clamper = Some(match suffix {
        Some(suffix) => StreamClamper::with_suffix(&mut prefix, suffix),
        None => StreamClamper::new(&mut prefix),
    });
    let mut steps = Vec::new();
    let mut fields = Vec::new();
    let mut failure = None;
    for step in &case.steps {
        let items = match step {
            Step::Push(bytes) => {
                let live = clamper.as_mut().expect("no step after finish");
                let result = live.push(bytes);
                fields = vec![f("total_bytes", narrow(live.total_bytes()))];
                record_step(result.map_err(Failure::StreamUtf8), &mut failure)
            }
            Step::Finish => match clamper.take().expect("finish once").finish() {
                Ok(result) => {
                    fields.extend(stream_clamp_fields(&result, suffix));
                    vec![Item::Ok]
                }
                Err(error) => {
                    latch(Failure::StreamUtf8(error), &mut failure);
                    vec![Item::Err]
                }
            },
            other => panic!("{other:?} is not a clamper step"),
        };
        steps.push(items);
    }
    finish_script(steps, fields, failure)
}

/// `StreamChunker` over a chunk buffer of `max_bytes` bytes; a buffer under
/// four bytes fails the constructor and leaves nothing else to report.
fn evaluate_chunker(case: &Case) -> Expected {
    let mut buffer = vec![0_u8; case.num("max_bytes")];
    let mut chunker = match StreamChunker::new(&mut buffer) {
        Ok(chunker) => chunker,
        Err(error) => return finish(Err(Failure::StreamChunk(error))),
    };
    let mut steps = Vec::new();
    let mut failure = None;
    for step in &case.steps {
        let mut emitted: Vec<Vec<u8>> = Vec::new();
        let mut emit = |chunk: &str| emitted.push(chunk.as_bytes().to_vec());
        let result = match step {
            Step::Push(bytes) => chunker.push(bytes, &mut emit),
            Step::Flush => chunker.flush(&mut emit),
            Step::Finish => chunker.finish(&mut emit),
            Step::Recover => match chunker.recover() {
                Some(chunk) => {
                    emitted.push(chunk.as_bytes().to_vec());
                    Ok(())
                }
                None => Ok(()),
            },
            Step::Write(_) => panic!("StreamChunker takes no write step"),
        };
        let mut items: Vec<Item> = emitted.into_iter().map(Item::Bytes).collect();
        match result {
            Ok(()) => {}
            Err(error) => {
                latch(Failure::StreamChunk(error), &mut failure);
                items.push(Item::Err);
            }
        }
        steps.push(items);
    }
    finish_script(steps, Vec::new(), failure)
}

/// Runs a writer script: every `write` reports `ok`, and `finish` reports the
/// fields of the finalized result.
fn run_writer<W: fmt::Write>(
    case: &Case,
    mut writer: W,
    finish_with: impl FnOnce(W) -> Fields,
) -> Expected {
    let mut steps = Vec::new();
    let mut fields = Vec::new();
    for step in &case.steps {
        match step {
            Step::Write(bytes) => {
                writer
                    .write_str(from_utf8(bytes).expect("writer input is valid UTF-8"))
                    .expect("bounded writers are infallible");
                steps.push(vec![Item::Ok]);
            }
            Step::Finish => {
                fields = finish_with(writer);
                steps.push(vec![Item::Ok]);
                break;
            }
            other => panic!("{other:?} is not a writer step"),
        }
    }
    finish_script(steps, fields, None)
}

/// The five incremental writers, each with an optional suffix.
fn evaluate_writer(case: &Case) -> Expected {
    let mut dst = destination(case);
    let suffix = case.suffix();
    match case.op {
        "BoundedWriter" => match suffix {
            Some(suffix) => run_writer(
                case,
                BoundedWriter::with_suffix(&mut dst, suffix),
                |writer| bounded_fields(&writer.finish()),
            ),
            None => run_writer(case, BoundedWriter::new(&mut dst), |writer| {
                bounded_fields(&writer.finish())
            }),
        },
        "BoundedJsonWriter" => {
            let writer = match suffix {
                Some(suffix) => BoundedJsonWriter::with_suffix(&mut dst, suffix),
                None => BoundedJsonWriter::new(&mut dst),
            };
            run_writer(case, writer, |writer| {
                encoded_fields(&writer.finish(), suffix)
            })
        }
        "BoundedUrlWriter" => {
            let writer = match suffix {
                Some(suffix) => BoundedUrlWriter::with_suffix(&mut dst, suffix),
                None => BoundedUrlWriter::new(&mut dst),
            };
            run_writer(case, writer, |writer| {
                encoded_fields(&writer.finish(), suffix)
            })
        }
        "BoundedXmlWriter" => {
            let writer = match suffix {
                Some(suffix) => BoundedXmlWriter::with_suffix(&mut dst, suffix),
                None => BoundedXmlWriter::new(&mut dst),
            };
            run_writer(case, writer, |writer| {
                encoded_fields(&writer.finish(), suffix)
            })
        }
        "BoundedCStrWriter" => evaluate_cstr_writer(case, &mut dst),
        _ => panic!("{} is not a writer op", case.op),
    }
}

/// `BoundedCStrWriter` under both NUL policies, with an optional suffix.
fn evaluate_cstr_writer(case: &Case, dst: &mut [u8]) -> Expected {
    let finish_with = |writer: BoundedCStrWriter<'_, '_>| cstr_writer_fields(&writer.finish());
    match (case.boolean("nul_sanitized"), case.suffix()) {
        (false, Some(suffix)) => run_writer(
            case,
            BoundedCStrWriter::until_nul_with_suffix(dst, suffix),
            finish_with,
        ),
        (false, None) => run_writer(case, BoundedCStrWriter::until_nul(dst), finish_with),
        (true, Some(suffix)) => run_writer(
            case,
            BoundedCStrWriter::nul_sanitized_with_suffix(dst, suffix),
            finish_with,
        ),
        (true, None) => run_writer(case, BoundedCStrWriter::nul_sanitized(dst), finish_with),
    }
}

/// Byte-level and scalar-count truncation with and without a reserved suffix.
fn truncate_cases() -> Vec<Case> {
    let cafe = b"caf\xc3\xa9!";
    let crab = b"a\xf0\x9f\xa6\x80b";
    let scalars = b"a\xc3\xa9\xe2\x82\xac\xf0\x9f\xa6\x80z";
    vec![
        call("truncate_utf8", cafe, vec![("max_bytes", n(4))]),
        call("truncate_utf8", cafe, vec![("max_bytes", n(6))]),
        call("truncate_utf8", cafe, vec![("max_bytes", n(0))]),
        call("truncate_utf8", crab, vec![("max_bytes", n(3))]),
        call("truncate_utf8", crab, vec![("max_bytes", n(5))]),
        call("truncate_utf8", crab, vec![("max_bytes", n(usize::MAX))]),
        call("truncate_utf8", b"a\x00b", vec![("max_bytes", n(2))]),
        call("truncate_utf8", b"a\x00b", vec![("max_bytes", n(3))]),
        call("truncate_utf8", b"okay\xff", vec![("max_bytes", n(2))]),
        call("truncate_utf8", b"\xed\xa0\x80", vec![("max_bytes", n(1))]),
        call("truncate_utf8", b"ok\xc3", vec![("max_bytes", n(2))]),
        call("truncate_utf8", b"\xc0\x80", vec![("max_bytes", n(1))]),
        call("truncate_utf8", b"\xf0\x9f\xa6", vec![("max_bytes", n(1))]),
        call("truncate_utf8", b"\xe2\x82\xac", vec![("max_bytes", n(2))]),
        call("truncate_utf8", b"", vec![("max_bytes", n(0))]),
        call("truncate_utf8", b"\xe0\x80\x80", vec![("max_bytes", n(1))]),
        call(
            "clamp_utf8_for_suffix",
            b"caf\xc3\xa9 world",
            vec![("max_bytes", n(7)), ("suffix_bytes", n(3))],
        ),
        call(
            "clamp_utf8_for_suffix",
            b"hello",
            vec![("max_bytes", n(5)), ("suffix_bytes", n(3))],
        ),
        call(
            "clamp_utf8_for_suffix",
            b"hello",
            vec![("max_bytes", n(2)), ("suffix_bytes", n(5))],
        ),
        call(
            "clamp_utf8_for_suffix",
            crab,
            vec![("max_bytes", n(5)), ("suffix_bytes", n(3))],
        ),
        call(
            "clamp_utf8_for_suffix",
            b"ok\xff",
            vec![("max_bytes", n(1)), ("suffix_bytes", n(3))],
        ),
        call("truncate_str", cafe, vec![("max_bytes", n(4))]),
        call(
            "truncate_str",
            b"error: caf\xc3\xa9",
            vec![("max_bytes", n(10))],
        ),
        call("truncate_str", b"", vec![("max_bytes", n(0))]),
        call(
            "truncate_str",
            b"\xf0\x9f\xa6\x80",
            vec![("max_bytes", n(2))],
        ),
        call("truncate_str", b"abc", vec![("max_bytes", n(usize::MAX))]),
        call(
            "clamp_str_for_suffix",
            b"caf\xc3\xa9 world",
            vec![("max_bytes", n(7)), ("suffix_bytes", n(3))],
        ),
        call(
            "clamp_str_for_suffix",
            b"abcdefghij",
            vec![("max_bytes", n(8)), ("suffix_bytes", n(3))],
        ),
        call("clamp_str_chars", scalars, vec![("max_chars", n(3))]),
        call("clamp_str_chars", scalars, vec![("max_chars", n(5))]),
        call("clamp_str_chars", scalars, vec![("max_chars", n(0))]),
        call("clamp_str_chars", b"ab", vec![("max_chars", n(usize::MAX))]),
        call(
            "clamp_str_chars_for_suffix",
            scalars,
            vec![("max_chars", n(4)), ("suffix_chars", n(3))],
        ),
        call(
            "clamp_str_chars_for_suffix",
            scalars,
            vec![("max_chars", n(5)), ("suffix_chars", n(3))],
        ),
        call(
            "clamp_str_chars_for_suffix",
            b"hello",
            vec![("max_chars", n(2)), ("suffix_chars", n(5))],
        ),
        call(
            "clamp_str_chars_for_suffix",
            b"hello",
            vec![("max_chars", n(2)), ("suffix_chars", n(1))],
        ),
    ]
}

/// Scalar-count truncation of raw bytes, whose tail is validated past the cut.
fn utf8_chars_cases() -> Vec<Case> {
    let plain = |input: &[u8], max_chars: usize| {
        call("clamp_utf8_chars", input, vec![("max_chars", n(max_chars))])
    };
    let suffixed = |input: &[u8], max_chars: usize, suffix_chars: usize| {
        let params = vec![
            ("max_chars", n(max_chars)),
            ("suffix_chars", n(suffix_chars)),
        ];
        call("clamp_utf8_chars_for_suffix", input, params)
    };
    let scalars = b"a\xc3\xa9\xe2\x82\xac\xf0\x9f\xa6\x80z";
    let crabs = b"\xf0\x9f\xa6\x80\xf0\x9f\xa6\x80\xf0\x9f\xa6\x80";
    vec![
        plain(scalars, 3),
        plain(scalars, 5),
        plain(scalars, 0),
        plain(scalars, usize::MAX),
        plain(crabs, 2),
        plain(crabs, 3),
        plain(b"ok\xff", 1),
        plain(b"ok\xc3", 2),
        plain(b"ok\xc3", 0),
        suffixed(scalars, 4, 3),
        suffixed(scalars, 5, 3),
        suffixed(scalars, 4, 0),
        suffixed(scalars, 4, 1),
        suffixed(crabs, 2, 1),
        suffixed(b"hello", 2, 5),
        suffixed(b"hello", 3, 3),
        suffixed(b"ok\xff", 1, 3),
    ]
}

/// `floor_char_boundary` and complete-input chunking.
fn boundary_chunk_cases() -> Vec<Case> {
    let cafe = b"caf\xc3\xa9!";
    let crab = b"a\xf0\x9f\xa6\x80b";
    vec![
        call("floor_char_boundary", b"caf\xc3\xa9", vec![("index", n(4))]),
        call(
            "floor_char_boundary",
            b"\xf0\x9f\xa6\x80",
            vec![("index", n(2))],
        ),
        call(
            "floor_char_boundary",
            b"abc",
            vec![("index", n(usize::MAX))],
        ),
        call("floor_char_boundary", b"", vec![("index", n(0))]),
        call("floor_char_boundary", crab, vec![("index", n(5))]),
        call("chunk_utf8", cafe, vec![("max_bytes", n(4))]),
        call("chunk_utf8", b"", vec![("max_bytes", n(1))]),
        call("chunk_utf8", b"abcdef", vec![("max_bytes", n(2))]),
        call(
            "chunk_utf8",
            b"Go\xf0\x9f\xa6\x80!",
            vec![("max_bytes", n(3))],
        ),
        call("chunk_utf8", b"abc", vec![("max_bytes", n(0))]),
        call("chunk_utf8", b"abcdef\xff", vec![("max_bytes", n(2))]),
        call("chunk_utf8", b"abc", vec![("max_bytes", n(usize::MAX))]),
    ]
}

/// Truncation, scalar clamping, boundaries and complete-input chunking.
fn core_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    cases.extend(truncate_cases());
    cases.extend(utf8_chars_cases());
    cases.extend(boundary_chunk_cases());
    cases
}

/// `Utf8StreamValidator` scripts over split scalars, latched errors and incomplete ends.
fn validator_cases() -> Vec<Case> {
    let none = Vec::new();
    vec![
        script(
            "Utf8StreamValidator",
            none.clone(),
            vec![push(b"abc"), push(b"de\xffgh"), Step::Finish],
        ),
        script(
            "Utf8StreamValidator",
            none.clone(),
            vec![push(b"abc"), push(b"de\xff"), push(b"abc")],
        ),
        script(
            "Utf8StreamValidator",
            none.clone(),
            vec![push(b"ok\xc3"), Step::Finish],
        ),
        script("Utf8StreamValidator", none.clone(), vec![push(b"abc")]),
        script(
            "Utf8StreamValidator",
            none.clone(),
            vec![push(b"\xed"), push(b"\xa0\x80"), Step::Finish],
        ),
        script(
            "Utf8StreamValidator",
            none.clone(),
            vec![push(b"ab"), push(b""), Step::Finish],
        ),
    ]
}

/// `StreamClamper` scripts over split scalars and the prefix cap.
fn clamper_cases() -> Vec<Case> {
    let chunker = |max_bytes: usize| vec![("max_bytes", n(max_bytes))];
    vec![
        script(
            "StreamClamper",
            chunker(4),
            vec![push(b"caf"), push(b"\xc3\xa9 world"), Step::Finish],
        ),
        script(
            "StreamClamper",
            chunker(4),
            vec![push(b"caf\xc3"), Step::Finish],
        ),
        script(
            "StreamClamper",
            chunker(4),
            vec![push(b"caf\xc3\xa9!"), Step::Finish],
        ),
        script(
            "StreamClamper",
            chunker(4),
            vec![push(b"a\xf0\x9f"), push(b"\xa6\x80"), Step::Finish],
        ),
        script("StreamClamper", chunker(0), vec![push(b"ab"), Step::Finish]),
        script(
            "StreamClamper",
            chunker(4),
            vec![push(b"\xff"), Step::Finish],
        ),
        script(
            "StreamClamper",
            chunker(4),
            vec![push(b"abc"), push(b"de\xff"), Step::Finish],
        ),
        script(
            "StreamClamper",
            chunker(2),
            vec![push(b"abcd"), Step::Finish],
        ),
        script(
            "StreamClamper",
            chunker(1),
            vec![push(b"\xc3\xa9"), Step::Finish],
        ),
    ]
}

/// `StreamClamper` scripts with a truncation suffix, which a stream that fits never gains.
fn suffixed_clamper_cases() -> Vec<Case> {
    let clamper = |max_bytes: usize, suffix: &[u8], steps: Vec<Step>| {
        let params = vec![("max_bytes", n(max_bytes)), ("suffix_hex", bx(suffix))];
        script("StreamClamper", params, steps)
    };
    vec![
        clamper(
            7,
            b"...",
            vec![push(b"caf\xc3\xa9"), push(b" world"), Step::Finish],
        ),
        clamper(
            7,
            b"...",
            vec![push(b"caf\xc3\xa9"), push(b"!!"), Step::Finish],
        ),
        clamper(
            8,
            b"...",
            vec![push(b"abcde"), push(b"fghij"), Step::Finish],
        ),
        clamper(
            6,
            b"\xe2\x80\xa6",
            vec![push(b"ab\xc3"), push(b"\xa9cdef"), Step::Finish],
        ),
        clamper(4, b"", vec![push(b"caf\xc3\xa9"), Step::Finish]),
        clamper(2, b".....", vec![push(b"abc"), Step::Finish]),
        clamper(3, b"...", vec![push(b"abcd"), Step::Finish]),
        clamper(
            4,
            b"...",
            vec![push(b"abcdef"), push(b"\xff"), Step::Finish],
        ),
        clamper(4, b"...", vec![push(b"abcde\xc3"), Step::Finish]),
        clamper(4, b"...", vec![push(b"abcdef")]),
    ]
}

/// `StreamChunker` scripts over flush, recovery, finish-after-finish and a buffer under four bytes.
fn chunker_cases() -> Vec<Case> {
    let chunker = |max_bytes: usize| vec![("max_bytes", n(max_bytes))];
    vec![
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"ab\xc3"), Step::Flush, push(b"\xa9!"), Step::Finish],
        ),
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"a"), Step::Finish, Step::Finish],
        ),
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"abcdef\xff"), Step::Recover, Step::Recover],
        ),
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"abcdef\xff"), Step::Recover, push(b"a")],
        ),
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"abcd"), Step::Finish, Step::Recover],
        ),
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"ef\xc3"), Step::Finish, Step::Recover],
        ),
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"caf\xc3\xa9!"), Step::Finish],
        ),
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"ab"), push(b"cd"), push(b"ef")],
        ),
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"a\xf0\x9f\xa6\x80"), Step::Finish],
        ),
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"ab"), Step::Flush, Step::Flush],
        ),
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"\xff"), Step::Flush, Step::Finish, Step::Recover],
        ),
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"abcdef\xff"), Step::Flush, Step::Finish],
        ),
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"abc"), push(b"\xff"), Step::Recover],
        ),
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"\xf0\x9f"), push(b"\xa6"), Step::Finish],
        ),
        script(
            "StreamChunker",
            chunker(4),
            vec![push(b"\xf0\x9f"), push(b"\xa6\x80!"), Step::Finish],
        ),
        call("StreamChunker", b"", chunker(3)),
        call("StreamChunker", b"", chunker(0)),
    ]
}

/// Validator, clamper and chunker scripts over split scalars, failures and recovery.
fn stream_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    cases.extend(validator_cases());
    cases.extend(clamper_cases());
    cases.extend(suffixed_clamper_cases());
    cases.extend(chunker_cases());
    cases
}

/// Line and word previews.
fn preview_cases() -> Vec<Case> {
    let lines = b"alpha\r\nbeta\r\ngamma";
    vec![
        call("clamp_str_lines", lines, vec![("max_bytes", n(9))]),
        call("clamp_str_lines", lines, vec![("max_bytes", n(6))]),
        call(
            "clamp_str_lines",
            b"caf\xc3\xa9-long-line",
            vec![("max_bytes", n(4))],
        ),
        call("clamp_str_lines", lines, vec![("max_bytes", n(0))]),
        call(
            "clamp_str_lines_for_suffix",
            lines,
            vec![("max_bytes", n(12)), ("suffix_bytes", n(3))],
        ),
        call(
            "clamp_str_max_lines",
            b"l1\nl2\nl3\n",
            vec![("max_lines", n(2)), ("max_bytes", n(100))],
        ),
        call(
            "clamp_str_max_lines",
            b"l1\nl2\nl3\n",
            vec![("max_lines", n(2)), ("max_bytes", n(4))],
        ),
        call(
            "clamp_str_words",
            b"zero allocation utf8 preview",
            vec![("max_bytes", n(18))],
        ),
        call(
            "clamp_str_words",
            b"zero allocation utf8 preview",
            vec![("max_bytes", n(3))],
        ),
        call("clamp_str_words", b"a b", vec![("max_bytes", n(3))]),
        call(
            "clamp_str_words_for_suffix",
            b"zero allocation utf8 preview",
            vec![("max_bytes", n(18)), ("suffix_bytes", n(3))],
        ),
        call(
            "clamp_str_words_for_suffix",
            b"zero allocation utf8 preview",
            vec![("max_bytes", n(18)), ("suffix_bytes", n(0))],
        ),
    ]
}

/// The combined line and byte cap of raw bytes, with a reserved suffix.
fn utf8_max_lines_cases() -> Vec<Case> {
    let suffixed = |input: &[u8], max_lines: usize, max_bytes: usize, suffix_bytes: usize| {
        let params = vec![
            ("max_lines", n(max_lines)),
            ("max_bytes", n(max_bytes)),
            ("suffix_bytes", n(suffix_bytes)),
        ];
        call("clamp_utf8_max_lines_for_suffix", input, params)
    };
    let lines = b"one\ntwo\nthree";
    vec![
        suffixed(lines, 2, 64, 3),
        suffixed(lines, 2, usize::MAX, 3),
        suffixed(lines, 2, 8, 3),
        suffixed(lines, 2, 7, 0),
        suffixed(lines, 2, 3, 5),
        suffixed(lines, 0, 9, 3),
        suffixed(b"one\ntwo", 2, 7, 3),
        suffixed(b"caf\xc3\xa9-long-line", 1, 7, 3),
        suffixed(b"ab\r\ncd\r\nef", 2, 6, 3),
        suffixed(b"a\nb\xff", 1, 1, 0),
        suffixed(b"a\n\xff", 0, 8, 3),
    ]
}

/// UTF-16 code-unit budgets.
fn utf16_cases() -> Vec<Case> {
    let japanese = b"\xe6\x97\xa5\xe6\x9c\xac\xe8\xaa\x9e";
    vec![
        call("utf16_len", b"hello", none()),
        call("utf16_len", b"caf\xc3\xa9", none()),
        call(
            "utf16_len",
            b"a\xc3\xa9\xe2\x82\xac\xf0\x9f\xa6\x80",
            none(),
        ),
        call("utf16_len", b"", none()),
        call(
            "clamp_str_utf16",
            b"a\xf0\x9f\xa6\x80b",
            vec![("max_units", n(2))],
        ),
        call(
            "clamp_str_utf16",
            b"a\xf0\x9f\xa6\x80b",
            vec![("max_units", n(3))],
        ),
        call(
            "clamp_str_utf16",
            b"a\xf0\x9f\xa6\x80b",
            vec![("max_units", n(usize::MAX))],
        ),
        call("clamp_str_utf16", japanese, vec![("max_units", n(3))]),
        call(
            "clamp_str_utf16",
            b"\xf0\x9f\xa6\x80",
            vec![("max_units", n(1))],
        ),
        call(
            "clamp_str_utf16_for_suffix",
            b"\xe6\x97\xa5\xe6\x9c\xac\xe8\xaa\x9e!",
            vec![("max_units", n(3)), ("suffix_units", n(1))],
        ),
        call(
            "clamp_str_utf16_for_suffix",
            b"a\xf0\x9f\xa6\x80bc",
            vec![("max_units", n(4)), ("suffix_units", n(1))],
        ),
        call(
            "clamp_str_utf16_for_suffix",
            b"hello",
            vec![("max_units", n(2)), ("suffix_units", n(5))],
        ),
        call(
            "clamp_str_utf16_for_suffix",
            japanese,
            vec![("max_units", n(3)), ("suffix_units", n(1))],
        ),
    ]
}

/// Line and word previews plus UTF-16 budgets.
fn preview_utf16_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    cases.extend(preview_cases());
    cases.extend(utf8_max_lines_cases());
    cases.extend(utf16_cases());
    cases
}

fn none() -> Vec<(&'static str, Param)> {
    Vec::new()
}

/// JSON-escaped budgets.
fn json_cases() -> Vec<Case> {
    vec![
        call("json_escaped_len", b"caf\xc3\xa9", none()),
        call("json_escaped_len", b"a\"b\nc\x00", none()),
        call(
            "clamp_utf8_json_escaped",
            b"a\x00b",
            vec![("max_escaped_bytes", n(6))],
        ),
        call(
            "clamp_utf8_json_escaped",
            b"a\"\xf0\x9f\xa6\x80",
            vec![("max_escaped_bytes", n(6))],
        ),
        call(
            "clamp_utf8_json_escaped",
            b"caf\xc3\xa9",
            vec![("max_escaped_bytes", n(5))],
        ),
        call(
            "clamp_utf8_json_escaped",
            b"ok\xff",
            vec![("max_escaped_bytes", n(2))],
        ),
        call(
            "clamp_utf8_json_escaped_for_suffix",
            b"a\"bc",
            vec![("max_escaped_bytes", n(4)), ("suffix_escaped_bytes", n(3))],
        ),
        call(
            "clamp_utf8_json_escaped_for_suffix",
            b"a\"b",
            vec![("max_escaped_bytes", n(4)), ("suffix_escaped_bytes", n(3))],
        ),
        call(
            "write_json_escaped_into",
            b"a\"\xf0\x9f\xa6\x80",
            vec![("dst_len", n(6))],
        ),
        call(
            "write_json_escaped_into",
            b"abcdef",
            vec![("dst_len", n(3))],
        ),
        call("write_json_escaped_into", b"a\"b", vec![("dst_len", n(6))]),
        call("write_json_escaped_into", b"abc", vec![("dst_len", n(0))]),
    ]
}

/// XML/HTML-escaped budgets.
fn xml_cases() -> Vec<Case> {
    vec![
        call("xml_escaped_len", b"&<>\"'", none()),
        call(
            "clamp_utf8_xml_escaped",
            b"a\"b",
            vec![("max_escaped_bytes", n(6))],
        ),
        call(
            "clamp_utf8_xml_escaped",
            b"a<b",
            vec![("max_escaped_bytes", n(5))],
        ),
        call(
            "clamp_utf8_xml_escaped",
            b"<",
            vec![("max_escaped_bytes", n(4))],
        ),
        call(
            "clamp_utf8_xml_escaped",
            b"a&b\xff",
            vec![("max_escaped_bytes", n(1))],
        ),
        call(
            "clamp_utf8_xml_escaped_for_suffix",
            b"a&bc",
            vec![("max_escaped_bytes", n(6)), ("suffix_escaped_bytes", n(3))],
        ),
        call(
            "write_xml_escaped_into",
            b"a&\xf0\x9f\xa6\x80",
            vec![("dst_len", n(8))],
        ),
        call("write_xml_escaped_into", b"&", vec![("dst_len", n(5))]),
        call("write_xml_escaped_into", b"<", vec![("dst_len", n(0))]),
    ]
}

/// RFC 4180 CSV field budgets.
fn csv_cases() -> Vec<Case> {
    vec![
        call("csv_field_len", b"a\"b", none()),
        call("csv_field_len", b"a,b", none()),
        call("needs_csv_quoting", b"caf\xc3\xa9 123", none()),
        call("needs_csv_quoting", b"say \"hi\"", none()),
        call("needs_csv_quoting", b"line1\nline2", none()),
        call(
            "clamp_utf8_csv_field",
            b"a,b",
            vec![("max_encoded_bytes", n(4))],
        ),
        call(
            "clamp_utf8_csv_field",
            b"\"a",
            vec![("max_encoded_bytes", n(3))],
        ),
        call(
            "clamp_utf8_csv_field",
            b"\"a",
            vec![("max_encoded_bytes", n(4))],
        ),
        call(
            "clamp_utf8_csv_field",
            b"a,b",
            vec![("max_encoded_bytes", n(5))],
        ),
        call(
            "clamp_utf8_csv_field",
            b"a,b\xff",
            vec![("max_encoded_bytes", n(1))],
        ),
        call(
            "clamp_utf8_csv_field_for_suffix",
            b"a,bc",
            vec![("max_encoded_bytes", n(5)), ("suffix_bytes", n(3))],
        ),
        call(
            "clamp_utf8_csv_field_for_suffix",
            b"a,bcdef",
            vec![("max_encoded_bytes", n(8)), ("suffix_bytes", n(3))],
        ),
        call("write_csv_field_into", b"a\"b", vec![("dst_len", n(5))]),
        call("write_csv_field_into", b"abcdef", vec![("dst_len", n(3))]),
        call("write_csv_field_into", b"a,b", vec![("dst_len", n(4))]),
        call("write_csv_field_into", b"abc", vec![("dst_len", n(0))]),
    ]
}

/// RFC 3986 percent-encoded budgets.
fn url_cases() -> Vec<Case> {
    vec![
        call("percent_encoded_len", b"\xf0\x9f\xa6\x80", none()),
        call("percent_encoded_len", b"-._~/", none()),
        call(
            "clamp_utf8_percent_encoded",
            b"a\xf0\x9f\xa6\x80",
            vec![("max_encoded_bytes", n(12))],
        ),
        call(
            "clamp_utf8_percent_encoded",
            b"a b",
            vec![("max_encoded_bytes", n(5))],
        ),
        call(
            "clamp_utf8_percent_encoded",
            b"okay\xff",
            vec![("max_encoded_bytes", n(2))],
        ),
        call(
            "clamp_utf8_percent_encoded_for_suffix",
            b"caf\xc3\xa9!",
            vec![("max_encoded_bytes", n(9)), ("suffix_encoded_bytes", n(3))],
        ),
        call(
            "write_percent_encoded_into",
            b"a \xc3\xa9",
            vec![("dst_len", n(8))],
        ),
        call(
            "write_percent_encoded_into",
            b"-._~/",
            vec![("dst_len", n(7))],
        ),
        call(
            "write_percent_encoded_into",
            b"abcdef",
            vec![("dst_len", n(3))],
        ),
        call(
            "write_percent_encoded_into",
            b"a b",
            vec![("dst_len", n(5))],
        ),
        call(
            "write_percent_encoded_into",
            b"abc",
            vec![("dst_len", n(0))],
        ),
    ]
}

/// JSON, XML, CSV and URL measurement, clamping and writing.
fn wire_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    cases.extend(json_cases());
    cases.extend(xml_cases());
    cases.extend(csv_cases());
    cases.extend(url_cases());
    cases
}

/// NUL-fenced and NUL-sanitized clamps and plans.
fn cstr_clamp_cases() -> Vec<Case> {
    vec![
        call(
            "clamp_utf8_until_nul",
            b"caf\xc3\xa9\x00tail",
            vec![("max_bytes", n(16))],
        ),
        call("clamp_utf8_until_nul", b"a\x00b", vec![("max_bytes", n(2))]),
        call(
            "clamp_utf8_until_nul",
            b"ok\x00\xff",
            vec![("max_bytes", n(1))],
        ),
        call(
            "clamp_utf8_until_nul_plan",
            b"ab\x00c",
            vec![("max_bytes", n(10))],
        ),
        call(
            "clamp_utf8_until_nul_plan",
            b"ab\x00c",
            vec![("max_bytes", n(2))],
        ),
        call(
            "clamp_utf8_until_nul_for_suffix",
            b"abcdefghij",
            vec![("max_bytes", n(8)), ("suffix_bytes", n(3))],
        ),
        call(
            "clamp_utf8_until_nul_for_suffix",
            b"abcdef\x00gh",
            vec![("max_bytes", n(8)), ("suffix_bytes", n(3))],
        ),
        call(
            "clamp_utf8_nul_sanitized",
            b"a\x00b",
            vec![("max_bytes", n(8))],
        ),
        call(
            "clamp_utf8_nul_sanitized",
            b"a\x00bc",
            vec![("max_bytes", n(5))],
        ),
        call(
            "clamp_utf8_nul_sanitized",
            b"a\x00b\xff",
            vec![("max_bytes", n(1))],
        ),
        call(
            "clamp_utf8_nul_sanitized_for_suffix",
            b"a\x00bcdef",
            vec![("max_bytes", n(8)), ("suffix_bytes", n(3))],
        ),
    ]
}

/// NUL-fenced and NUL-sanitized writers.
fn cstr_write_cases() -> Vec<Case> {
    let dots = bx(b"...");
    vec![
        call("write_cstr_prefix", b"caf\xc3\xa9", vec![("dst_len", n(5))]),
        call("write_cstr_prefix", b"ab\x00cd", vec![("dst_len", n(8))]),
        call("write_cstr_prefix", b"abc", vec![("dst_len", n(1))]),
        call("write_cstr_prefix", b"abc", vec![("dst_len", n(0))]),
        call(
            "write_cstr_prefix_for_suffix",
            b"caf\xc3\xa9",
            vec![("dst_len", n(5)), ("suffix_hex", dots.clone())],
        ),
        call(
            "write_cstr_prefix_for_suffix",
            b"ab\x00cd",
            vec![("dst_len", n(8)), ("suffix_hex", dots.clone())],
        ),
        call(
            "write_cstr_prefix_for_suffix",
            b"abcdef",
            vec![("dst_len", n(5)), ("suffix_hex", bx(b"....."))],
        ),
        call(
            "write_cstr_prefix_for_suffix",
            b"ab",
            vec![("dst_len", n(6)), ("suffix_hex", dots)],
        ),
        call(
            "write_nul_sanitized",
            b"a\x00bc",
            vec![("dst_len", n(6)), ("nul_terminate", flag(true))],
        ),
        call(
            "write_nul_sanitized",
            b"a\x00bc",
            vec![("dst_len", n(6)), ("nul_terminate", flag(false))],
        ),
        call(
            "write_nul_sanitized",
            b"abc",
            vec![("dst_len", n(0)), ("nul_terminate", flag(true))],
        ),
        call(
            "write_nul_sanitized",
            b"abc",
            vec![("dst_len", n(3)), ("nul_terminate", flag(false))],
        ),
    ]
}

/// NUL-fenced and NUL-sanitized C-FFI buffers.
fn cstr_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    cases.extend(cstr_clamp_cases());
    cases.extend(cstr_write_cases());
    cases
}

/// Display hygiene scans and the per-scalar predicates. Every scan sees a hit
/// and a clean input, and each clean `contains_*` input carries a control of a
/// neighbouring class so that only the scanned class decides.
fn hygiene_cases() -> Vec<Case> {
    let bidi = b"bad \xe2\x80\xae";
    let separator = b"ok\xe2\x80\xa8";
    let crlf = b"line 1\r\nline 2\n";
    vec![
        call("first_bidi_control", b"clean diagnostic\n", none()),
        call("first_bidi_control", bidi, none()),
        call("contains_bidi_control", bidi, none()),
        call("contains_bidi_control", separator, none()),
        call(
            "first_unsafe_display_control",
            b"line 1\n\tline 2\r\n",
            none(),
        ),
        call("first_unsafe_display_control", b"red \x1b[31m", none()),
        call("contains_unsafe_display_control", b"red \x1b[31m", none()),
        call("contains_unsafe_display_control", separator, none()),
        call(
            "first_line_separator_control",
            b"line 1\nline 2\r\n",
            none(),
        ),
        call("first_line_separator_control", separator, none()),
        call("contains_line_separator_control", separator, none()),
        call("contains_line_separator_control", bidi, none()),
        call("first_bare_cr", crlf, none()),
        call("first_bare_cr", b"ok\rFAKE", none()),
        call("contains_bare_cr", b"ok\rFAKE", none()),
        call("contains_bare_cr", crlf, none()),
        call("is_bidi_control", b"\xe2\x80\xae", none()),
        call("is_bidi_control", b"\xd8\x9c", none()),
        call("is_bidi_control", b"\xe2\x80\xa8", none()),
        call("is_bidi_control", b"\xe2\x81\xa6", none()),
        call("is_bidi_control", b"\xe2\x81\xa9", none()),
        call("is_bidi_control", b"\xe2\x81\xaa", none()),
        call("is_unsafe_display_control", b"\x1b", none()),
        call("is_unsafe_display_control", b"\x7f", none()),
        call("is_line_separator_control", b"\xe2\x80\xa9", none()),
        call("is_line_separator_control", b"\n", none()),
    ]
}

/// `BoundedWriter` with and without a truncation suffix.
fn bounded_writer_cases() -> Vec<Case> {
    let dots = bx(b"...");
    vec![
        script(
            "BoundedWriter",
            vec![("dst_len", n(7)), ("suffix_hex", dots.clone())],
            vec![write(b"caf\xc3\xa9"), write(b" world"), Step::Finish],
        ),
        script(
            "BoundedWriter",
            vec![("dst_len", n(4))],
            vec![write(b"caf\xc3\xa9"), Step::Finish],
        ),
        script(
            "BoundedWriter",
            vec![("dst_len", n(4))],
            vec![write(b"ab"), write(b"cd"), Step::Finish],
        ),
        script(
            "BoundedWriter",
            vec![("dst_len", n(4))],
            vec![write(b"a\xf0\x9f\xa6\x80"), write(b"b"), Step::Finish],
        ),
        script(
            "BoundedWriter",
            vec![("dst_len", n(7)), ("suffix_hex", dots.clone())],
            vec![write(b"abcdefg"), write(b"h"), Step::Finish],
        ),
        script(
            "BoundedWriter",
            vec![("dst_len", n(3)), ("suffix_hex", bx(b"....."))],
            vec![write(b"abcde"), Step::Finish],
        ),
        script(
            "BoundedWriter",
            vec![("dst_len", n(0))],
            vec![write(b"a"), Step::Finish],
        ),
        script(
            "BoundedWriter",
            vec![("dst_len", n(2)), ("suffix_hex", bx(b".."))],
            vec![write(b"\xc3\xa9"), write(b"!"), Step::Finish],
        ),
        script(
            "BoundedWriter",
            vec![("dst_len", n(4)), ("suffix_hex", dots.clone())],
            vec![write(b"abc"), write(b"de"), Step::Finish],
        ),
    ]
}

/// The JSON, URL and XML incremental writers.
fn encoded_writer_cases() -> Vec<Case> {
    vec![
        script(
            "BoundedJsonWriter",
            vec![("dst_len", n(6))],
            vec![write(b"a"), write(b"\x00b"), Step::Finish],
        ),
        script(
            "BoundedJsonWriter",
            vec![("dst_len", n(3))],
            vec![write(b"a\""), Step::Finish],
        ),
        script(
            "BoundedJsonWriter",
            vec![("dst_len", n(2))],
            vec![write(b"a\""), Step::Finish],
        ),
        script(
            "BoundedJsonWriter",
            vec![("dst_len", n(0))],
            vec![write(b"a"), Step::Finish],
        ),
        script(
            "BoundedJsonWriter",
            vec![("dst_len", n(5))],
            vec![write(b"a\""), write(b"\xc3\xa9!"), Step::Finish],
        ),
        script(
            "BoundedUrlWriter",
            vec![("dst_len", n(8))],
            vec![write(b"a "), write(b"\xc3\xa9"), Step::Finish],
        ),
        script(
            "BoundedUrlWriter",
            vec![("dst_len", n(5))],
            vec![write(b"a b"), Step::Finish],
        ),
        script(
            "BoundedUrlWriter",
            vec![("dst_len", n(12))],
            vec![write(b"\xf0\x9f\xa6\x80"), Step::Finish],
        ),
        script(
            "BoundedUrlWriter",
            vec![("dst_len", n(11))],
            vec![write(b"\xf0\x9f\xa6\x80"), Step::Finish],
        ),
        script(
            "BoundedUrlWriter",
            vec![("dst_len", n(0))],
            vec![write(b"a"), Step::Finish],
        ),
        script(
            "BoundedXmlWriter",
            vec![("dst_len", n(6))],
            vec![write(b"a&"), Step::Finish],
        ),
        script(
            "BoundedXmlWriter",
            vec![("dst_len", n(5))],
            vec![write(b"<"), Step::Finish],
        ),
        script(
            "BoundedXmlWriter",
            vec![("dst_len", n(6))],
            vec![write(b"<>"), Step::Finish],
        ),
        script(
            "BoundedXmlWriter",
            vec![("dst_len", n(0))],
            vec![write(b"<"), Step::Finish],
        ),
    ]
}

/// A script that writes `parts` into `dst_len` bytes with a truncation suffix.
fn suffixed_writer(op: &'static str, dst_len: usize, suffix: &[u8], parts: &[&[u8]]) -> Case {
    let params = vec![("dst_len", n(dst_len)), ("suffix_hex", bx(suffix))];
    let mut steps: Vec<Step> = parts.iter().map(|part| write(part)).collect();
    steps.push(Step::Finish);
    script(op, params, steps)
}

/// The JSON, URL and XML writers with a truncation suffix: no escape is split by
/// the back-off, and the suffix itself is never escaped.
fn suffixed_encoded_writer_cases() -> Vec<Case> {
    let json = |dst_len, suffix: &[u8], parts: &[&[u8]]| {
        suffixed_writer("BoundedJsonWriter", dst_len, suffix, parts)
    };
    let url = |dst_len, suffix: &[u8], parts: &[&[u8]]| {
        suffixed_writer("BoundedUrlWriter", dst_len, suffix, parts)
    };
    let xml = |dst_len, suffix: &[u8], parts: &[&[u8]]| {
        suffixed_writer("BoundedXmlWriter", dst_len, suffix, parts)
    };
    vec![
        json(4, b"...", &[b"a\"b"]),
        json(5, b"...", &[b"a\"bcd"]),
        json(4, b"...", &[b"a\"", b"bc"]),
        json(8, b"...", &[b"abcde", b"fghij"]),
        json(10, b"...", &[b"ab\x01", b"cdefgh"]),
        json(7, b"...", &[b"caf\xc3\xa9 world"]),
        json(9, b"\\u2026", &[b"abcdefghij"]),
        json(3, b"", &[b"ab\""]),
        json(3, b".....", &[b"abcd"]),
        json(3, b"...", &[b"abcd"]),
        url(10, b"...", &[b"a \xc3\xa9"]),
        url(6, b"...", &[b"a bcd"]),
        url(7, b"...", &[b"a\xc3\xa9z"]),
        url(10, b"%E2%80%A6", &[b"a\xc3\xa9", b" b"]),
        url(9, b"%E2%80%A6", &[b"abcdefghij"]),
        url(5, b"", &[b"a b c"]),
        url(3, b"%E2%80%A6", &[b"abcd"]),
        xml(5, b"...", &[b"a<"]),
        xml(7, b"...", &[b"a<bcd"]),
        xml(8, b"...", &[b"ab\xf0\x9f\xa6\x80", b"cde"]),
        xml(12, b"&#8230;", &[b"a<", b"bcdefghi"]),
        xml(4, b"", &[b"ab<"]),
        xml(3, b"&#8230;", &[b"abcd"]),
        xml(3, b"...", &[b"abcd"]),
    ]
}

/// `BoundedCStrWriter` under both NUL policies, with an optional suffix.
fn cstr_writer_cases() -> Vec<Case> {
    let dots = bx(b"...");
    vec![
        script(
            "BoundedCStrWriter",
            vec![("dst_len", n(6)), ("nul_sanitized", flag(false))],
            vec![write(b"ab"), write(b"\x00"), write(b"cd"), Step::Finish],
        ),
        script(
            "BoundedCStrWriter",
            vec![("dst_len", n(5)), ("nul_sanitized", flag(false))],
            vec![write(b"caf\xc3\xa9"), Step::Finish],
        ),
        script(
            "BoundedCStrWriter",
            vec![("dst_len", n(1)), ("nul_sanitized", flag(false))],
            vec![write(b"a"), Step::Finish],
        ),
        script(
            "BoundedCStrWriter",
            vec![("dst_len", n(6)), ("nul_sanitized", flag(true))],
            vec![write(b"a\x00"), write(b"bc"), Step::Finish],
        ),
        script(
            "BoundedCStrWriter",
            vec![("dst_len", n(3)), ("nul_sanitized", flag(true))],
            vec![write(b"a\x00"), Step::Finish],
        ),
        script(
            "BoundedCStrWriter",
            vec![
                ("dst_len", n(8)),
                ("nul_sanitized", flag(false)),
                ("suffix_hex", dots.clone()),
            ],
            vec![write(b"caf\xc3\xa9 world"), Step::Finish],
        ),
        script(
            "BoundedCStrWriter",
            vec![
                ("dst_len", n(8)),
                ("nul_sanitized", flag(false)),
                ("suffix_hex", dots.clone()),
            ],
            vec![write(b"ab\x00"), write(b"cd"), Step::Finish],
        ),
        script(
            "BoundedCStrWriter",
            vec![
                ("dst_len", n(3)),
                ("nul_sanitized", flag(false)),
                ("suffix_hex", bx(b"....")),
            ],
            vec![write(b"abc"), Step::Finish],
        ),
        script(
            "BoundedCStrWriter",
            vec![
                ("dst_len", n(7)),
                ("nul_sanitized", flag(false)),
                ("suffix_hex", dots.clone()),
            ],
            vec![write(b"abcdef"), write(b"g"), Step::Finish],
        ),
        script(
            "BoundedCStrWriter",
            vec![
                ("dst_len", n(6)),
                ("nul_sanitized", flag(true)),
                ("suffix_hex", dots.clone()),
            ],
            vec![write(b"a\x00b"), write(b"c"), Step::Finish],
        ),
        // The back-off drops the only replaced NUL here, and keeps it below.
        script(
            "BoundedCStrWriter",
            vec![
                ("dst_len", n(8)),
                ("nul_sanitized", flag(true)),
                ("suffix_hex", dots.clone()),
            ],
            vec![write(b"abcd\x00b"), Step::Finish],
        ),
        script(
            "BoundedCStrWriter",
            vec![
                ("dst_len", n(8)),
                ("nul_sanitized", flag(true)),
                ("suffix_hex", dots),
            ],
            vec![write(b"a\x00bcdefg"), Step::Finish],
        ),
    ]
}

/// The five incremental writers under every constructor.
fn writer_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    cases.extend(bounded_writer_cases());
    cases.extend(encoded_writer_cases());
    cases.extend(suffixed_encoded_writer_cases());
    cases.extend(cstr_writer_cases());
    cases
}
/// Markdown previews written out by hand: `max_bytes`, `suffix_bytes`, and the document as the
/// body that is kept, the fence added to close it (which is not in the document), and the rest.
const MARKDOWN_CUTS: &[(usize, usize, [&str; 3])] = &[
    // An input that fits is not changed, whatever it holds.
    (15, 0, ["# Title\n\nText.\n", "", ""]),
    (usize::MAX, 0, ["```\nopen", "", ""]),
    (8, 9, ["```\nopen", "", ""]),
    // The budget ends inside the code, with and without room for a suffix.
    (
        48,
        0,
        [
            "Run the checks:\n\n```sh\ncargo fmt --check",
            "\n```",
            "\ncargo test\n```\n\nThen push.\n",
        ],
    ),
    (
        48,
        4,
        [
            "Run the checks:\n\n```sh\ncargo fmt --check",
            "\n```",
            "\ncargo test\n```\n\nThen push.\n",
        ],
    ),
    // A closing fence repeats the marker, its length, and the list item or quote it is in.
    (16, 0, ["~~~~\nfirst", "\n~~~~", "\nsecond\n~~~~\n"]),
    (
        36,
        0,
        [
            "- Step one:\n\n  ```sh\n  make",
            "\n  ```",
            "\n  make test\n  ```\n",
        ],
    ),
    (
        24,
        0,
        ["> ```\n> one\n> two", "\n> ```", "\n> three\n> ```\n"],
    ),
    (
        20,
        0,
        ["```\r\none\r\ntwo", "\n```", "\r\nthree\r\n```\r\n"],
    ),
    // A heading goes with its text, and an HTML comment stays whole.
    (
        24,
        0,
        ["Intro text.", "", "\n\n## Details\nMore text here.\n"],
    ),
    (14, 0, ["Text.", "", "\n\n<!-- a\nb -->\n\nMore.\n"]),
    // A long paragraph is cut after a word, and a long word between characters.
    (15, 0, ["One two three", "", " four five six seven.\n"]),
    (5, 0, ["\u{e9}\u{e9}", "", "\u{e9}\u{e9}\u{e9}"]),
    // Nothing useful fits.
    (6, 0, ["", "", "```\ncode\n```\n"]),
    (0, 0, ["", "", "abc"]),
    (9, 10, ["", "", "one two\nthree\n"]),
];

/// Markdown chunks written out by hand: `max_bytes` and, for each chunk, the text added before
/// its body, the body, and the fence added to close it. The bodies join to the document.
const MARKDOWN_CHUNKS: &[(usize, &[[&str; 3]])] = &[
    (1, &[]),
    // An input that fits is one unchanged chunk, whatever it holds.
    (usize::MAX, &[["", "# Title\n\nText.\n", ""]]),
    (8, &[["", "```\nopen", ""]]),
    // The limit falls inside the code.
    (
        48,
        &[
            ["", "Run the checks:\n\n```sh\ncargo fmt --check\n", "```"],
            [
                "```sh\n",
                "cargo clippy\ncargo test\n```\n\nThen push.\n",
                "",
            ],
        ],
    ),
    // A line of code longer than the limit.
    (
        20,
        &[
            ["", "```\nabcdefghijkl", "\n```"],
            ["```\n", "mnopqrstuvwx", "\n```"],
            ["```\n", "yz\n```\n", ""],
        ],
    ),
    // A code block in a list item and one in a quote.
    (
        32,
        &[
            ["", "1. Run:\n\n   ```sh\n   make\n", "   ```"],
            ["1. ```sh\n", "   make test\n   ```\n", ""],
        ],
    ),
    (
        24,
        &[
            ["", "> ```\n> one\n> two\n", "> ```"],
            ["> ```\n", "> three\n> ```\n", ""],
        ],
    ),
    // A heading goes with its text.
    (
        24,
        &[
            ["", "First part.\n\n", ""],
            ["", "## Next\n\nMore text.\n", ""],
        ],
    ),
    // A paragraph is split between words, and a long word between characters.
    (
        12,
        &[
            ["", "one two ", ""],
            ["", "three four ", ""],
            ["", "five six", ""],
        ],
    ),
    (
        3,
        &[["", "\u{e9}", ""], ["", "\u{e9}", ""], ["", "\u{e9}", ""]],
    ),
    // The rest of a quoted line is still a quote.
    (
        20,
        &[
            ["", "> A quoted line that", ""],
            ["> ", " is too long.\n", ""],
        ],
    ),
    // A wide character lies across the limit.
    (
        11,
        &[
            ["", "Great work ", ""],
            ["", "everyone ", ""],
            ["", "\u{1f389} see ", ""],
            ["", "you soon", ""],
        ],
    ),
    // Without its marker, the rest of the item would read as one paragraph with `2.`.
    (
        36,
        &[
            ["", "1. Read the whole file and then ", ""],
            ["1. ", "sort it\n2. Close it\n3. Stop\n", ""],
        ],
    ),
    // A code block that fits whole in the next chunk is not split.
    (
        48,
        &[
            ["", "Run the checks:\n\n", ""],
            ["", "```sh\ncargo fmt --check\ncargo test\n```\n\n", ""],
            ["", "Then push.\n", ""],
        ],
    ),
    // A nested item keeps its level. Its indentation stays in the chunk before.
    (
        32,
        &[
            ["", "- first item\n  - second item\n  ", ""],
            ["- ", "- third item\n- fourth\n", ""],
        ],
    ),
    // Without room for that, the marker gets its own line.
    (
        24,
        &[
            ["", "- one\n\n  two three four\n", ""],
            ["-", "\n  five\n\n  ---\n\n- six\n", ""],
        ],
    ),
    // A table repeats its header, here in a list item and in a quote.
    (
        50,
        &[
            ["", "- | a | b |\n  |---|---|\n  | one | two |\n", ""],
            [
                "- | a | b |\n  |---|---|\n",
                "  | three | four |\n- end\n",
                "",
            ],
        ],
    ),
    (
        40,
        &[
            ["", "> a | b\n> --|:-:\n> one | two\n", ""],
            ["> a | b\n> --|:-:\n", "> three | four\n", ""],
        ],
    ),
    // Without the break inside it, this line would start a list on its own.
    (
        20,
        &[
            ["", "Words and words\n101.", ""],
            ["", " is a number\nhere\n", ""],
        ],
    ),
];

/// Markdown that chunks of `max_bytes` cannot hold, with the `offset` and `required` limit of the
/// place that is too large: a character, and a code block that has to be split.
const MARKDOWN_LIMITS: &[(usize, &str, usize, usize)] =
    &[(3, "a\u{1f980}", 1, 4), (11, "```\nabcdefgh\n```\n", 0, 12)];

/// Previews and chunks of Markdown: every row of the tables, and the other refusals.
fn markdown_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for (index, (max_bytes, suffix_bytes, [body, _, rest])) in MARKDOWN_CUTS.iter().enumerate() {
        let document = [*body, *rest].concat();
        let mut params = vec![("max_bytes", n(*max_bytes))];
        let ops = if *suffix_bytes == 0 {
            ["clamp_str_markdown", "clamp_utf8_markdown"]
        } else {
            params.push(("suffix_bytes", n(*suffix_bytes)));
            [
                "clamp_str_markdown_for_suffix",
                "clamp_utf8_markdown_for_suffix",
            ]
        };
        cases.push(call(ops[index % 2], document.as_bytes(), params));
    }
    for (index, (max_bytes, chunks)) in MARKDOWN_CHUNKS.iter().enumerate() {
        let document: String = chunks.iter().map(|[_, body, _]| *body).collect();
        let op = ["chunk_str_markdown", "chunk_utf8_markdown"][index % 2];
        let params = vec![("max_bytes", n(*max_bytes))];
        cases.push(call(op, document.as_bytes(), params));
    }
    for (max_bytes, document, ..) in MARKDOWN_LIMITS {
        let params = vec![("max_bytes", n(*max_bytes))];
        cases.push(call("chunk_str_markdown", document.as_bytes(), params));
    }
    // A bad byte past the budget is found, and a zero limit is reported before it.
    for (op, max_bytes) in [
        ("clamp_utf8_markdown", 4),
        ("chunk_utf8_markdown", 4),
        ("chunk_utf8_markdown", 0),
    ] {
        cases.push(call(op, b"one two\xff", vec![("max_bytes", n(max_bytes))]));
    }
    cases.push(call(
        "clamp_utf8_markdown_for_suffix",
        b"one two\xe2\x82",
        vec![("max_bytes", n(4)), ("suffix_bytes", n(3))],
    ));
    cases
}

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, bound: u64) -> usize {
        usize::try_from(self.next() % bound).unwrap_or(0)
    }
}

/// Well-formed building blocks for generated inputs.
const VALID_ATOMS: &[&[u8]] = &[
    b"a",
    b"b",
    b"c",
    b" ",
    b"\n",
    b"\r\n",
    b"\xE2\x82\xAC",
    b"\xC3\xA9",
    b"\xF0\x9F\xA6\x80",
    b"\"",
    b"\\",
    b"&",
    b"<",
    b",",
    b"\x00",
    b"\xE4\xB8\xAD",
];

/// Malformed building blocks: every class `core::str::from_utf8` rejects.
const INVALID_ATOMS: &[&[u8]] = &[
    b"\xFF",
    b"\x80",
    b"\xC0\x80",
    b"\xED\xA0\x80",
    b"\xE2\x82",
    b"\xF0\x9F\xA6",
    b"\xF4\x90\x80\x80",
    b"\xE0\x80\x80",
];

/// Concatenates zero to five atoms, malformed ones only when `allow_invalid`.
fn generated_input(rng: &mut XorShift64, allow_invalid: bool) -> Vec<u8> {
    let mut input = Vec::new();
    for _ in 0..rng.below(6) {
        let malformed = allow_invalid && rng.below(6) == 0;
        let atoms = if malformed {
            INVALID_ATOMS
        } else {
            VALID_ATOMS
        };
        input.extend_from_slice(atoms[rng.below(atoms.len() as u64)]);
    }
    input
}

/// A cap around `len`, or `max` when `allow_max` says every larger value agrees.
fn generated_cap(rng: &mut XorShift64, len: usize, allow_max: bool) -> usize {
    match rng.below(8) {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        4 => len.saturating_sub(1),
        5 => len,
        6 => len + 1,
        _ if allow_max => usize::MAX,
        _ => len + 2,
    }
}

/// Pushes a generated call whose parameters are all numeric sizes.
macro_rules! generate {
    ($cases:expr, $op:literal, $input:expr $(, $key:literal = $value:expr)* $(,)?) => {
        $cases.push(call($op, &$input, vec![$(($key, n($value))),*]))
    };
}

/// Deterministic generated inputs for the byte-level clamps and chunking;
/// `max` is allowed here because every budget at or above the input length
/// yields the same result.
fn fuzz_clamp_cases(rng: &mut XorShift64, cases: &mut Vec<Case>) {
    for _ in 0..10 {
        let input = generated_input(rng, true);
        let cap = generated_cap(rng, input.len(), true);
        generate!(cases, "truncate_utf8", input, "max_bytes" = cap);
    }
    for _ in 0..6 {
        let input = generated_input(rng, true);
        let cap = generated_cap(rng, input.len(), true);
        let suffix = [0, 1, 2, 3, 5][rng.below(5)];
        generate!(
            cases,
            "clamp_utf8_for_suffix",
            input,
            "max_bytes" = cap,
            "suffix_bytes" = suffix
        );
    }
    for _ in 0..6 {
        let input = generated_input(rng, true);
        let cap = if input.len() >= 4 && rng.below(4) == 0 {
            usize::MAX
        } else {
            1 + rng.below(input.len().max(4) as u64)
        };
        generate!(cases, "chunk_utf8", input, "max_bytes" = cap);
    }
    for _ in 0..4 {
        let input = generated_input(rng, false);
        let cap = generated_cap(rng, input.len(), true);
        let suffix = [0, 1, 2, 3][rng.below(4)];
        generate!(cases, "clamp_str_chars", input, "max_chars" = cap);
        generate!(
            cases,
            "clamp_str_chars_for_suffix",
            input,
            "max_chars" = cap,
            "suffix_chars" = suffix
        );
    }
}

/// Deterministic generated inputs for the encoded, preview, UTF-16 and C-FFI
/// budgets; `max` is never used here because escaping or NUL replacement can
/// make a budget at or above the input length change the result.
fn fuzz_budget_cases(rng: &mut XorShift64, cases: &mut Vec<Case>) {
    for _ in 0..2 {
        let input = generated_input(rng, true);
        let cap = generated_cap(rng, input.len(), false);
        generate!(
            cases,
            "clamp_utf8_json_escaped",
            input,
            "max_escaped_bytes" = cap
        );
        generate!(
            cases,
            "clamp_utf8_xml_escaped",
            input,
            "max_escaped_bytes" = cap
        );
        generate!(
            cases,
            "clamp_utf8_csv_field",
            input,
            "max_encoded_bytes" = cap
        );
        generate!(
            cases,
            "clamp_utf8_percent_encoded",
            input,
            "max_encoded_bytes" = cap
        );
    }
    for _ in 0..3 {
        let input = generated_input(rng, false);
        let cap = generated_cap(rng, input.len(), false);
        let suffix = [0, 1, 2, 3][rng.below(4)];
        generate!(
            cases,
            "clamp_str_lines_for_suffix",
            input,
            "max_bytes" = cap,
            "suffix_bytes" = suffix
        );
        generate!(
            cases,
            "clamp_str_words_for_suffix",
            input,
            "max_bytes" = cap,
            "suffix_bytes" = suffix
        );
        generate!(
            cases,
            "clamp_str_utf16_for_suffix",
            input,
            "max_units" = cap,
            "suffix_units" = [0, 1, 2][rng.below(3)]
        );
        generate!(
            cases,
            "clamp_str_max_lines",
            input,
            "max_lines" = cap,
            "max_bytes" = cap + 4
        );
    }
    for _ in 0..2 {
        let input = generated_input(rng, true);
        let cap = generated_cap(rng, input.len(), false);
        let suffix = [0, 1, 2, 3][rng.below(4)];
        generate!(cases, "clamp_utf8_until_nul", input, "max_bytes" = cap);
        generate!(cases, "clamp_utf8_until_nul_plan", input, "max_bytes" = cap);
        generate!(
            cases,
            "clamp_utf8_until_nul_for_suffix",
            input,
            "max_bytes" = cap,
            "suffix_bytes" = suffix
        );
        generate!(cases, "clamp_utf8_nul_sanitized", input, "max_bytes" = cap);
        generate!(
            cases,
            "clamp_utf8_nul_sanitized_for_suffix",
            input,
            "max_bytes" = cap,
            "suffix_bytes" = suffix
        );
    }
}

/// Deterministic generated inputs for the scalar and line caps of raw bytes;
/// the caps are small because an input has at most five atoms.
fn fuzz_utf8_cases(rng: &mut XorShift64, cases: &mut Vec<Case>) {
    for _ in 0..8 {
        let input = generated_input(rng, true);
        let cap = 1 + rng.below(3);
        let suffix = rng.below(3);
        generate!(cases, "clamp_utf8_chars", input, "max_chars" = cap);
        generate!(
            cases,
            "clamp_utf8_chars_for_suffix",
            input,
            "max_chars" = cap,
            "suffix_chars" = suffix
        );
        let max_bytes = generated_cap(rng, input.len(), true);
        generate!(
            cases,
            "clamp_utf8_max_lines_for_suffix",
            input,
            "max_lines" = cap,
            "max_bytes" = max_bytes,
            "suffix_bytes" = suffix
        );
    }
}

/// Deterministic generated inputs for the ops whose semantics are cheap to
/// vary: every byte-level clamp, chunking, and the encoded budgets.
fn fuzz_cases() -> Vec<Case> {
    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);
    let mut cases = Vec::new();
    fuzz_clamp_cases(&mut rng, &mut cases);
    fuzz_budget_cases(&mut rng, &mut cases);
    fuzz_utf8_cases(&mut rng, &mut cases);
    cases
}

/// What every record must hold, worked out by brute force from the documented rules.
///
/// Nothing in here calls `strfence`: text is cut by trying every prefix, encoded as a whole by
/// string replacement and validated by [`from_utf8`]. Markdown previews and chunks are written out
/// by hand in the `MARKDOWN` tables. An op without a rule here stops the generator.
mod oracle {
    use core::fmt::Write as _;
    use core::mem;
    use core::str::{Utf8Error, from_utf8};

    use super::{
        Case, Expected, Fields, MARKDOWN_CHUNKS, MARKDOWN_CUTS, MARKDOWN_LIMITS, f, f_bool, f_text,
    };
    use crate::vectors::{Item, Step, Value};

    /// Every character with the Unicode property `Bidi_Control`.
    const BIDI: &str = "\u{61C}\u{200E}\u{200F}\u{202A}\u{202B}\u{202C}\u{202D}\u{202E}\
        \u{2066}\u{2067}\u{2068}\u{2069}";

    /// Requires the core's answer to `case` to be the oracle's, in any field order.
    pub fn check(case: &Case, core: &Expected) {
        let own = answer(case);
        let sorted = |expected: &Expected| {
            let mut fields = expected.fields.clone();
            fields.sort_by(|(left, _), (right, _)| left.cmp(right));
            fields
        };
        assert_eq!(
            (&core.steps, sorted(core), core.status, &core.detail),
            (&own.steps, sorted(&own), own.status, &own.detail),
            "the core (left) and its oracle (right) disagree on {case:?}"
        );
    }

    fn answer(case: &Case) -> Expected {
        match case.op {
            "Utf8StreamValidator" | "StreamClamper" => stream(case),
            "StreamChunker" => chunker(case),
            "chunk_utf8" => chunks(case),
            "chunk_str_markdown" | "chunk_utf8_markdown" => markdown_chunks(case),
            _ => match from_utf8(&case.input) {
                // No write can fail, so every step of a writer script is `ok`.
                Ok(text) => ok(vec![vec![Item::Ok]; case.steps.len()], fields(case, text)),
                Err(error) => failed("INVALID_UTF8", utf8_detail(error)),
            },
        }
    }

    fn ok(steps: Vec<Vec<Item>>, fields: Fields) -> Expected {
        Expected {
            steps,
            fields,
            status: "OK",
            detail: String::from("-"),
        }
    }

    fn failed(status: &'static str, detail: String) -> Expected {
        Expected {
            steps: Vec::new(),
            fields: Vec::new(),
            status,
            detail,
        }
    }

    fn utf8_detail(error: Utf8Error) -> String {
        let incomplete = error.error_len().is_none();
        let error_len = error.error_len().unwrap_or(0);
        format!("{},{error_len},{incomplete}", error.valid_up_to())
    }

    /// Every split of `text` at a scalar boundary, the longest prefix first.
    fn splits(text: &str) -> impl Iterator<Item = (&str, &str)> {
        (0..=text.len())
            .rev()
            .filter_map(|end| text.split_at_checked(end))
    }

    /// All of `text` if it measures at most `cap`, otherwise its longest prefix that measures
    /// at most `cap` less the `reserved` room.
    fn fit(text: &str, cap: usize, reserved: usize, measure: impl Fn(&str) -> usize) -> &str {
        let budget = if measure(text) <= cap {
            cap
        } else {
            cap.saturating_sub(reserved)
        };
        splits(text)
            .map(|(prefix, _)| prefix)
            .find(|prefix| measure(prefix) <= budget)
            .expect("an empty prefix measures 0")
    }

    /// The longest split `allowed` accepts whose non-empty prefix ends where `is_end` says, or
    /// for want of one the longest that `allowed` accepts at all.
    fn fit_end(
        text: &str,
        allowed: impl Fn(&str, &str) -> bool,
        is_end: impl Fn(&str, &str) -> bool,
    ) -> &str {
        let fitting = || splits(text).filter(|(prefix, rest)| allowed(prefix, rest));
        fitting()
            .find(|(prefix, rest)| !prefix.is_empty() && is_end(prefix, rest))
            .or_else(|| fitting().next())
            .map_or("", |(prefix, _)| prefix)
    }

    /// The line previews: a cut falls before a line ending if it can, never inside a CRLF, and
    /// leaves at most `max_lines` lines.
    fn fit_lines(text: &str, max_lines: usize, max_bytes: usize, reserved: usize) -> &str {
        if text.len() <= max_bytes && text.lines().count() <= max_lines {
            return text;
        }
        let budget = max_bytes.saturating_sub(reserved);
        fit_end(
            text,
            |prefix, rest| {
                prefix.len() <= budget
                    && prefix.matches('\n').count() < max_lines
                    && !(prefix.ends_with('\r') && rest.starts_with('\n'))
            },
            |_, rest| rest.starts_with('\n') || rest.starts_with("\r\n"),
        )
    }

    /// The word previews: a cut falls between a word and the whitespace after it if it can.
    fn fit_words(text: &str, max_bytes: usize, reserved: usize) -> &str {
        if text.len() <= max_bytes {
            return text;
        }
        let budget = max_bytes.saturating_sub(reserved);
        fit_end(
            text,
            |prefix, _| prefix.len() <= budget,
            |prefix, rest| {
                !prefix.ends_with(char::is_whitespace) && rest.starts_with(char::is_whitespace)
            },
        )
    }

    fn until_nul(text: &str) -> &str {
        text.split_once('\0').map_or(text, |(fenced, _)| fenced)
    }

    fn json(text: &str) -> String {
        let mut out = text.replace('\\', "\\\\").replace('"', "\\\"");
        for (control, escape) in [
            ('\u{8}', "\\b"),
            ('\t', "\\t"),
            ('\n', "\\n"),
            ('\u{C}', "\\f"),
            ('\r', "\\r"),
        ] {
            out = out.replace(control, escape);
        }
        for control in '\0'..' ' {
            out = out.replace(control, &format!("\\u{:04x}", u32::from(control)));
        }
        out
    }

    fn xml(text: &str) -> String {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&#39;")
    }

    fn url(text: &str) -> String {
        let mut out = String::new();
        for byte in text.bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                out.push(char::from(byte));
            } else {
                write!(out, "%{byte:02X}").expect("a String takes any write");
            }
        }
        out
    }

    fn csv(text: &str) -> String {
        if text.contains([',', '"', '\r', '\n']) {
            format!("\"{}\"", text.replace('"', "\"\""))
        } else {
            text.to_owned()
        }
    }

    fn nul_sanitized(text: &str) -> String {
        text.replace('\0', "\u{FFFD}")
    }

    /// The final fields of a single call or a writer script over valid input.
    fn fields(case: &Case, text: &str) -> Fields {
        clamped(case, text)
            .or_else(|| written(case, text))
            .or_else(|| measured(case, text))
            .or_else(|| scanned(case, text))
            .or_else(|| markdown_cut(case, text))
            .unwrap_or_else(|| panic!("no oracle for op {}", case.op))
    }

    /// The accounting of every result: what `kept` leaves out of `input`.
    fn counts(input: &str, kept: &str) -> Fields {
        let dropped = input.len() - kept.len();
        vec![
            f("original_len", input.len()),
            f("dropped_bytes", dropped),
            f_bool("was_truncated", dropped > 0),
        ]
    }

    /// The planners, which return a prefix of the input.
    fn clamped(case: &Case, text: &str) -> Option<Fields> {
        let reserved = |key| {
            if case.op.ends_with("_for_suffix") {
                case.num(key)
            } else {
                0
            }
        };
        let encoded = |cap, suffix, len, encode: fn(&str) -> String| {
            let kept = fit(text, case.num(cap), reserved(suffix), |prefix| {
                encode(prefix).len()
            });
            (kept, vec![f(len, encode(kept).len())])
        };
        let (kept, extra) = match case.op.trim_end_matches("_for_suffix") {
            "truncate_utf8" | "truncate_str" | "clamp_utf8" | "clamp_str" => {
                let (cap, reserved) = (case.num("max_bytes"), reserved("suffix_bytes"));
                (fit(text, cap, reserved, str::len), Vec::new())
            }
            "clamp_str_chars" | "clamp_utf8_chars" => {
                let (cap, reserved) = (case.num("max_chars"), reserved("suffix_chars"));
                let chars = |prefix: &str| prefix.chars().count();
                (fit(text, cap, reserved, chars), Vec::new())
            }
            "clamp_str_utf16" => {
                let (cap, reserved) = (case.num("max_units"), reserved("suffix_units"));
                let units = |prefix: &str| prefix.encode_utf16().count();
                let kept = fit(text, cap, reserved, units);
                (kept, vec![f("utf16_len", units(kept))])
            }
            "clamp_str_lines" => {
                let (cap, reserved) = (case.num("max_bytes"), reserved("suffix_bytes"));
                (fit_lines(text, usize::MAX, cap, reserved), Vec::new())
            }
            "clamp_str_max_lines" | "clamp_utf8_max_lines" => {
                let (cap, reserved) = (case.num("max_bytes"), reserved("suffix_bytes"));
                let max_lines = case.num("max_lines");
                (fit_lines(text, max_lines, cap, reserved), Vec::new())
            }
            "clamp_str_words" => {
                let (cap, reserved) = (case.num("max_bytes"), reserved("suffix_bytes"));
                (fit_words(text, cap, reserved), Vec::new())
            }
            "clamp_utf8_json_escaped" => encoded(
                "max_escaped_bytes",
                "suffix_escaped_bytes",
                "escaped_len",
                json,
            ),
            "clamp_utf8_xml_escaped" => encoded(
                "max_escaped_bytes",
                "suffix_escaped_bytes",
                "escaped_len",
                xml,
            ),
            "clamp_utf8_percent_encoded" => encoded(
                "max_encoded_bytes",
                "suffix_encoded_bytes",
                "encoded_len",
                url,
            ),
            "clamp_utf8_csv_field" => {
                let (kept, mut extra) =
                    encoded("max_encoded_bytes", "suffix_bytes", "encoded_len", csv);
                extra.push(f_bool("needs_quoting", csv(kept) != kept));
                (kept, extra)
            }
            "clamp_utf8_nul_sanitized" => {
                let (kept, mut extra) =
                    encoded("max_bytes", "suffix_bytes", "sanitized_len", nul_sanitized);
                extra.push(f_bool("had_nul", kept.contains('\0')));
                (kept, extra)
            }
            "clamp_utf8_until_nul" | "clamp_utf8_until_nul_plan" => {
                let fenced = until_nul(text);
                let (cap, reserved) = (case.num("max_bytes"), reserved("suffix_bytes"));
                let kept = fit(fenced, cap, reserved, str::len);
                let stopped = f_bool("stopped_at_nul", kept == fenced && fenced != text);
                // The plain op returns a `ClampResult`, which does not say why it stopped.
                let is_plan = case.op != "clamp_utf8_until_nul";
                (kept, is_plan.then_some(stopped).into_iter().collect())
            }
            _ => return None,
        };
        let mut fields = vec![f_text(kept)];
        fields.extend(extra);
        fields.extend(counts(text, kept));
        Some(fields)
    }

    /// What a destination of `cap` bytes receives: the prefix of `text` that is kept, its
    /// encoding with the `suffix` after it if that applies, and whether it does.
    fn fit_suffixed<'a>(
        text: &'a str,
        cap: usize,
        suffix: &str,
        encode: fn(&str) -> String,
    ) -> (&'a str, String, bool) {
        let kept = fit(text, cap, suffix.len(), |prefix| encode(prefix).len());
        let applied = kept != text && !suffix.is_empty() && suffix.len() <= cap;
        let tail = if applied { suffix } else { "" };
        (kept, encode(kept) + tail, applied)
    }

    /// The writers, over one call or many.
    fn written(case: &Case, text: &str) -> Option<Fields> {
        let (encode, retained): (fn(&str) -> String, &str) = match case.op {
            "write_json_escaped_into" => (json, "raw_prefix_len"),
            "write_xml_escaped_into" => (xml, "raw_prefix_len"),
            "write_percent_encoded_into" => (url, "raw_prefix_len"),
            "write_csv_field_into" => (csv, "raw_prefix_len"),
            "write_nul_sanitized" => (nul_sanitized, "raw_prefix_len"),
            "BoundedJsonWriter" => (json, "retained_raw_bytes"),
            "BoundedXmlWriter" => (xml, "retained_raw_bytes"),
            "BoundedUrlWriter" => (url, "retained_raw_bytes"),
            "BoundedCStrWriter" if case.boolean("nul_sanitized") => {
                (nul_sanitized, "retained_prefix_bytes")
            }
            "BoundedWriter"
            | "BoundedCStrWriter"
            | "write_cstr_prefix"
            | "write_cstr_prefix_for_suffix" => (str::to_owned, "retained_prefix_bytes"),
            _ => return None,
        };
        let fenced = match case.op {
            "BoundedCStrWriter" => !case.boolean("nul_sanitized"),
            op => op.starts_with("write_cstr_prefix"),
        };
        let terminated = match case.op {
            "BoundedCStrWriter" => true,
            "write_nul_sanitized" => case.boolean("nul_terminate"),
            _ => fenced,
        };
        // The terminator takes a byte; an empty destination cannot even hold that.
        let dst_len = case.num("dst_len");
        let nul_terminated = terminated && dst_len > 0;
        let cap = dst_len - usize::from(nul_terminated);

        let source = if fenced { until_nul(text) } else { text };
        let suffix = case.suffix();
        let (kept, payload, suffix_applied) =
            fit_suffixed(source, cap, suffix.unwrap_or_default(), encode);
        let stopped_at_nul = nul_terminated && kept == source && source != text;
        let mut fields = vec![
            f_text(&payload),
            f("written_bytes", payload.len()),
            f(retained, kept.len()),
        ];
        fields.extend(counts(text, kept));
        match case.op {
            "write_csv_field_into" => fields.push(f_bool("quoted", payload != kept)),
            "write_cstr_prefix" | "write_cstr_prefix_for_suffix" => fields.extend([
                f_bool("nul_terminated", nul_terminated),
                f_bool("truncated_at_nul", stopped_at_nul),
            ]),
            "write_nul_sanitized" | "BoundedCStrWriter" => fields.extend([
                f_bool("nul_terminated", nul_terminated),
                f_bool("had_nul", stopped_at_nul || kept.contains('\0')),
            ]),
            _ => {}
        }
        if suffix.is_some() || matches!(case.op, "BoundedWriter" | "BoundedCStrWriter") {
            fields.push(f_bool("suffix_applied", suffix_applied));
        }
        Some(fields)
    }

    /// The length functions, `needs_csv_quoting` and `floor_char_boundary`.
    fn measured(case: &Case, text: &str) -> Option<Fields> {
        Some(vec![match case.op {
            "utf16_len" => f("utf16_len", text.encode_utf16().count()),
            "json_escaped_len" => f("escaped_len", json(text).len()),
            "xml_escaped_len" => f("escaped_len", xml(text).len()),
            "csv_field_len" => f("encoded_len", csv(text).len()),
            "percent_encoded_len" => f("encoded_len", url(text).len()),
            "needs_csv_quoting" => f_bool("needs_quoting", csv(text) != text),
            "floor_char_boundary" => {
                let kept = fit(text, case.num("index"), 0, str::len);
                f("boundary", kept.len())
            }
            _ => return None,
        }])
    }

    /// The hygiene scans, and the predicates over the one scalar of their input.
    fn scanned(case: &Case, text: &str) -> Option<Fields> {
        let (verb, class) = case.op.split_once('_')?;
        let find = |flagged: fn(char) -> bool| text.char_indices().find(|&(_, c)| flagged(c));
        let hit = match class {
            "bidi_control" => find(|c| BIDI.contains(c)),
            "unsafe_display_control" => {
                find(|c| BIDI.contains(c) || (c.is_control() && !"\t\n\r".contains(c)))
            }
            "line_separator_control" => find(|c| "\u{2028}\u{2029}".contains(c)),
            // What is left once every CRLF is gone is bare.
            "bare_cr" => text
                .replace("\r\n", "\n\n")
                .find('\r')
                .map(|offset| (offset, '\r')),
            _ => return None,
        };
        let mut fields = match verb {
            "is" => return Some(vec![f_bool("result", hit.is_some())]),
            "contains" | "first" => vec![f_bool("found", hit.is_some())],
            _ => return None,
        };
        if let ("first", Some((offset, c))) = (verb, hit) {
            fields.push(f("offset", offset));
            if class != "bare_cr" {
                fields.push(("char".to_owned(), Value::Bytes(c.to_string().into_bytes())));
            }
        }
        Some(fields)
    }

    /// `chunk_utf8`: the three refusals in their documented order, then greedy chunks.
    fn chunks(case: &Case) -> Expected {
        let max_bytes = case.num("max_bytes");
        if max_bytes == 0 {
            return failed("ZERO_LIMIT", String::from("-"));
        }
        let mut rest = match from_utf8(&case.input) {
            Ok(text) => text,
            Err(error) => return failed("INVALID_UTF8", utf8_detail(error)),
        };
        if let Some((offset, c)) = rest.char_indices().find(|(_, c)| c.len_utf8() > max_bytes) {
            let detail = format!("{offset},{},{max_bytes}", c.len_utf8());
            return failed("CHARACTER_TOO_WIDE", detail);
        }
        let mut chunks = Vec::new();
        while !rest.is_empty() {
            let chunk = fit(rest, max_bytes, 0, str::len);
            chunks.push(chunk.as_bytes().to_vec());
            rest = &rest[chunk.len()..];
        }
        ok(Vec::new(), vec![("chunks".to_owned(), Value::List(chunks))])
    }

    /// The Markdown previews: the cut that the table holds for this document and budget.
    fn markdown_cut(case: &Case, text: &str) -> Option<Fields> {
        let suffix_bytes = match case.op {
            "clamp_str_markdown" | "clamp_utf8_markdown" => 0,
            "clamp_str_markdown_for_suffix" | "clamp_utf8_markdown_for_suffix" => {
                case.num("suffix_bytes")
            }
            _ => return None,
        };
        let budget = (case.num("max_bytes"), suffix_bytes);
        let (.., [body, closing, rest]) =
            MARKDOWN_CUTS
                .iter()
                .find(|(max_bytes, suffix_bytes, [body, _, rest])| {
                    (*max_bytes, *suffix_bytes) == budget && [*body, *rest].concat() == text
                })?;
        let rendered = [*body, *closing].concat();
        let suffix_bytes = if rest.is_empty() { 0 } else { suffix_bytes };
        assert!(rendered.len() <= budget.0.saturating_sub(suffix_bytes));
        let mut fields = vec![
            f_text(&rendered),
            ("body".to_owned(), Value::Bytes(body.as_bytes().to_vec())),
            f("rendered_len", rendered.len()),
            f_bool("closes_fence", !closing.is_empty()),
        ];
        fields.extend(counts(text, body));
        Some(fields)
    }

    /// The Markdown chunks: the three refusals in their documented order, then the chunks that
    /// the table holds for this document and limit.
    fn markdown_chunks(case: &Case) -> Expected {
        let max_bytes = case.num("max_bytes");
        if max_bytes == 0 {
            return failed("ZERO_LIMIT", String::from("-"));
        }
        let text = match from_utf8(&case.input) {
            Ok(text) => text,
            Err(error) => return failed("INVALID_UTF8", utf8_detail(error)),
        };
        if let Some((.., offset, required)) = MARKDOWN_LIMITS
            .iter()
            .find(|(limit, document, ..)| *limit == max_bytes && *document == text)
        {
            let detail = format!("{offset},{required},{max_bytes}");
            return failed("LIMIT_TOO_SMALL", detail);
        }
        let (_, chunks) = MARKDOWN_CHUNKS
            .iter()
            .find(|(limit, chunks)| {
                let bodies = chunks.iter().map(|[_, body, _]| *body);
                *limit == max_bytes && bodies.collect::<String>() == text
            })
            .unwrap_or_else(|| panic!("no chunks are written out for {case:?}"));
        let texts = chunks.iter().map(|parts| parts.concat().into_bytes());
        let bodies = chunks.iter().map(|[_, body, _]| body.as_bytes().to_vec());
        let reopens = chunks.iter().map(|[lead, ..]| lead.contains("```"));
        let closes = chunks.iter().map(|[.., closing]| !closing.is_empty());
        assert!(texts.clone().all(|text| text.len() <= max_bytes));
        ok(
            Vec::new(),
            vec![
                ("chunks".to_owned(), Value::List(texts.collect())),
                ("bodies".to_owned(), Value::List(bodies.collect())),
                ("reopens".to_owned(), Value::Flags(reopens.collect())),
                ("closes".to_owned(), Value::Flags(closes.collect())),
            ],
        )
    }

    /// Closes a stream with the error that every later call repeats.
    fn fail(expected: &mut Expected, error: Utf8Error) {
        expected.status = "INVALID_UTF8";
        expected.detail = utf8_detail(error);
    }

    /// The validator and the clamper: the error is the one `from_utf8` finds in everything
    /// pushed so far, where a character may stay incomplete until the stream is finished.
    fn stream(case: &Case) -> Expected {
        let mut expected = ok(Vec::new(), Vec::new());
        let mut seen: Vec<u8> = Vec::new();
        let mut total = 0;
        let mut clamped = Vec::new();
        for step in &case.steps {
            match step {
                _ if expected.status != "OK" => {}
                Step::Push(bytes) => {
                    let before = seen.len();
                    seen.extend(bytes);
                    total = seen.len();
                    if let Some(error) = provable_error(&seen) {
                        fail(&mut expected, error);
                        // A failed push counts only bytes that completed a pending character.
                        total = (before..=error.valid_up_to())
                            .find(|&end| from_utf8(&seen[..end]).is_ok())
                            .unwrap_or(before);
                    }
                }
                Step::Finish => match from_utf8(&seen) {
                    Ok(text) if case.op == "StreamClamper" => clamped = clamped_stream(case, text),
                    Ok(_) => {}
                    Err(error) => fail(&mut expected, error),
                },
                other => panic!("no oracle for the step {other:?}"),
            }
            expected.steps.push(vec![match expected.status {
                "OK" => Item::Ok,
                _ => Item::Err,
            }]);
        }
        expected.fields.push(f("total_bytes", total));
        expected.fields.extend(clamped);
        expected
    }

    /// The error in `seen` that no further byte can mend.
    fn provable_error(seen: &[u8]) -> Option<Utf8Error> {
        from_utf8(seen)
            .err()
            .filter(|error| error.error_len().is_some())
    }

    /// What a successful `StreamClamper::finish` adds.
    fn clamped_stream(case: &Case, text: &str) -> Fields {
        let suffix = case.suffix();
        let (kept, payload, suffix_applied) = fit_suffixed(
            text,
            case.num("max_bytes"),
            suffix.unwrap_or_default(),
            str::to_owned,
        );
        let mut fields = vec![f_text(&payload)];
        fields.extend(counts(text, kept));
        if suffix.is_some() {
            fields.extend([
                f("retained_prefix_bytes", kept.len()),
                f("written_bytes", payload.len()),
                f_bool("suffix_applied", suffix_applied),
            ]);
        }
        fields
    }

    /// The chunker, character by character: a chunk leaves once it is full or cannot take the
    /// next one. An error or a finish closes it, and only an error leaves text to recover.
    fn chunker(case: &Case) -> Expected {
        let max_bytes = case.num("max_bytes");
        if max_bytes < 4 {
            return failed("BUFFER_TOO_SMALL", max_bytes.to_string());
        }
        let mut expected = ok(Vec::new(), Vec::new());
        let mut seen: Vec<u8> = Vec::new();
        let mut pending = String::new();
        let mut finished = false;
        for step in &case.steps {
            let mut items = Vec::new();
            match step {
                Step::Recover if expected.status == "INVALID_UTF8" => {
                    deliver(&mut pending, &mut items);
                }
                Step::Recover => {}
                _ if finished => {
                    expected.status = "STREAM_FINISHED";
                    items.push(Item::Err);
                }
                _ if expected.status != "OK" => items.push(Item::Err),
                Step::Push(bytes) => {
                    let gathered = valid_up_to(&seen);
                    seen.extend(bytes);
                    let new = &seen[gathered..valid_up_to(&seen)];
                    for c in from_utf8(new).expect("whole characters").chars() {
                        if pending.len() + c.len_utf8() > max_bytes {
                            deliver(&mut pending, &mut items);
                        }
                        pending.push(c);
                        if pending.len() == max_bytes {
                            deliver(&mut pending, &mut items);
                        }
                    }
                    if let Some(error) = provable_error(&seen) {
                        fail(&mut expected, error);
                        items.push(Item::Err);
                    }
                }
                Step::Flush => deliver(&mut pending, &mut items),
                Step::Finish => match from_utf8(&seen) {
                    Ok(_) => {
                        deliver(&mut pending, &mut items);
                        finished = true;
                    }
                    Err(error) => {
                        fail(&mut expected, error);
                        items.push(Item::Err);
                    }
                },
                Step::Write(_) => panic!("no oracle for the step {step:?}"),
            }
            expected.steps.push(items);
        }
        expected
    }

    fn valid_up_to(seen: &[u8]) -> usize {
        from_utf8(seen).map_or_else(|error| error.valid_up_to(), str::len)
    }

    /// Delivers the characters a chunker gathered, if any.
    fn deliver(pending: &mut String, items: &mut Vec<Item>) {
        if !pending.is_empty() {
            items.push(Item::Bytes(mem::take(pending).into_bytes()));
        }
    }
}

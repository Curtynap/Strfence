//! Audited C99/C11 FFI bindings for `strfence`.
//!
//! All pointer arguments follow strict non-null, length, alignment, and
//! non-aliasing contracts documented in `include/strfence.h`. Every `extern "C"`
//! boundary catches unexpected Rust panics via [`std::panic::catch_unwind`]
//! and never emits caller payload bytes in errors or status strings.

use core::alloc::Layout;
use core::cell::RefCell;
use core::ffi::c_char;
use core::fmt;
use core::mem::{align_of, size_of};
use core::panic::AssertUnwindSafe;
use core::ptr;
use core::str::Utf8Error;
use std::collections::VecDeque;

use strfence::cstr::{
    CStrWriteResult, NulSanitizedPlan, NulSanitizedWriteResult, UntilNulPlan,
    clamp_utf8_nul_sanitized, clamp_utf8_nul_sanitized_for_suffix, clamp_utf8_until_nul,
    clamp_utf8_until_nul_for_suffix, clamp_utf8_until_nul_plan, write_cstr_prefix,
    write_cstr_prefix_for_suffix, write_nul_sanitized,
};
use strfence::csv::{
    CsvClampResult, CsvWriteResult, clamp_utf8_csv_field, clamp_utf8_csv_field_for_suffix,
    csv_field_len, needs_csv_quoting, write_csv_field_into,
};
use strfence::hygiene::{
    BIDI_CONTROLS, LINE_SEPARATOR_CONTROLS, contains_bare_cr, contains_bidi_control,
    contains_line_separator_control, contains_unsafe_display_control, first_bare_cr,
    first_bidi_control, first_line_separator_control, first_unsafe_display_control,
    is_bidi_control, is_line_separator_control, is_unsafe_display_control,
};
use strfence::json::{
    EscapedClampResult, EscapedWriteResult, clamp_utf8_json_escaped,
    clamp_utf8_json_escaped_for_suffix, json_escaped_len, write_json_escaped_into,
};
use strfence::markdown::{
    MarkdownChunk, MarkdownChunkError, MarkdownChunks, MarkdownPiece, chunk_utf8_markdown,
    clamp_str_markdown_for_suffix, clamp_utf8_markdown, clamp_utf8_markdown_for_suffix,
};
use strfence::preview::{
    clamp_utf8_lines, clamp_utf8_lines_for_suffix, clamp_utf8_max_lines,
    clamp_utf8_max_lines_for_suffix, clamp_utf8_words, clamp_utf8_words_for_suffix,
};
use strfence::stream::{
    StreamChunkError, StreamChunker, StreamClamper, StreamUtf8Error, Utf8StreamValidator,
};
use strfence::stream_encode::{
    BoundedCStrWriter, BoundedJsonWriter, BoundedUrlWriter, BoundedXmlWriter,
};
use strfence::url::{
    UrlClampResult, UrlWriteResult, clamp_utf8_percent_encoded,
    clamp_utf8_percent_encoded_for_suffix, percent_encoded_len, write_percent_encoded_into,
};
use strfence::utf16::{Utf16ClampResult, clamp_utf8_utf16, clamp_utf8_utf16_for_suffix, utf16_len};
use strfence::writer::BoundedWriter;
use strfence::xml::{
    XmlClampResult, XmlWriteResult, clamp_utf8_xml_escaped, clamp_utf8_xml_escaped_for_suffix,
    write_xml_escaped_into, xml_escaped_len,
};
use strfence::{
    ChunkError, ClampResult, chunk_utf8, clamp_utf8_chars, clamp_utf8_chars_for_suffix,
    clamp_utf8_for_suffix, floor_char_boundary, floor_char_boundary_utf8, truncate_utf8,
};

/// The `strfence-ffi` crate version, the same value `dev/install_c_bindings.py` writes into
/// `strfence.pc` and the CMake package.
const VERSION_CSTR: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();
static EMPTY_BYTES: [u8; 1] = [0];
const CHUNK_CURSOR_MAGIC: u64 = 0x5354_5246_4348_4B31;

/// Sufficient byte size of caller-provided storage for an in-place `StrfenceUtf8Validator`, an
/// upper bound on the handle size on every supported target. Mirrors
/// `STRFENCE_UTF8_VALIDATOR_SIZE` in `strfence.h`; a unit test pins the real layout.
pub const UTF8_VALIDATOR_STORAGE_SIZE: usize = 128;
/// Sufficient alignment of caller-provided storage for an in-place `StrfenceUtf8Validator`.
pub const UTF8_VALIDATOR_STORAGE_ALIGN: usize = 8;
/// Sufficient byte size of caller-provided storage for an in-place `StrfenceStreamClamper`.
pub const STREAM_CLAMPER_STORAGE_SIZE: usize = 192;
/// Sufficient alignment of caller-provided storage for an in-place `StrfenceStreamClamper`.
pub const STREAM_CLAMPER_STORAGE_ALIGN: usize = 8;
/// Sufficient byte size of caller-provided storage for an in-place `StrfenceStreamChunker`.
pub const STREAM_CHUNKER_STORAGE_SIZE: usize = 192;
/// Sufficient alignment of caller-provided storage for an in-place `StrfenceStreamChunker`.
pub const STREAM_CHUNKER_STORAGE_ALIGN: usize = 8;
/// Sufficient byte size of caller-provided storage for any in-place encoded writer.
pub const WRITER_STORAGE_SIZE: usize = 96;
/// Sufficient alignment of caller-provided storage for any in-place encoded writer.
pub const WRITER_STORAGE_ALIGN: usize = 8;
/// Sufficient byte size of caller-provided storage for a `StrfenceMarkdownChunker`.
pub const MARKDOWN_CHUNKER_STORAGE_SIZE: usize = 1280;
/// Sufficient alignment of caller-provided storage for a `StrfenceMarkdownChunker`.
pub const MARKDOWN_CHUNKER_STORAGE_ALIGN: usize = 8;

/// Status codes returned by C FFI entrypoints.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StrfenceStatus {
    /// Operation succeeded.
    #[default]
    Ok = 0,
    /// A required pointer parameter was null.
    NullPointer = 1,
    /// A length exceeded `isize::MAX` or wrapped the address space.
    LengthOverflow = 2,
    /// An argument violated an API contract (e.g. overlapping buffers or invalid state).
    InvalidArgument = 3,
    /// Strict UTF-8 validation failed.
    InvalidUtf8 = 4,
    /// Requested chunk byte limit was zero.
    ZeroLimit = 5,
    /// A Unicode scalar required more bytes than the chunk limit.
    CharacterTooWide = 6,
    /// Supplied buffer size was smaller than required.
    BufferTooSmall = 7,
    /// Cumulative stream length would overflow `u64::MAX`.
    OffsetOverflow = 8,
    /// Stream or in-place writer was already finalized with `finish`.
    StreamFinished = 9,
    /// Unexpected internal panic caught at FFI boundary.
    InternalError = 10,
    /// A scalar, or a code block that may have to be split, needs a larger Markdown chunk limit.
    LimitTooSmall = 11,
}

impl StrfenceStatus {
    /// Returns the status whose C code is `code`, or `None` when `code` is not a discriminant.
    ///
    /// An integer from C must pass through here before it is matched as a [`StrfenceStatus`]:
    /// a fieldless enum received by value is undefined behaviour for an invalid discriminant.
    pub const fn from_code(code: u32) -> Option<Self> {
        match code {
            0 => Some(Self::Ok),
            1 => Some(Self::NullPointer),
            2 => Some(Self::LengthOverflow),
            3 => Some(Self::InvalidArgument),
            4 => Some(Self::InvalidUtf8),
            5 => Some(Self::ZeroLimit),
            6 => Some(Self::CharacterTooWide),
            7 => Some(Self::BufferTooSmall),
            8 => Some(Self::OffsetOverflow),
            9 => Some(Self::StreamFinished),
            10 => Some(Self::InternalError),
            11 => Some(Self::LimitTooSmall),
            _ => None,
        }
    }
}

/// Strict UTF-8 validation failure details for finite slices.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceUtf8Error {
    pub valid_up_to: usize,
    pub error_len: u8,
    pub is_incomplete: bool,
}

/// Strict UTF-8 validation failure details for byte streams.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceStreamUtf8Error {
    pub valid_up_to: u64,
    pub error_len: u8,
    pub is_incomplete: bool,
}

/// Result of clamping a slice to a UTF-8 prefix (`input[0..retained_len]`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceClampResult {
    pub retained_len: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub was_truncated: bool,
}

/// Upfront error details from [`strfence_chunk_utf8_init`] and
/// [`strfence_markdown_chunker_init`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceChunkError {
    pub utf8: StrfenceUtf8Error,
    pub offset: usize,
    pub required: usize,
    pub limit: usize,
}

/// A nonempty UTF-8 chunk span yielded by [`StrfenceChunkCursor`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StrfenceChunkSpan {
    pub ptr: *const u8,
    pub offset: usize,
    pub len: usize,
}

/// Stack-allocatable lossless UTF-8 chunk pull cursor.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct StrfenceChunkCursor {
    pub base: *const u8,
    pub total_len: usize,
    pub offset: usize,
    pub max_bytes: usize,
    pub magic: u64,
}

/// Error details for [`StrfenceStreamChunker`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceStreamChunkError {
    pub utf8: StrfenceStreamUtf8Error,
    pub provided_bytes: usize,
}

/// Result of finalizing a [`StrfenceStreamClamper`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceStreamClampResult {
    pub original_len: u64,
    pub dropped_bytes: u64,
    /// Byte length of the finalized text served by [`strfence_stream_clamper_data`] and
    /// [`strfence_stream_clamper_copy`], an applied truncation suffix included.
    pub retained_len: usize,
    pub was_truncated: bool,
    /// Stream bytes retained before any truncation suffix (`retained_len` minus the suffix).
    pub retained_prefix_bytes: usize,
    /// Whether a truncation suffix was appended after the retained prefix.
    pub suffix_applied: bool,
}

/// Result of clamping Markdown to a preview that closes its fenced code block.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceMarkdownClampResult {
    pub retained_len: usize,
    pub rendered_len: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub was_truncated: bool,
    pub closes_fence: bool,
}

/// A rendered Markdown chunk written by [`strfence_markdown_chunker_next`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceMarkdownChunk {
    pub offset: usize,
    pub body_len: usize,
    pub rendered_len: usize,
    pub reopens_fence: bool,
    pub closes_fence: bool,
}

/// Result of clamping UTF-8 text to a UTF-16 code-unit budget.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceUtf16ClampResult {
    pub retained_len: usize,
    pub utf16_len: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub was_truncated: bool,
}

/// Result of clamping UTF-8 text to a JSON-escaped byte budget.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceEscapedClampResult {
    pub retained_len: usize,
    pub escaped_len: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub was_truncated: bool,
}

/// Result of writing JSON-escaped text into a fixed caller buffer.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceEscapedWriteResult {
    pub written_bytes: usize,
    pub raw_prefix_len: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub was_truncated: bool,
}

/// Result of clamping UTF-8 text to a CSV field byte budget.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceCsvClampResult {
    pub retained_len: usize,
    pub encoded_len: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub needs_quoting: bool,
    pub was_truncated: bool,
}

/// Result of writing an RFC 4180 CSV field into a fixed caller buffer.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceCsvWriteResult {
    pub written_bytes: usize,
    pub raw_prefix_len: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub quoted: bool,
    pub was_truncated: bool,
}

/// Result of clamping UTF-8 text to a URL percent-encoded byte budget.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceUrlClampResult {
    pub retained_len: usize,
    pub encoded_len: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub was_truncated: bool,
}

/// Result of writing RFC 3986 percent-encoded text into a fixed caller buffer.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceUrlWriteResult {
    pub written_bytes: usize,
    pub raw_prefix_len: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub was_truncated: bool,
}

/// Result of clamping UTF-8 text to an XML/HTML-escaped byte budget.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceXmlClampResult {
    pub retained_len: usize,
    pub escaped_len: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub was_truncated: bool,
}

/// Result of writing XML/HTML-escaped text into a fixed caller buffer.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceXmlWriteResult {
    pub written_bytes: usize,
    pub raw_prefix_len: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub was_truncated: bool,
}

/// Result of writing a NUL-terminated prefix via [`strfence_cstr_write_prefix`] or
/// [`strfence_cstr_write_prefix_for_suffix`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceCStrWriteResult {
    pub written_bytes: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub nul_terminated: bool,
    pub truncated_at_nul: bool,
    pub was_truncated: bool,
    /// Input bytes retained before any truncation suffix (`written_bytes` minus the suffix).
    pub retained_prefix_bytes: usize,
    /// Whether a truncation suffix was appended (never after a `\0` stop).
    pub suffix_applied: bool,
}

/// Plan for a `\0`-to-U+FFFD sanitized prefix within a byte budget.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceNulSanitizedPlan {
    pub retained_len: usize,
    pub sanitized_len: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub had_nul: bool,
    pub was_truncated: bool,
}

/// Plan for the longest NUL-free prefix within a byte budget and the reason it ended.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceUntilNulPlan {
    pub retained_len: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub was_truncated: bool,
    pub stopped_at_nul: bool,
}

/// Result of writing `\0`-to-U+FFFD sanitized text into a caller buffer.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceNulSanitizedWriteResult {
    pub written_bytes: usize,
    pub raw_prefix_len: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub had_nul: bool,
    pub nul_terminated: bool,
    pub was_truncated: bool,
}

/// Match result for display hygiene `first_*` functions.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceHygieneMatch {
    pub found: bool,
    pub byte_offset: usize,
    pub codepoint: u32,
}

/// Callback type for [`StrfenceStreamChunker`].
pub type StrfenceChunkCallback = Option<
    unsafe extern "C" fn(chunk: *const u8, chunk_len: usize, user_data: *mut core::ffi::c_void),
>;

// -------------------------------------------------------------------------- //
// Internal Helpers                                                           //
// -------------------------------------------------------------------------- //

fn ffi_guard(f: impl FnOnce() -> StrfenceStatus) -> StrfenceStatus {
    std::panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or(StrfenceStatus::InternalError)
}

unsafe fn clear_optional<T: Default>(ptr: *mut T) -> Result<(), StrfenceStatus> {
    if !ptr.is_null() {
        if !ptr.is_aligned() {
            return Err(StrfenceStatus::InvalidArgument);
        }
        // SAFETY: Checked non-null and aligned; caller guarantees valid writable storage if non-null.
        unsafe { ptr.write(T::default()) };
    }
    Ok(())
}

unsafe fn write_out<T>(out: *mut T, value: T) -> Result<(), StrfenceStatus> {
    if out.is_null() {
        return Err(StrfenceStatus::NullPointer);
    }
    if !out.is_aligned() {
        return Err(StrfenceStatus::InvalidArgument);
    }
    // SAFETY: Checked non-null and aligned; caller guarantees valid writable storage.
    unsafe { out.write(value) };
    Ok(())
}

fn check_out_ptr<T>(out: *mut T) -> Result<(), StrfenceStatus> {
    if out.is_null() {
        return Err(StrfenceStatus::NullPointer);
    }
    if !out.is_aligned() {
        return Err(StrfenceStatus::InvalidArgument);
    }
    Ok(())
}

/// Checks that `(ptr, len)` can be a byte range at all, without forming a reference to it.
fn check_range(ptr: *const u8, len: usize) -> Result<(), StrfenceStatus> {
    if ptr.is_null() {
        return Err(StrfenceStatus::NullPointer);
    }
    if len > isize::MAX as usize || ptr.addr().checked_add(len).is_none() {
        return Err(StrfenceStatus::LengthOverflow);
    }
    Ok(())
}

unsafe fn raw_slice<'a>(ptr: *const u8, len: usize) -> Result<&'a [u8], StrfenceStatus> {
    check_range(ptr, len)?;
    // SAFETY: Checked non-null, `len <= isize::MAX`, and non-wrapping range;
    // caller guarantees `ptr` is readable for `len` bytes during `'a`.
    Ok(unsafe { core::slice::from_raw_parts(ptr, len) })
}

unsafe fn raw_slice_mut<'a>(ptr: *mut u8, len: usize) -> Result<&'a mut [u8], StrfenceStatus> {
    check_range(ptr, len)?;
    // SAFETY: Checked non-null, `len <= isize::MAX`, and non-wrapping range;
    // caller guarantees `ptr` is exclusively writable for `len` bytes during `'a`.
    Ok(unsafe { core::slice::from_raw_parts_mut(ptr, len) })
}

fn check_disjoint(
    dst: *const u8,
    dst_len: usize,
    src: *const u8,
    src_len: usize,
) -> Result<(), StrfenceStatus> {
    if dst_len == 0 || src_len == 0 {
        return Ok(());
    }
    let dst_start = dst.addr();
    let src_start = src.addr();
    let dst_end = dst_start
        .checked_add(dst_len)
        .ok_or(StrfenceStatus::LengthOverflow)?;
    let src_end = src_start
        .checked_add(src_len)
        .ok_or(StrfenceStatus::LengthOverflow)?;
    if dst_start < src_end && src_start < dst_end {
        return Err(StrfenceStatus::InvalidArgument);
    }
    Ok(())
}

/// Checks that `(ptr, len)` does not overlap `lent`, a buffer a handle still borrows.
///
/// Call it before [`raw_slice`] or [`raw_slice_mut`]. The handle keeps a `&'static mut [u8]` over
/// a buffer it writes and a `&'static str` over the `input` of a Markdown chunker, and merely
/// forming a `&[u8]` over the first or a `&mut [u8]` over the second invalidates that borrow, so
/// a check made afterwards would return the right status and still leave every later call on the
/// handle undefined.
fn check_not_lent(lent: *const [u8], ptr: *const u8, len: usize) -> Result<(), StrfenceStatus> {
    check_disjoint(lent.cast(), lent.len(), ptr, len)
}

unsafe fn handle_ref<'a, T>(ptr: *const T) -> Result<&'a T, StrfenceStatus> {
    if ptr.is_null() {
        return Err(StrfenceStatus::NullPointer);
    }
    if !ptr.is_aligned() {
        return Err(StrfenceStatus::InvalidArgument);
    }
    // SAFETY: Checked non-null and aligned; caller guarantees live handle from `*_new`.
    Ok(unsafe { &*ptr })
}

fn map_utf8_error(err: Utf8Error) -> StrfenceUtf8Error {
    match err.error_len() {
        Some(len) => StrfenceUtf8Error {
            valid_up_to: err.valid_up_to(),
            error_len: u8::try_from(len).unwrap_or(u8::MAX),
            is_incomplete: false,
        },
        None => StrfenceUtf8Error {
            valid_up_to: err.valid_up_to(),
            error_len: 0,
            is_incomplete: true,
        },
    }
}

fn map_stream_utf8_error(err: StreamUtf8Error) -> StrfenceStreamUtf8Error {
    match err.error_len() {
        Some(len) => StrfenceStreamUtf8Error {
            valid_up_to: err.valid_up_to(),
            error_len: len,
            is_incomplete: false,
        },
        None => StrfenceStreamUtf8Error {
            valid_up_to: err.valid_up_to(),
            error_len: 0,
            is_incomplete: true,
        },
    }
}

fn map_clamp_result(res: ClampResult<'_>) -> StrfenceClampResult {
    StrfenceClampResult {
        retained_len: res.text().len(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        was_truncated: res.was_truncated(),
    }
}

/// Fills a [`StrfenceClampResult`] from two byte offsets without going through a `&str`.
///
/// A core `ClampResult<'_>` can only be built from a `&str`, so the `*_trusted` entry points,
/// which compute over bytes that were never validated, cannot use [`map_clamp_result`].
/// Every caller passes `retained_len <= original_len`.
fn clamp_result_from_lens(retained_len: usize, original_len: usize) -> StrfenceClampResult {
    StrfenceClampResult {
        retained_len,
        original_len,
        dropped_bytes: original_len - retained_len,
        was_truncated: retained_len < original_len,
    }
}

/// Byte-level mirror of `strfence::floor_char_boundary` for input that was never validated.
///
/// Returns `bytes.len()` when `index >= bytes.len()`, otherwise backs off from `index` over
/// continuation bytes (`0b10xxxxxx`) for at most 3 steps, the widest UTF-8 scalar minus its
/// lead byte. The cap keeps a buffer made of nothing but continuation bytes at O(1) instead
/// of walking back to 0, and leaves the result at an in-bounds offset on every input. Only
/// `bytes[index]`, `bytes[index - 1]`, and `bytes[index - 2]` are ever read, never below 0.
/// `strfence::floor_char_boundary_utf8` has no such cap: it expects validated input.
fn trusted_floor_boundary(bytes: &[u8], index: usize) -> usize {
    if index >= bytes.len() {
        return bytes.len();
    }
    let mut end = index;
    let mut backoff = 0_usize;
    while end > 0 && backoff < 3 && (bytes[end] & 0xC0) == 0x80 {
        end -= 1;
        backoff += 1;
    }
    end
}

/// Byte-level mirror of `strfence::clamp_str_chars`: the byte offset just past the first
/// `max_chars` scalar values, or `bytes.len()` when the buffer holds no more than that.
///
/// Scalar values are counted by their lead bytes (anything but `0b10xxxxxx`) and the scan
/// stops at the `max_chars + 1`-th of them. It also stops after `4 * (max_chars + 1)` bytes,
/// the most that many scalar values can occupy, so garbage without lead bytes stays
/// O(max_chars).
fn trusted_chars_boundary(bytes: &[u8], max_chars: usize) -> usize {
    // Every scalar value is at least one byte, so the whole buffer fits without scanning.
    if bytes.len() <= max_chars {
        return bytes.len();
    }
    let scan_end = bytes.len().min((max_chars + 1).saturating_mul(4));
    let mut leads = 0_usize;
    for (idx, &byte) in bytes[..scan_end].iter().enumerate() {
        if (byte & 0xC0) != 0x80 {
            if leads == max_chars {
                return idx;
            }
            leads += 1;
        }
    }
    bytes.len()
}

/// Byte-level mirror of `strfence::clamp_str_chars_for_suffix`: when the buffer holds more
/// than `max_chars` scalar values, the byte offset just past the first
/// `max_chars.saturating_sub(suffix_chars)` of them; otherwise `bytes.len()` (nothing is
/// dropped, so no suffix is reserved).
fn trusted_chars_boundary_for_suffix(bytes: &[u8], max_chars: usize, suffix_chars: usize) -> usize {
    if bytes.len() <= max_chars {
        return bytes.len();
    }
    let prefix_chars = max_chars.saturating_sub(suffix_chars);
    let scan_end = bytes.len().min((max_chars + 1).saturating_mul(4));
    let mut prefix_end = 0_usize;
    let mut leads = 0_usize;
    for (idx, &byte) in bytes[..scan_end].iter().enumerate() {
        if (byte & 0xC0) != 0x80 {
            if leads == prefix_chars {
                prefix_end = idx;
            }
            if leads == max_chars {
                return prefix_end;
            }
            leads += 1;
        }
    }
    bytes.len()
}

/// Byte-level mirror of `strfence::cstr::clamp_str_until_nul`: the first `\0` within the first
/// `max_bytes` bytes, otherwise the scalar boundary at or before that cap.
fn trusted_nul_boundary(bytes: &[u8], max_bytes: usize) -> usize {
    let scan_end = bytes.len().min(max_bytes);
    match bytes[..scan_end].iter().position(|&byte| byte == 0) {
        Some(nul_pos) => nul_pos,
        None => trusted_floor_boundary(bytes, scan_end),
    }
}

unsafe fn record_utf8_error(out_error: *mut StrfenceUtf8Error, err: Utf8Error) -> StrfenceStatus {
    if !out_error.is_null() && out_error.is_aligned() {
        // SAFETY: Checked non-null and aligned.
        unsafe { out_error.write(map_utf8_error(err)) };
    }
    StrfenceStatus::InvalidUtf8
}

unsafe fn record_stream_utf8_error(
    out_error: *mut StrfenceStreamUtf8Error,
    err: StreamUtf8Error,
) -> StrfenceStatus {
    if !out_error.is_null() && out_error.is_aligned() {
        // SAFETY: Checked non-null and aligned.
        unsafe { out_error.write(map_stream_utf8_error(err)) };
    }
    StrfenceStatus::InvalidUtf8
}

unsafe fn record_stream_chunk_error(
    out_error: *mut StrfenceStreamChunkError,
    err: StreamChunkError,
) -> StrfenceStatus {
    let mapped = match err {
        StreamChunkError::BufferTooSmall { provided } => (
            StrfenceStatus::BufferTooSmall,
            StrfenceStreamChunkError {
                utf8: StrfenceStreamUtf8Error::default(),
                provided_bytes: provided,
            },
        ),
        StreamChunkError::InvalidUtf8(utf8_err) => (
            StrfenceStatus::InvalidUtf8,
            StrfenceStreamChunkError {
                utf8: map_stream_utf8_error(utf8_err),
                provided_bytes: 0,
            },
        ),
        StreamChunkError::OffsetOverflow => (
            StrfenceStatus::OffsetOverflow,
            StrfenceStreamChunkError::default(),
        ),
        StreamChunkError::Finished => (
            StrfenceStatus::StreamFinished,
            StrfenceStreamChunkError::default(),
        ),
    };
    if !out_error.is_null() && out_error.is_aligned() {
        // SAFETY: Checked non-null and aligned.
        unsafe { out_error.write(mapped.1) };
    }
    mapped.0
}

unsafe fn run_clamp_op<'a, F>(
    input: *const u8,
    input_len: usize,
    out_result: *mut StrfenceClampResult,
    out_error: *mut StrfenceUtf8Error,
    op: F,
) -> StrfenceStatus
where
    F: FnOnce(&'a [u8]) -> Result<ClampResult<'a>, Utf8Error>,
{
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        if let Err(s) = check_out_ptr(out_result) {
            return s;
        }
        let bytes = match unsafe { raw_slice(input, input_len) } {
            Ok(b) => b,
            Err(s) => return s,
        };
        match op(bytes) {
            Ok(res) => match unsafe { write_out(out_result, map_clamp_result(res)) } {
                Ok(()) => StrfenceStatus::Ok,
                Err(s) => s,
            },
            Err(err) => unsafe { record_utf8_error(out_error, err) },
        }
    })
}

unsafe fn run_str_query<'a, T, F>(
    input: *const u8,
    input_len: usize,
    out_result: *mut T,
    out_error: *mut StrfenceUtf8Error,
    op: F,
) -> StrfenceStatus
where
    F: FnOnce(&'a str) -> T,
{
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        if let Err(s) = check_out_ptr(out_result) {
            return s;
        }
        let bytes = match unsafe { raw_slice(input, input_len) } {
            Ok(b) => b,
            Err(s) => return s,
        };
        match core::str::from_utf8(bytes) {
            Ok(text) => match unsafe { write_out(out_result, op(text)) } {
                Ok(()) => StrfenceStatus::Ok,
                Err(s) => s,
            },
            Err(err) => unsafe { record_utf8_error(out_error, err) },
        }
    })
}

/// Shared body of the `*_trusted` entry points: [`run_str_query`] without the UTF-8
/// validation and without `out_error`, because these entry points never fail on encoding.
/// `op` sees the raw bytes and must build a `&str`-free result from them.
unsafe fn run_trusted_query<'a, T, F>(
    input: *const u8,
    input_len: usize,
    out_result: *mut T,
    op: F,
) -> StrfenceStatus
where
    F: FnOnce(&'a [u8]) -> T,
{
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_result) {
            return s;
        }
        let bytes = match unsafe { raw_slice(input, input_len) } {
            Ok(b) => b,
            Err(s) => return s,
        };
        match unsafe { write_out(out_result, op(bytes)) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

unsafe fn run_utf8_result<'a, R, C, F, M>(
    input: *const u8,
    input_len: usize,
    out_result: *mut C,
    out_error: *mut StrfenceUtf8Error,
    op: F,
    map_res: M,
) -> StrfenceStatus
where
    F: FnOnce(&'a [u8]) -> Result<R, Utf8Error>,
    M: FnOnce(R) -> C,
{
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        if let Err(s) = check_out_ptr(out_result) {
            return s;
        }
        let bytes = match unsafe { raw_slice(input, input_len) } {
            Ok(b) => b,
            Err(s) => return s,
        };
        match op(bytes) {
            Ok(res) => match unsafe { write_out(out_result, map_res(res)) } {
                Ok(()) => StrfenceStatus::Ok,
                Err(s) => s,
            },
            Err(err) => unsafe { record_utf8_error(out_error, err) },
        }
    })
}

struct RawWriteBuffers {
    dst: *mut u8,
    dst_len: usize,
    input: *const u8,
    input_len: usize,
}

unsafe fn run_write_into<'a, R, C, F, M>(
    bufs: RawWriteBuffers,
    out_result: *mut C,
    out_error: *mut StrfenceUtf8Error,
    op: F,
    map_res: M,
) -> StrfenceStatus
where
    F: FnOnce(&mut [u8], &'a str) -> R,
    M: FnOnce(R) -> C,
{
    unsafe {
        run_write_into_suffixed(
            bufs,
            None,
            out_result,
            out_error,
            |dst, text, _suffix| op(dst, text),
            map_res,
        )
    }
}

/// `run_write_into` for the entry points that also take a `(suffix, suffix_len)` truncation
/// marker: the suffix is checked against `dst` and validated like the input (see
/// [`validate_cstr_suffix`]), and handed to `op` as `Some`.
unsafe fn run_write_into_suffixed<'a, R, C, F, M>(
    bufs: RawWriteBuffers,
    suffix: Option<(*const u8, usize)>,
    out_result: *mut C,
    out_error: *mut StrfenceUtf8Error,
    op: F,
    map_res: M,
) -> StrfenceStatus
where
    F: FnOnce(&mut [u8], &'a str, Option<&'a str>) -> R,
    M: FnOnce(R) -> C,
{
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        if let Err(s) = check_out_ptr(out_result) {
            return s;
        }
        let bytes = match unsafe { raw_slice::<'a>(bufs.input, bufs.input_len) } {
            Ok(b) => b,
            Err(s) => return s,
        };
        if bufs.dst.is_null() {
            return StrfenceStatus::NullPointer;
        }
        if bufs.dst_len > isize::MAX as usize || bufs.dst.addr().checked_add(bufs.dst_len).is_none()
        {
            return StrfenceStatus::LengthOverflow;
        }
        if let Err(s) = check_disjoint(bufs.dst, bufs.dst_len, bufs.input, bufs.input_len) {
            return s;
        }
        let text = match core::str::from_utf8(bytes) {
            Ok(t) => t,
            Err(err) => return unsafe { record_utf8_error(out_error, err) },
        };
        let suffix = match suffix {
            Some((ptr, len)) => {
                let dst = ptr::slice_from_raw_parts(bufs.dst, bufs.dst_len);
                match unsafe { validate_cstr_suffix::<'a>(dst, ptr, len, out_error) } {
                    Ok(t) => Some(t),
                    Err(s) => return s,
                }
            }
            None => None,
        };
        let mut empty = [0_u8; 0];
        let dst_slice = if bufs.dst_len == 0 {
            &mut empty[..]
        } else {
            match unsafe { raw_slice_mut(bufs.dst, bufs.dst_len) } {
                Ok(s) => s,
                Err(s) => return s,
            }
        };
        let res = op(dst_slice, text, suffix);
        match unsafe { write_out(out_result, map_res(res)) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

/// Validates a `(suffix, suffix_len)` truncation marker as strict UTF-8, recording the exact
/// error like the input.
///
/// `dst` is the buffer the suffix is meant for. An overlap is refused before the suffix is read:
/// a caller may hand over an uninitialized `dst`, and its bytes must not decide the status.
///
/// # Safety
///
/// `suffix` must be non-null and, unless it overlaps `dst`, readable for `suffix_len` bytes and
/// unmodified for as long as the returned `&'a str` is used; `out_error` follows the `raw_slice`
/// and `record_utf8_error` contracts (may be null).
unsafe fn validate_suffix<'a>(
    dst: *const [u8],
    suffix: *const u8,
    suffix_len: usize,
    out_error: *mut StrfenceUtf8Error,
) -> Result<&'a str, StrfenceStatus> {
    check_range(suffix, suffix_len)?;
    check_disjoint(dst.cast(), dst.len(), suffix, suffix_len)?;
    let bytes = unsafe { raw_slice::<'a>(suffix, suffix_len)? };
    core::str::from_utf8(bytes).map_err(|err| unsafe { record_utf8_error(out_error, err) })
}

/// [`validate_suffix`] for a NUL-terminated writer: the marker must also be free of `\0`, which
/// a C string cannot carry ([`StrfenceStatus::InvalidArgument`]).
///
/// # Safety
///
/// Same contract as [`validate_suffix`].
unsafe fn validate_cstr_suffix<'a>(
    dst: *const [u8],
    suffix: *const u8,
    suffix_len: usize,
    out_error: *mut StrfenceUtf8Error,
) -> Result<&'a str, StrfenceStatus> {
    let text = unsafe { validate_suffix::<'a>(dst, suffix, suffix_len, out_error)? };
    if text.as_bytes().contains(&0) {
        return Err(StrfenceStatus::InvalidArgument);
    }
    Ok(text)
}

fn alloc_boxed_slice(len: usize) -> Option<*mut [u8]> {
    if len > isize::MAX as usize {
        return None;
    }
    let mut vec = Vec::new();
    vec.try_reserve_exact(len).ok()?;
    vec.resize(len, 0);
    Some(Box::into_raw(vec.into_boxed_slice()))
}

// -------------------------------------------------------------------------- //
// Version & Diagnostics                                                      //
// -------------------------------------------------------------------------- //

/// Returns the static NUL-terminated crate version string.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_version() -> *const c_char {
    VERSION_CSTR.as_ptr().cast::<c_char>()
}

/// Returns a static ASCII name for `status` (never includes payload bytes).
///
/// `status` is taken as a plain integer, never as a [`StrfenceStatus`] by value: a code that is
/// not one of the enum's discriminants (truncated, sign-extended, or newer) yields `"UNKNOWN"`
/// instead of undefined behaviour.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_status_name(status: u32) -> *const c_char {
    let name: &'static [u8] = match StrfenceStatus::from_code(status) {
        Some(StrfenceStatus::Ok) => b"OK\0",
        Some(StrfenceStatus::NullPointer) => b"NULL_POINTER\0",
        Some(StrfenceStatus::LengthOverflow) => b"LENGTH_OVERFLOW\0",
        Some(StrfenceStatus::InvalidArgument) => b"INVALID_ARGUMENT\0",
        Some(StrfenceStatus::InvalidUtf8) => b"INVALID_UTF8\0",
        Some(StrfenceStatus::ZeroLimit) => b"ZERO_LIMIT\0",
        Some(StrfenceStatus::CharacterTooWide) => b"CHARACTER_TOO_WIDE\0",
        Some(StrfenceStatus::BufferTooSmall) => b"BUFFER_TOO_SMALL\0",
        Some(StrfenceStatus::OffsetOverflow) => b"OFFSET_OVERFLOW\0",
        Some(StrfenceStatus::StreamFinished) => b"STREAM_FINISHED\0",
        Some(StrfenceStatus::InternalError) => b"INTERNAL_ERROR\0",
        Some(StrfenceStatus::LimitTooSmall) => b"LIMIT_TOO_SMALL\0",
        None => b"UNKNOWN\0",
    };
    name.as_ptr().cast::<c_char>()
}

// -------------------------------------------------------------------------- //
// Core UTF-8 Truncation & Lossless Chunking                                  //
// -------------------------------------------------------------------------- //

/// Validates `input` as strict UTF-8 and computes the longest prefix of at most `max_bytes`.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null or aligned writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_truncate_utf8(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    out_result: *mut StrfenceClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_clamp_op(input, input_len, out_result, out_error, |b| {
            truncate_utf8(b, max_bytes)
        })
    }
}

/// Trusted form of [`strfence_truncate_utf8`]: the longest scalar-boundary prefix of at most
/// `max_bytes`, computed over the raw bytes without validating them. Runs in O(1).
///
/// `input` must be valid UTF-8 for a meaningful result. Never returns
/// [`StrfenceStatus::InvalidUtf8`]; on malformed input `retained_len` is an unspecified offset
/// within `[0, min(max_bytes, input_len)]`.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_truncate_utf8_trusted(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    out_result: *mut StrfenceClampResult,
) -> StrfenceStatus {
    unsafe {
        run_trusted_query(input, input_len, out_result, |bytes| {
            clamp_result_from_lens(trusted_floor_boundary(bytes, max_bytes), bytes.len())
        })
    }
}

/// Validates `input` as strict UTF-8 and clamps within `max_bytes`, reserving `suffix_bytes` on truncation.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null or aligned writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_clamp_utf8_for_suffix(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    suffix_bytes: usize,
    out_result: *mut StrfenceClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_clamp_op(input, input_len, out_result, out_error, |b| {
            clamp_utf8_for_suffix(b, max_bytes, suffix_bytes)
        })
    }
}

/// Trusted form of [`strfence_clamp_utf8_for_suffix`]: keeps everything when
/// `input_len <= max_bytes`, otherwise floors `max_bytes.saturating_sub(suffix_bytes)` to a
/// scalar boundary, without validating the bytes. Runs in O(1).
///
/// `input` must be valid UTF-8 for a meaningful result. Never returns
/// [`StrfenceStatus::InvalidUtf8`]; on malformed input `retained_len` is an unspecified offset
/// within `[0, min(max_bytes, input_len)]`.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_clamp_utf8_for_suffix_trusted(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    suffix_bytes: usize,
    out_result: *mut StrfenceClampResult,
) -> StrfenceStatus {
    unsafe {
        run_trusted_query(input, input_len, out_result, |bytes| {
            let retained_len = if bytes.len() <= max_bytes {
                bytes.len()
            } else {
                trusted_floor_boundary(bytes, max_bytes.saturating_sub(suffix_bytes))
            };
            clamp_result_from_lens(retained_len, bytes.len())
        })
    }
}

/// Validates `input` upfront and initializes `cursor` for lossless UTF-8 chunking.
///
/// # Safety
///
/// `cursor` must be non-null and aligned; `input` must be non-null and readable for
/// `input_len` bytes and remain valid/immutable while `cursor` is used; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_chunk_utf8_init(
    cursor: *mut StrfenceChunkCursor,
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    out_error: *mut StrfenceChunkError,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        if let Err(s) = check_out_ptr(cursor) {
            return s;
        }
        let zeroed = StrfenceChunkCursor {
            base: ptr::null(),
            total_len: 0,
            offset: 0,
            max_bytes: 0,
            magic: 0,
        };
        if let Err(s) = unsafe { write_out(cursor, zeroed) } {
            return s;
        }
        let bytes = match unsafe { raw_slice(input, input_len) } {
            Ok(b) => b,
            Err(s) => return s,
        };
        match chunk_utf8(bytes, max_bytes) {
            Ok(_) => {
                let init = StrfenceChunkCursor {
                    base: input,
                    total_len: input_len,
                    offset: 0,
                    max_bytes,
                    magic: CHUNK_CURSOR_MAGIC,
                };
                match unsafe { write_out(cursor, init) } {
                    Ok(()) => StrfenceStatus::Ok,
                    Err(s) => s,
                }
            }
            Err(ChunkError::ZeroLimit) => StrfenceStatus::ZeroLimit,
            Err(ChunkError::InvalidUtf8(utf8_err)) => {
                if !out_error.is_null() && out_error.is_aligned() {
                    let detail = StrfenceChunkError {
                        utf8: map_utf8_error(utf8_err),
                        offset: 0,
                        required: 0,
                        limit: 0,
                    };
                    // SAFETY: Checked non-null and aligned.
                    unsafe { out_error.write(detail) };
                }
                StrfenceStatus::InvalidUtf8
            }
            Err(ChunkError::CharacterTooWide {
                offset,
                required,
                limit,
            }) => {
                if !out_error.is_null() && out_error.is_aligned() {
                    let detail = StrfenceChunkError {
                        utf8: StrfenceUtf8Error::default(),
                        offset,
                        required,
                        limit,
                    };
                    // SAFETY: Checked non-null and aligned.
                    unsafe { out_error.write(detail) };
                }
                StrfenceStatus::CharacterTooWide
            }
        }
    })
}

/// Advances `cursor` and yields the next nonempty UTF-8 chunk span.
///
/// # Safety
///
/// `cursor` must have been initialized by [`strfence_chunk_utf8_init`] and its underlying
/// `input` buffer must remain valid; `out_span` and `out_has_chunk` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_chunk_cursor_next(
    cursor: *mut StrfenceChunkCursor,
    out_span: *mut StrfenceChunkSpan,
    out_has_chunk: *mut bool,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_span) {
            return s;
        }
        if let Err(s) = check_out_ptr(out_has_chunk) {
            return s;
        }
        if cursor.is_null() {
            return StrfenceStatus::NullPointer;
        }
        if !cursor.is_aligned() {
            return StrfenceStatus::InvalidArgument;
        }
        // SAFETY: Checked non-null and aligned.
        let cur = unsafe { &mut *cursor };
        if cur.magic != CHUNK_CURSOR_MAGIC || cur.max_bytes == 0 || cur.offset > cur.total_len {
            return StrfenceStatus::InvalidArgument;
        }
        let bytes = match unsafe { raw_slice(cur.base, cur.total_len) } {
            Ok(b) => b,
            Err(s) => return s,
        };
        if cur.offset == cur.total_len {
            let empty_span = StrfenceChunkSpan {
                ptr: EMPTY_BYTES.as_ptr(),
                offset: cur.total_len,
                len: 0,
            };
            if let Err(s) = unsafe { write_out(out_span, empty_span) } {
                return s;
            }
            if let Err(s) = unsafe { write_out(out_has_chunk, false) } {
                return s;
            }
            return StrfenceStatus::Ok;
        }

        let rem = &bytes[cur.offset..];
        // `strfence_chunk_utf8_init` validated the whole input, so `rem` is valid UTF-8.
        let end = floor_char_boundary_utf8(rem, cur.max_bytes);
        if end == 0 {
            return StrfenceStatus::CharacterTooWide;
        }
        if core::str::from_utf8(&rem[..end]).is_err() {
            return StrfenceStatus::InvalidUtf8;
        }

        let span = StrfenceChunkSpan {
            ptr: rem.as_ptr(),
            offset: cur.offset,
            len: end,
        };
        cur.offset += end;
        if let Err(s) = unsafe { write_out(out_span, span) } {
            return s;
        }
        if let Err(s) = unsafe { write_out(out_has_chunk, true) } {
            return s;
        }
        StrfenceStatus::Ok
    })
}

/// Validates `input` as strict UTF-8 and returns the largest scalar-boundary offset `<= index`.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_boundary` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_floor_char_boundary(
    input: *const u8,
    input_len: usize,
    index: usize,
    out_boundary: *mut usize,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_str_query(input, input_len, out_boundary, out_error, |text| {
            floor_char_boundary(text, index)
        })
    }
}

/// Trusted form of [`strfence_floor_char_boundary`]: the largest scalar-boundary offset
/// `<= min(index, input_len)`, backing up at most 3 bytes without validating the buffer.
/// Runs in O(1).
///
/// `input` must be valid UTF-8 for a meaningful result. Never returns
/// [`StrfenceStatus::InvalidUtf8`]; on malformed input the boundary is an unspecified offset
/// within `[0, min(index, input_len)]`.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_boundary` must be
/// non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_floor_char_boundary_trusted(
    input: *const u8,
    input_len: usize,
    index: usize,
    out_boundary: *mut usize,
) -> StrfenceStatus {
    unsafe {
        run_trusted_query(input, input_len, out_boundary, |bytes| {
            trusted_floor_boundary(bytes, index)
        })
    }
}

/// Validates `input` and clamps to at most `max_chars` Unicode scalar values.
///
/// `retained_len` in `out_result` is the UTF-8 byte length of the retained prefix.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_clamp_chars(
    input: *const u8,
    input_len: usize,
    max_chars: usize,
    out_result: *mut StrfenceClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_clamp_op(input, input_len, out_result, out_error, |bytes| {
            clamp_utf8_chars(bytes, max_chars)
        })
    }
}

/// Validates `input` and clamps to at most `max_chars` scalars, reserving `suffix_chars`
/// only when the input has more than `max_chars` scalars.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_clamp_chars_for_suffix(
    input: *const u8,
    input_len: usize,
    max_chars: usize,
    suffix_chars: usize,
    out_result: *mut StrfenceClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_clamp_op(input, input_len, out_result, out_error, |bytes| {
            clamp_utf8_chars_for_suffix(bytes, max_chars, suffix_chars)
        })
    }
}

/// Trusted form of [`strfence_clamp_chars`]: the prefix of at most `max_chars` scalar values,
/// counted by lead bytes without validating the buffer. Runs in O(max_chars).
///
/// `input` must be valid UTF-8 for a meaningful result. Never returns
/// [`StrfenceStatus::InvalidUtf8`]; on malformed input `retained_len` is an unspecified offset
/// within `[0, input_len]`.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_clamp_chars_trusted(
    input: *const u8,
    input_len: usize,
    max_chars: usize,
    out_result: *mut StrfenceClampResult,
) -> StrfenceStatus {
    unsafe {
        run_trusted_query(input, input_len, out_result, |bytes| {
            clamp_result_from_lens(trusted_chars_boundary(bytes, max_chars), bytes.len())
        })
    }
}

/// Trusted form of [`strfence_clamp_chars_for_suffix`]: when the input holds more than
/// `max_chars` scalar values, the prefix of at most `max_chars.saturating_sub(suffix_chars)`
/// of them; otherwise everything. Counts lead bytes without validating the buffer and runs in
/// O(max_chars).
///
/// `input` must be valid UTF-8 for a meaningful result. Never returns
/// [`StrfenceStatus::InvalidUtf8`]; on malformed input `retained_len` is an unspecified offset
/// within `[0, input_len]`.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_clamp_chars_for_suffix_trusted(
    input: *const u8,
    input_len: usize,
    max_chars: usize,
    suffix_chars: usize,
    out_result: *mut StrfenceClampResult,
) -> StrfenceStatus {
    unsafe {
        run_trusted_query(input, input_len, out_result, |bytes| {
            clamp_result_from_lens(
                trusted_chars_boundary_for_suffix(bytes, max_chars, suffix_chars),
                bytes.len(),
            )
        })
    }
}

// -------------------------------------------------------------------------- //
// Streaming: Utf8StreamValidator                                             //
// -------------------------------------------------------------------------- //

struct ValidatorInner {
    validator: Option<Utf8StreamValidator>,
    total_bytes: u64,
    finished: Option<Result<u64, StreamUtf8Error>>,
}

/// Result of finalizing an in-place JSON-, URL-, or XML-encoded writer.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceEncodedWriteResult {
    pub written_bytes: usize,
    pub retained_raw_bytes: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub was_truncated: bool,
    /// Whether a truncation suffix was appended; `written_bytes` then includes it.
    pub suffix_applied: bool,
}

/// Result of finalizing an in-place bounded UTF-8 writer with optional suffix.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceBoundedWriteResult {
    pub written_bytes: usize,
    pub retained_prefix_bytes: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub was_truncated: bool,
    pub suffix_applied: bool,
}

/// Result of finalizing an in-place NUL-terminated C-FFI writer.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrfenceBoundedCStrResult {
    pub written_bytes: usize,
    pub retained_raw_bytes: usize,
    pub original_len: usize,
    pub dropped_bytes: usize,
    pub was_truncated: bool,
    pub nul_terminated: bool,
    /// Whether an interior `\0` stopped the output, or (`nul_sanitized`) whether the retained
    /// output holds a U+FFFD that replaced one.
    pub had_nul: bool,
    /// Whether a truncation suffix was appended before the `\0`.
    pub suffix_applied: bool,
}

/// State of an in-place writer: the core writer and the destination it borrows.
struct WriterInner<W> {
    /// The borrowed `dst`, compared with every `input` and never dereferenced.
    raw_slice: *mut [u8],
    /// `None` once `finish` has consumed the core writer, so that later calls report
    /// [`StrfenceStatus::StreamFinished`] instead of touching `dst` again.
    writer: Option<W>,
}

impl<W> WriterInner<W> {
    /// Lends `raw_slice` to the core writer that `new` builds.
    ///
    /// # Safety
    ///
    /// `raw_slice` must be a uniquely writable slice that outlives the writer.
    unsafe fn lend(raw_slice: *mut [u8], new: impl FnOnce(&'static mut [u8]) -> W) -> Self {
        // SAFETY: Guaranteed by the caller.
        let buf: &'static mut [u8] = unsafe { &mut *raw_slice };
        Self {
            raw_slice,
            writer: Some(new(buf)),
        }
    }
}

/// In-place bounded JSON-escaping writer (`core::fmt::Write`) over a caller buffer, with an
/// optional truncation suffix borrowed until `finish`.
pub struct StrfenceJsonWriter {
    inner: WriterInner<BoundedJsonWriter<'static, 'static>>,
}

/// In-place bounded RFC 3986 percent-encoding writer over a caller buffer, with an optional
/// truncation suffix borrowed until `finish`.
pub struct StrfenceUrlWriter {
    inner: WriterInner<BoundedUrlWriter<'static, 'static>>,
}

/// In-place bounded XML/HTML-escaping writer over a caller buffer, with an optional
/// truncation suffix borrowed until `finish`.
pub struct StrfenceXmlWriter {
    inner: WriterInner<BoundedXmlWriter<'static, 'static>>,
}

/// In-place bounded NUL-terminated C-FFI writer over a caller buffer, with an optional
/// truncation suffix borrowed until `finish`.
pub struct StrfenceCStrWriter {
    inner: WriterInner<BoundedCStrWriter<'static, 'static>>,
}

/// In-place bounded UTF-8 writer over a caller buffer, with an optional truncation suffix
/// borrowed until `finish`.
pub struct StrfenceBoundedWriter {
    inner: WriterInner<BoundedWriter<'static, 'static>>,
}

/// Opaque handle for incremental UTF-8 validation.
pub struct StrfenceUtf8Validator {
    inner: RefCell<ValidatorInner>,
}

/// Checks that caller-provided storage is non-null and sufficiently aligned for `T`.
fn check_in_place_storage<T>(storage: *mut T) -> Result<(), StrfenceStatus> {
    if storage.is_null() {
        return Err(StrfenceStatus::NullPointer);
    }
    if !storage.is_aligned() {
        return Err(StrfenceStatus::InvalidArgument);
    }
    Ok(())
}

/// Checks in-place handle storage and the caller buffer an in-place constructor borrows.
fn check_storage_and_buffer<T>(
    storage: *mut T,
    buf: *mut u8,
    buf_len: usize,
) -> Result<(), StrfenceStatus> {
    check_in_place_storage(storage)?;
    check_range(buf, buf_len)
}

/// Byte size of an in-place `StrfenceUtf8Validator` on this target.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_utf8_validator_sizeof() -> usize {
    size_of::<StrfenceUtf8Validator>()
}

/// Required alignment of an in-place `StrfenceUtf8Validator` on this target.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_utf8_validator_alignof() -> usize {
    align_of::<StrfenceUtf8Validator>()
}

/// Initializes an incremental UTF-8 validator directly in caller-provided storage
/// (at least `STRFENCE_UTF8_VALIDATOR_SIZE` bytes, aligned to `STRFENCE_UTF8_VALIDATOR_ALIGN`),
/// performing no heap allocation. Release it with [`strfence_utf8_validator_deinit`].
///
/// # Safety
///
/// `storage` must be non-null, aligned, and writable for the full handle size until deinit.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_utf8_validator_init(
    storage: *mut StrfenceUtf8Validator,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_in_place_storage(storage) {
            return s;
        }
        let handle = StrfenceUtf8Validator {
            inner: RefCell::new(ValidatorInner {
                validator: Some(Utf8StreamValidator::new()),
                total_bytes: 0,
                finished: None,
            }),
        };
        // SAFETY: `storage` is non-null and aligned; caller guarantees writable storage.
        unsafe { storage.write(handle) };
        StrfenceStatus::Ok
    })
}

/// Releases a validator created by [`strfence_utf8_validator_init`]. Null is a no-op.
///
/// # Safety
///
/// `storage` must be null or a handle initialized by `strfence_utf8_validator_init` that has
/// not yet been released, and must not be used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_utf8_validator_deinit(storage: *mut StrfenceUtf8Validator) {
    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if !storage.is_null() && storage.is_aligned() {
            // SAFETY: Caller guarantees a live in-place handle; no other reference remains.
            unsafe { ptr::drop_in_place(storage) };
        }
    }));
}

/// Creates a new incremental UTF-8 stream validator. Returns null on allocation failure.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_utf8_validator_new() -> *mut StrfenceUtf8Validator {
    std::panic::catch_unwind(AssertUnwindSafe(|| {
        // `Box::new_uninit` would abort the process when the allocator fails.
        // SAFETY: The handle type has a nonzero size.
        let storage = unsafe { std::alloc::alloc(Layout::new::<StrfenceUtf8Validator>()) };
        let handle = storage.cast::<StrfenceUtf8Validator>();
        // SAFETY: `handle` is null, which is rejected, or fresh, aligned, writable storage.
        match unsafe { strfence_utf8_validator_init(handle) } {
            StrfenceStatus::Ok => handle,
            _ => ptr::null_mut(),
        }
    }))
    .unwrap_or(ptr::null_mut())
}

/// Frees a validator allocated by [`strfence_utf8_validator_new`]. Null is a no-op.
///
/// # Safety
///
/// `handle` must be null or a pointer returned by [`strfence_utf8_validator_new`]
/// that has not yet been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_utf8_validator_free(handle: *mut StrfenceUtf8Validator) {
    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if !handle.is_null() && handle.is_aligned() {
            // SAFETY: Caller passes ownership of a live `Box::into_raw` handle once.
            drop(unsafe { Box::from_raw(handle) });
        }
    }));
}

/// Validates the next chunk of stream bytes, latching any error fail-closed.
///
/// # Safety
///
/// `handle` must be a valid validator handle; `chunk` must be non-null and readable
/// for `chunk_len` bytes; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_utf8_validator_push(
    handle: *mut StrfenceUtf8Validator,
    chunk: *const u8,
    chunk_len: usize,
    out_error: *mut StrfenceStreamUtf8Error,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        let bytes = match unsafe { raw_slice(chunk, chunk_len) } {
            Ok(b) => b,
            Err(s) => return s,
        };
        let Ok(mut inner) = handle_ref.inner.try_borrow_mut() else {
            return StrfenceStatus::InvalidArgument;
        };
        if let Some(finished) = inner.finished {
            return match finished {
                Ok(_) => StrfenceStatus::StreamFinished,
                Err(err) => unsafe { record_stream_utf8_error(out_error, err) },
            };
        }
        let Some(validator) = inner.validator.as_mut() else {
            return StrfenceStatus::InternalError;
        };
        let res = validator.push(bytes);
        inner.total_bytes = validator.total_bytes();
        match res {
            Ok(()) => StrfenceStatus::Ok,
            Err(err) => unsafe { record_stream_utf8_error(out_error, err) },
        }
    })
}

/// Finalizes stream validation, rejecting any incomplete trailing scalar.
///
/// # Safety
///
/// `handle` must be a valid validator handle; `out_total_bytes` and `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_utf8_validator_finish(
    handle: *mut StrfenceUtf8Validator,
    out_total_bytes: *mut u64,
    out_error: *mut StrfenceStreamUtf8Error,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_total_bytes) } {
            return s;
        }
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        let Ok(mut inner) = handle_ref.inner.try_borrow_mut() else {
            return StrfenceStatus::InvalidArgument;
        };
        if let Some(finished) = inner.finished {
            return match finished {
                Ok(_) => StrfenceStatus::StreamFinished,
                Err(err) => unsafe { record_stream_utf8_error(out_error, err) },
            };
        }
        let Some(validator) = inner.validator.take() else {
            return StrfenceStatus::InternalError;
        };
        let res = validator.finish();
        inner.finished = Some(res);
        match res {
            Ok(total) => {
                inner.total_bytes = total;
                if !out_total_bytes.is_null() {
                    if let Err(s) = unsafe { write_out(out_total_bytes, total) } {
                        return s;
                    }
                }
                StrfenceStatus::Ok
            }
            Err(err) => unsafe { record_stream_utf8_error(out_error, err) },
        }
    })
}

/// Queries the cumulative byte count accepted by `handle`.
///
/// # Safety
///
/// `handle` must be a valid validator handle; `out_total_bytes` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_utf8_validator_total_bytes(
    handle: *const StrfenceUtf8Validator,
    out_total_bytes: *mut u64,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_total_bytes) {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        let Ok(inner) = handle_ref.inner.try_borrow() else {
            return StrfenceStatus::InvalidArgument;
        };
        match unsafe { write_out(out_total_bytes, inner.total_bytes) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

// -------------------------------------------------------------------------- //
// Streaming: StreamClamper                                                   //
// -------------------------------------------------------------------------- //

struct ClamperInner {
    raw_slice: *mut [u8],
    /// `true` when `raw_slice` was allocated by the library and must be freed on drop;
    /// `false` when the caller supplied the prefix buffer (in-place constructors).
    owns_buffer: bool,
    clamper: Option<StreamClamper<'static, 'static>>,
    max_bytes: usize,
    total_bytes: u64,
    finished: Option<Result<StrfenceStreamClampResult, StreamUtf8Error>>,
}

impl Drop for ClamperInner {
    fn drop(&mut self) {
        // Drop `StreamClamper` before touching `raw_slice`.
        self.clamper = None;
        if self.owns_buffer && !self.raw_slice.is_null() {
            // SAFETY: `raw_slice` came from `Box::into_raw` and is no longer borrowed.
            drop(unsafe { Box::from_raw(self.raw_slice) });
        }
        self.raw_slice = ptr::slice_from_raw_parts_mut(ptr::null_mut(), 0);
    }
}

/// Opaque handle for streaming UTF-8 clamping into an owned or caller-supplied prefix buffer,
/// with an optional truncation suffix borrowed until `finish`.
pub struct StrfenceStreamClamper {
    inner: RefCell<ClamperInner>,
}

/// Shared in-place constructor body for `StrfenceStreamClamper`.
///
/// # Safety
///
/// `storage` must be non-null, aligned, and writable for the full handle size; `raw_slice` must
/// be a uniquely writable slice that outlives the handle and is disjoint from `suffix`;
/// `owns_buffer` must be `true` only when `raw_slice` came from [`alloc_boxed_slice`].
unsafe fn clamper_init_with_buffer(
    storage: *mut StrfenceStreamClamper,
    raw_slice: *mut [u8],
    owns_buffer: bool,
    suffix: &'static str,
) -> Result<(), StrfenceStatus> {
    check_in_place_storage(storage)?;
    let max_bytes = raw_slice.len();
    // SAFETY: `raw_slice` is uniquely owned and stays alive until `ClamperInner::drop`
    // runs after `clamper` is set to `None`.
    let buf: &'static mut [u8] = unsafe { &mut *raw_slice };
    let clamper = StreamClamper::with_suffix(buf, suffix);
    // SAFETY: `storage` is valid for writes; the handle moves the `'static` borrows along
    // with it, and the caller keeps storage and buffer alive until `*_deinit`.
    unsafe {
        storage.write(StrfenceStreamClamper {
            inner: RefCell::new(ClamperInner {
                raw_slice,
                owns_buffer,
                clamper: Some(clamper),
                max_bytes,
                total_bytes: 0,
                finished: None,
            }),
        })
    };
    Ok(())
}

/// [`clamper_init_with_buffer`] over a fresh library-owned buffer of `max_bytes` bytes.
///
/// # Safety
///
/// Same contract as [`strfence_stream_clamper_init_alloc`].
unsafe fn clamper_init_owned(
    storage: *mut StrfenceStreamClamper,
    max_bytes: usize,
    suffix: &'static str,
) -> Result<(), StrfenceStatus> {
    let Some(raw_slice) = alloc_boxed_slice(max_bytes) else {
        return Err(if max_bytes > isize::MAX as usize {
            StrfenceStatus::LengthOverflow
        } else {
            StrfenceStatus::InternalError
        });
    };
    // SAFETY: The caller passes checked storage; `raw_slice` came from `alloc_boxed_slice`.
    unsafe { clamper_init_with_buffer(storage, raw_slice, true, suffix) }.inspect_err(|_| {
        // SAFETY: The handle was not written, so `raw_slice` is unaliased.
        drop(unsafe { Box::from_raw(raw_slice) });
    })
}

/// Shared body of the heap constructors: boxes the handle that `init` initializes and writes
/// the resulting status to `out_status` when that is non-null.
///
/// # Safety
///
/// `out_status` must be null or aligned writable storage; `init` must initialize the storage
/// it is given whenever it returns [`StrfenceStatus::Ok`].
unsafe fn clamper_new_boxed(
    out_status: *mut StrfenceStatus,
    init: impl FnOnce(*mut StrfenceStreamClamper) -> StrfenceStatus,
) -> *mut StrfenceStreamClamper {
    std::panic::catch_unwind(AssertUnwindSafe(|| {
        if unsafe { clear_optional(out_status) }.is_err() {
            return None;
        }
        let mut storage = Box::<StrfenceStreamClamper>::new_uninit();
        let status = init(storage.as_mut_ptr());
        if !out_status.is_null() {
            // SAFETY: Non-null and aligned because `clear_optional` succeeded above.
            unsafe { out_status.write(status) };
        }
        if status == StrfenceStatus::Ok {
            // SAFETY: `init` succeeded, so `storage` is initialized.
            Some(Box::into_raw(unsafe { storage.assume_init() }))
        } else {
            None
        }
    }))
    .unwrap_or_else(|_| {
        if !out_status.is_null() && out_status.is_aligned() {
            // SAFETY: Checked non-null and aligned.
            unsafe { out_status.write(StrfenceStatus::InternalError) };
        }
        None
    })
    .unwrap_or(ptr::null_mut())
}

/// Byte size of an in-place `StrfenceStreamClamper` on this target.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_stream_clamper_sizeof() -> usize {
    size_of::<StrfenceStreamClamper>()
}

/// Required alignment of an in-place `StrfenceStreamClamper` on this target.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_stream_clamper_alignof() -> usize {
    align_of::<StrfenceStreamClamper>()
}

/// Initializes a streaming UTF-8 clamper directly in caller-provided storage, borrowing
/// `prefix_buf` as the prefix buffer. Performs no heap allocation. `prefix_buf` must remain
/// valid and unmodified until `strfence_stream_clamper_deinit`; its length is the prefix cap.
///
/// Returns `STRFENCE_STATUS_NULL_POINTER`, `STRFENCE_STATUS_INVALID_ARGUMENT` (misaligned
/// storage), or `STRFENCE_STATUS_LENGTH_OVERFLOW`.
///
/// # Safety
///
/// `storage` must be non-null, aligned, and writable for the full handle size; `prefix_buf` must
/// be non-null, uniquely writable for `prefix_buf_len` bytes, and must outlive the handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_clamper_init(
    storage: *mut StrfenceStreamClamper,
    prefix_buf: *mut u8,
    prefix_buf_len: usize,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_storage_and_buffer(storage, prefix_buf, prefix_buf_len) {
            return s;
        }
        let raw_slice = ptr::slice_from_raw_parts_mut(prefix_buf, prefix_buf_len);
        // SAFETY: `storage` checked above; `raw_slice` is unique for `prefix_buf_len` bytes
        // and is not owned by the library.
        match unsafe { clamper_init_with_buffer(storage, raw_slice, false, "") } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

/// Initializes a streaming UTF-8 clamper like [`strfence_stream_clamper_init`], with an
/// optional truncation `suffix` that `strfence_stream_clamper_finish` appends once the stream
/// has overflowed `prefix_buf_len`. The suffix is validated as strict UTF-8, is not reserved up
/// front, and must stay alive and unmodified until `strfence_stream_clamper_finish` (or an
/// earlier `strfence_stream_clamper_deinit`). Performs no heap allocation.
///
/// Returns the statuses of [`strfence_stream_clamper_init`], `STRFENCE_STATUS_INVALID_UTF8`
/// (with `out_error`) for a malformed `suffix`, or `STRFENCE_STATUS_INVALID_ARGUMENT` when
/// `suffix` overlaps `prefix_buf`.
///
/// # Safety
///
/// `storage` must be non-null, aligned, and writable for the full handle size; `prefix_buf` must
/// be non-null, uniquely writable for `prefix_buf_len` bytes, and must outlive the handle;
/// `suffix` must be non-null, readable for `suffix_len` bytes, disjoint from `prefix_buf`, and
/// outlive `finish`; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_clamper_init_with_suffix(
    storage: *mut StrfenceStreamClamper,
    prefix_buf: *mut u8,
    prefix_buf_len: usize,
    suffix: *const u8,
    suffix_len: usize,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        if let Err(s) = check_storage_and_buffer(storage, prefix_buf, prefix_buf_len) {
            return s;
        }
        let raw_slice = ptr::slice_from_raw_parts_mut(prefix_buf, prefix_buf_len);
        // SAFETY: The caller keeps `suffix` alive and unmodified until finish.
        let suffix_static: &'static str =
            match unsafe { validate_suffix(raw_slice, suffix, suffix_len, out_error) } {
                Ok(t) => t,
                Err(s) => return s,
            };
        // SAFETY: `storage` checked above; `raw_slice` is unique for `prefix_buf_len` bytes,
        // disjoint from `suffix`, and not owned by the library.
        match unsafe { clamper_init_with_buffer(storage, raw_slice, false, suffix_static) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

/// Initializes a streaming UTF-8 clamper directly in caller-provided storage, allocating an
/// owned `max_bytes` prefix buffer on the heap. Release it with
/// [`strfence_stream_clamper_deinit`]. Returns `STRFENCE_STATUS_LENGTH_OVERFLOW` when
/// `max_bytes > PTRDIFF_MAX` or `STRFENCE_STATUS_INTERNAL_ERROR` on allocation failure.
///
/// # Safety
///
/// `storage` must be non-null, aligned, and writable for the full handle size until deinit.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_clamper_init_alloc(
    storage: *mut StrfenceStreamClamper,
    max_bytes: usize,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_in_place_storage(storage) {
            return s;
        }
        // SAFETY: `storage` checked above.
        match unsafe { clamper_init_owned(storage, max_bytes, "") } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

/// Initializes a streaming UTF-8 clamper like [`strfence_stream_clamper_init_alloc`], with an
/// optional truncation `suffix` under the rules of [`strfence_stream_clamper_init_with_suffix`].
/// The suffix is borrowed, not copied; only the prefix buffer is allocated.
///
/// Returns the statuses of [`strfence_stream_clamper_init_alloc`], or
/// `STRFENCE_STATUS_INVALID_UTF8` (with `out_error`) for a malformed `suffix`.
///
/// # Safety
///
/// `storage` must be non-null, aligned, and writable for the full handle size until deinit;
/// `suffix` must be non-null, readable for `suffix_len` bytes, and outlive `finish`;
/// `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_clamper_init_alloc_with_suffix(
    storage: *mut StrfenceStreamClamper,
    max_bytes: usize,
    suffix: *const u8,
    suffix_len: usize,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        if let Err(s) = check_in_place_storage(storage) {
            return s;
        }
        // SAFETY: The caller keeps `suffix` alive and unmodified until finish. The prefix buffer
        // is allocated afterwards, so there is nothing to overlap yet.
        let suffix_static: &'static str =
            match unsafe { validate_suffix(&[], suffix, suffix_len, out_error) } {
                Ok(t) => t,
                Err(s) => return s,
            };
        // SAFETY: `storage` checked above.
        match unsafe { clamper_init_owned(storage, max_bytes, suffix_static) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

/// Releases a clamper created by `strfence_stream_clamper_init`,
/// `strfence_stream_clamper_init_alloc`, or either one's `_with_suffix` form. Null is a no-op.
/// Call this before freeing a caller-supplied prefix buffer.
///
/// # Safety
///
/// `storage` must be null or a handle initialized by the in-place constructors that has not
/// yet been released, and must not be used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_clamper_deinit(storage: *mut StrfenceStreamClamper) {
    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if !storage.is_null() && storage.is_aligned() {
            // SAFETY: Caller guarantees a live in-place handle; no other reference remains.
            unsafe { ptr::drop_in_place(storage) };
        }
    }));
}

/// Creates a streaming UTF-8 clamper retaining at most `max_bytes` bytes.
///
/// Returns null when `max_bytes > PTRDIFF_MAX` (which
/// [`strfence_stream_clamper_init_alloc`] reports as `STRFENCE_STATUS_LENGTH_OVERFLOW`) or when
/// the prefix buffer cannot be allocated (`STRFENCE_STATUS_INTERNAL_ERROR`);
/// [`strfence_stream_clamper_new_with_status`] tells the two apart.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_stream_clamper_new(max_bytes: usize) -> *mut StrfenceStreamClamper {
    // SAFETY: A null `out_status` is allowed.
    unsafe { strfence_stream_clamper_new_with_status(max_bytes, ptr::null_mut()) }
}

/// Creates a streaming UTF-8 clamper like [`strfence_stream_clamper_new`], reporting why a
/// null return happened.
///
/// `*out_status` is zeroed on entry when `out_status` is non-null and holds the construction
/// status on return: `STRFENCE_STATUS_OK` with a handle, otherwise the reason the handle is
/// null (`STRFENCE_STATUS_LENGTH_OVERFLOW` when `max_bytes > PTRDIFF_MAX`;
/// `STRFENCE_STATUS_INTERNAL_ERROR` when the prefix buffer cannot be allocated or a panic was
/// caught). A misaligned `out_status` cannot be written; the call then fails with null and
/// leaves it untouched.
///
/// # Safety
///
/// `out_status` may be null or aligned writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_clamper_new_with_status(
    max_bytes: usize,
    out_status: *mut StrfenceStatus,
) -> *mut StrfenceStreamClamper {
    // SAFETY: `clamper_new_boxed` passes valid, aligned, writable storage.
    unsafe {
        clamper_new_boxed(out_status, |storage| {
            strfence_stream_clamper_init_alloc(storage, max_bytes)
        })
    }
}

/// Creates a streaming UTF-8 clamper like [`strfence_stream_clamper_new_with_status`], with an
/// optional truncation `suffix` under the rules of [`strfence_stream_clamper_init_with_suffix`].
/// The suffix is borrowed, not copied, and must stay alive and unmodified until
/// `strfence_stream_clamper_finish` (or an earlier `strfence_stream_clamper_free`).
///
/// `*out_status` follows [`strfence_stream_clamper_new_with_status`] and can also be
/// `STRFENCE_STATUS_NULL_POINTER` for a null `suffix`, `STRFENCE_STATUS_INVALID_UTF8` (with
/// `out_error`) for a malformed one, or `STRFENCE_STATUS_INVALID_ARGUMENT` for a misaligned
/// `out_error`.
///
/// # Safety
///
/// `suffix` must be non-null, readable for `suffix_len` bytes, and outlive `finish`;
/// `out_status` and `out_error` may be null or aligned writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_clamper_new_with_suffix(
    max_bytes: usize,
    suffix: *const u8,
    suffix_len: usize,
    out_status: *mut StrfenceStatus,
    out_error: *mut StrfenceUtf8Error,
) -> *mut StrfenceStreamClamper {
    // SAFETY: `clamper_new_boxed` passes valid, aligned, writable storage.
    unsafe {
        clamper_new_boxed(out_status, |storage| {
            strfence_stream_clamper_init_alloc_with_suffix(
                storage, max_bytes, suffix, suffix_len, out_error,
            )
        })
    }
}

/// Frees a [`StrfenceStreamClamper`]. Null is a safe no-op.
///
/// # Safety
///
/// `handle` must be null or a pointer returned by [`strfence_stream_clamper_new`],
/// [`strfence_stream_clamper_new_with_status`], or [`strfence_stream_clamper_new_with_suffix`]
/// that has not yet been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_clamper_free(handle: *mut StrfenceStreamClamper) {
    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if !handle.is_null() && handle.is_aligned() {
            // SAFETY: Caller passes ownership of a live `Box::into_raw` handle once.
            drop(unsafe { Box::from_raw(handle) });
        }
    }));
}

/// Returns the configured prefix capacity of `handle`.
///
/// # Safety
///
/// `handle` must be a valid clamper handle; `out_max_bytes` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_clamper_max_bytes(
    handle: *const StrfenceStreamClamper,
    out_max_bytes: *mut usize,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_max_bytes) {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        let Ok(inner) = handle_ref.inner.try_borrow() else {
            return StrfenceStatus::InvalidArgument;
        };
        match unsafe { write_out(out_max_bytes, inner.max_bytes) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

/// Queries the cumulative byte count accepted by `handle`.
///
/// # Safety
///
/// `handle` must be a valid clamper handle; `out_total_bytes` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_clamper_total_bytes(
    handle: *const StrfenceStreamClamper,
    out_total_bytes: *mut u64,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_total_bytes) {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        let Ok(inner) = handle_ref.inner.try_borrow() else {
            return StrfenceStatus::InvalidArgument;
        };
        match unsafe { write_out(out_total_bytes, inner.total_bytes) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

/// Validates `chunk` and captures leading prefix bytes into `handle`. A `chunk` that overlaps
/// the borrowed prefix buffer is rejected with `STRFENCE_STATUS_INVALID_ARGUMENT` before
/// anything is read, leaving `handle` unchanged.
///
/// # Safety
///
/// `handle` must be a valid clamper handle; `chunk` must be non-null and readable for
/// `chunk_len` bytes; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_clamper_push(
    handle: *mut StrfenceStreamClamper,
    chunk: *const u8,
    chunk_len: usize,
    out_error: *mut StrfenceStreamUtf8Error,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        if let Err(s) = check_range(chunk, chunk_len) {
            return s;
        }
        let Ok(mut inner) = handle_ref.inner.try_borrow_mut() else {
            return StrfenceStatus::InvalidArgument;
        };
        if let Some(finished) = inner.finished {
            return match finished {
                Ok(_) => StrfenceStatus::StreamFinished,
                Err(err) => unsafe { record_stream_utf8_error(out_error, err) },
            };
        }
        if let Err(s) = check_not_lent(inner.raw_slice, chunk, chunk_len) {
            return s;
        }
        let bytes = match unsafe { raw_slice(chunk, chunk_len) } {
            Ok(b) => b,
            Err(s) => return s,
        };
        let Some(clamper) = inner.clamper.as_mut() else {
            return StrfenceStatus::InternalError;
        };
        let res = clamper.push(bytes);
        inner.total_bytes = clamper.total_bytes();
        match res {
            Ok(()) => StrfenceStatus::Ok,
            Err(err) => unsafe { record_stream_utf8_error(out_error, err) },
        }
    })
}

/// Finalizes stream clamping, appending the truncation suffix when the stream overflowed the
/// prefix buffer and the suffix fits it, and outputs metadata (`out_result`). `retained_len`
/// includes an applied suffix; `retained_prefix_bytes` and `dropped_bytes` do not.
///
/// # Safety
///
/// `handle` must be a valid clamper handle; `out_result` must be non-null and aligned;
/// `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_clamper_finish(
    handle: *mut StrfenceStreamClamper,
    out_result: *mut StrfenceStreamClampResult,
    out_error: *mut StrfenceStreamUtf8Error,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        if let Err(s) = check_out_ptr(out_result) {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        let Ok(mut inner) = handle_ref.inner.try_borrow_mut() else {
            return StrfenceStatus::InvalidArgument;
        };
        if let Some(finished) = inner.finished {
            return match finished {
                Ok(_) => StrfenceStatus::StreamFinished,
                Err(err) => unsafe { record_stream_utf8_error(out_error, err) },
            };
        }
        let Some(clamper) = inner.clamper.take() else {
            return StrfenceStatus::InternalError;
        };
        match clamper.finish() {
            Ok(res) => {
                let summary = StrfenceStreamClampResult {
                    original_len: res.original_len(),
                    dropped_bytes: res.dropped_bytes(),
                    retained_len: res.text().len(),
                    was_truncated: res.was_truncated(),
                    retained_prefix_bytes: res.retained_prefix_bytes(),
                    suffix_applied: res.suffix_applied(),
                };
                inner.total_bytes = summary.original_len;
                inner.finished = Some(Ok(summary));
                match unsafe { write_out(out_result, summary) } {
                    Ok(()) => StrfenceStatus::Ok,
                    Err(s) => s,
                }
            }
            Err(err) => {
                inner.finished = Some(Err(err));
                unsafe { record_stream_utf8_error(out_error, err) }
            }
        }
    })
}

/// Borrows the finalized clamped UTF-8 bytes of `handle`, an applied truncation suffix included.
///
/// # Safety
///
/// `handle` must be a valid finalized clamper handle; `out_ptr` and `out_len` must be
/// non-null and aligned. Returned `*out_ptr` is valid until `strfence_stream_clamper_free` or
/// `strfence_stream_clamper_deinit`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_clamper_data(
    handle: *const StrfenceStreamClamper,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_ptr) {
            return s;
        }
        if let Err(s) = check_out_ptr(out_len) {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        let Ok(inner) = handle_ref.inner.try_borrow() else {
            return StrfenceStatus::InvalidArgument;
        };
        let summary = match inner.finished {
            Some(Ok(summary)) => summary,
            Some(Err(_)) => return StrfenceStatus::InvalidUtf8,
            None => return StrfenceStatus::InvalidArgument,
        };
        if summary.retained_len == 0 {
            if let Err(s) = unsafe { write_out(out_ptr, EMPTY_BYTES.as_ptr()) } {
                return s;
            }
            return match unsafe { write_out(out_len, 0) } {
                Ok(()) => StrfenceStatus::Ok,
                Err(s) => s,
            };
        }
        // SAFETY: `inner.clamper` is `None` after `finish`, so `raw_slice` is unaliased
        // and holds `summary.retained_len <= max_bytes` valid UTF-8 bytes.
        let slice = unsafe { &(&*inner.raw_slice)[..summary.retained_len] };
        if let Err(s) = unsafe { write_out(out_ptr, slice.as_ptr()) } {
            return s;
        }
        match unsafe { write_out(out_len, summary.retained_len) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

/// Copies the finalized clamped UTF-8 bytes from `handle`, an applied truncation suffix
/// included, into caller buffer `dst`, which must not overlap them.
///
/// # Safety
///
/// `handle` must be a valid finalized clamper handle; `dst` must be non-null and writable
/// for `dst_len` bytes; `out_written` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_clamper_copy(
    handle: *const StrfenceStreamClamper,
    dst: *mut u8,
    dst_len: usize,
    out_written: *mut usize,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_written) {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        if dst.is_null() {
            return StrfenceStatus::NullPointer;
        }
        if dst_len > isize::MAX as usize || dst.addr().checked_add(dst_len).is_none() {
            return StrfenceStatus::LengthOverflow;
        }
        let Ok(inner) = handle_ref.inner.try_borrow() else {
            return StrfenceStatus::InvalidArgument;
        };
        let summary = match inner.finished {
            Some(Ok(summary)) => summary,
            Some(Err(_)) => return StrfenceStatus::InvalidUtf8,
            None => return StrfenceStatus::InvalidArgument,
        };
        if dst_len < summary.retained_len {
            return StrfenceStatus::BufferTooSmall;
        }
        if summary.retained_len > 0 {
            let raw_ptr = inner.raw_slice.cast::<u8>();
            if let Err(s) = check_disjoint(dst, dst_len, raw_ptr, summary.retained_len) {
                return s;
            }
            let dst_slice = match unsafe { raw_slice_mut(dst, dst_len) } {
                Ok(s) => s,
                Err(s) => return s,
            };
            // SAFETY: `inner.clamper` is `None`, and exactly these bytes are disjoint from `dst`.
            let src_slice = unsafe { core::slice::from_raw_parts(raw_ptr, summary.retained_len) };
            dst_slice[..summary.retained_len].copy_from_slice(src_slice);
        }
        match unsafe { write_out(out_written, summary.retained_len) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

// -------------------------------------------------------------------------- //
// Streaming: StreamChunker                                                   //
// -------------------------------------------------------------------------- //

struct ChunkerInner {
    raw_slice: *mut [u8],
    /// `true` when `raw_slice` was allocated by the library and must be freed on drop;
    /// `false` when the caller supplied the chunk buffer (in-place constructors).
    owns_buffer: bool,
    chunker: Option<StreamChunker<'static>>,
    max_bytes: usize,
    total_bytes: u64,
    queued_chunks: VecDeque<Box<[u8]>>,
    current_pulled: Option<Box<[u8]>>,
    recovered: Option<Box<[u8]>>,
}

impl Drop for ChunkerInner {
    fn drop(&mut self) {
        self.chunker = None;
        if self.owns_buffer && !self.raw_slice.is_null() {
            // SAFETY: `raw_slice` came from `Box::into_raw` and is no longer borrowed.
            drop(unsafe { Box::from_raw(self.raw_slice) });
        }
        self.raw_slice = ptr::slice_from_raw_parts_mut(ptr::null_mut(), 0);
        self.queued_chunks = VecDeque::new();
        self.current_pulled = None;
        self.recovered = None;
    }
}

/// Opaque handle for lossless streaming UTF-8 chunking.
pub struct StrfenceStreamChunker {
    inner: RefCell<ChunkerInner>,
}

/// Shared in-place constructor body for `StrfenceStreamChunker`.
///
/// # Safety
///
/// `storage` must be non-null, aligned, and writable for the full handle size; `raw_slice` must
/// be a uniquely writable slice that outlives the handle; `owns_buffer` must be `true` only when
/// `raw_slice` came from [`alloc_boxed_slice`].
unsafe fn chunker_init_with_buffer(
    storage: *mut StrfenceStreamChunker,
    raw_slice: *mut [u8],
    owns_buffer: bool,
) -> Result<usize, StreamChunkError> {
    let max_bytes = raw_slice.len();
    // SAFETY: `raw_slice` is uniquely owned until `ChunkerInner::drop` after `chunker = None`.
    let buf: &'static mut [u8] = unsafe { &mut *raw_slice };
    match StreamChunker::new(buf) {
        Ok(chunker) => {
            // SAFETY: `storage` is valid for writes; the `'static` borrow moves with the
            // handle, and the caller keeps storage and buffer alive until `*_deinit`.
            unsafe {
                storage.write(StrfenceStreamChunker {
                    inner: RefCell::new(ChunkerInner {
                        raw_slice,
                        owns_buffer,
                        chunker: Some(chunker),
                        max_bytes,
                        total_bytes: 0,
                        queued_chunks: VecDeque::new(),
                        current_pulled: None,
                        recovered: None,
                    }),
                })
            };
            Ok(max_bytes)
        }
        Err(err) => Err(err),
    }
}

/// Byte size of an in-place `StrfenceStreamChunker` on this target.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_stream_chunker_sizeof() -> usize {
    size_of::<StrfenceStreamChunker>()
}

/// Required alignment of an in-place `StrfenceStreamChunker` on this target.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_stream_chunker_alignof() -> usize {
    align_of::<StrfenceStreamChunker>()
}

/// Initializes a streaming lossless UTF-8 chunker directly in caller-provided storage, borrowing
/// `chunk_buf` (at least 4 bytes) as the chunk buffer. Performs no heap allocation in callback
/// mode (`cb != NULL`); pull mode still queues copies. `chunk_buf` must remain valid and
/// unmodified until `strfence_stream_chunker_deinit`.
///
/// # Safety
///
/// `storage` must be non-null, aligned, and writable for the full handle size; `chunk_buf` must
/// be non-null and uniquely writable for `chunk_buf_len` bytes, outliving the handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_chunker_init(
    storage: *mut StrfenceStreamChunker,
    chunk_buf: *mut u8,
    chunk_buf_len: usize,
    out_error: *mut StrfenceStreamChunkError,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        if let Err(s) = check_in_place_storage(storage) {
            return s;
        }
        if chunk_buf.is_null() {
            return StrfenceStatus::NullPointer;
        }
        if chunk_buf_len > isize::MAX as usize
            || chunk_buf.addr().checked_add(chunk_buf_len).is_none()
        {
            return StrfenceStatus::LengthOverflow;
        }
        let raw_slice = ptr::slice_from_raw_parts_mut(chunk_buf, chunk_buf_len);
        // SAFETY: `storage` and `chunk_buf` checked above; the slice is not library-owned.
        match unsafe { chunker_init_with_buffer(storage, raw_slice, false) } {
            Ok(_) => StrfenceStatus::Ok,
            Err(err) => unsafe { record_stream_chunk_error(out_error, err) },
        }
    })
}

/// Initializes a streaming lossless UTF-8 chunker directly in caller-provided storage,
/// allocating an owned `max_bytes` (>= 4) chunk buffer on the heap. Release it with
/// [`strfence_stream_chunker_deinit`].
///
/// Returns the status (also written to `out_status`): `STRFENCE_STATUS_BUFFER_TOO_SMALL` when
/// `max_bytes < 4`, `STRFENCE_STATUS_LENGTH_OVERFLOW` when `max_bytes > PTRDIFF_MAX`, or
/// `STRFENCE_STATUS_INTERNAL_ERROR` on allocation failure.
///
/// # Safety
///
/// `storage` must be non-null, aligned, and writable for the full handle size until deinit.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_chunker_init_alloc(
    storage: *mut StrfenceStreamChunker,
    max_bytes: usize,
    out_status: *mut StrfenceStatus,
    out_error: *mut StrfenceStreamChunkError,
) -> StrfenceStatus {
    ffi_guard(|| {
        // This fails only for a misaligned `out_status`, which cannot be written.
        if let Err(s) = unsafe { clear_optional(out_status) } {
            return s;
        }
        if let Err(s) = unsafe { clear_optional(out_error) } {
            if !out_status.is_null() && out_status.is_aligned() {
                // SAFETY: Checked non-null and aligned.
                unsafe { out_status.write(s) };
            }
            return s;
        }
        let status = (|| {
            if let Err(s) = check_in_place_storage(storage) {
                return s;
            }
            let Some(raw_slice) = alloc_boxed_slice(max_bytes) else {
                return if max_bytes > isize::MAX as usize {
                    StrfenceStatus::LengthOverflow
                } else {
                    StrfenceStatus::InternalError
                };
            };
            // SAFETY: `storage` checked above; `raw_slice` came from `alloc_boxed_slice`.
            match unsafe { chunker_init_with_buffer(storage, raw_slice, true) } {
                Ok(_) => StrfenceStatus::Ok,
                Err(err) => {
                    // SAFETY: The handle was not written, so `raw_slice` is unaliased.
                    drop(unsafe { Box::from_raw(raw_slice) });
                    unsafe { record_stream_chunk_error(out_error, err) }
                }
            }
        })();
        if !out_status.is_null() && out_status.is_aligned() {
            // SAFETY: Checked non-null and aligned.
            unsafe { out_status.write(status) };
        }
        status
    })
}

/// Releases a chunker created by `strfence_stream_chunker_init` or
/// `strfence_stream_chunker_init_alloc`. Null is a no-op. Call this before freeing a
/// caller-supplied chunk buffer.
///
/// # Safety
///
/// `storage` must be null or a handle initialized by the in-place constructors that has not
/// yet been released, is not executing a callback, and must not be used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_chunker_deinit(storage: *mut StrfenceStreamChunker) {
    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if !storage.is_null() && storage.is_aligned() {
            // SAFETY: Caller guarantees a live in-place handle; no other reference remains.
            unsafe { ptr::drop_in_place(storage) };
        }
    }));
}

/// Creates a streaming lossless UTF-8 chunker with chunk limit `max_bytes` (>= 4).
///
/// # Safety
///
/// `out_status` and `out_error` may be null or aligned writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_chunker_new(
    max_bytes: usize,
    out_status: *mut StrfenceStatus,
    out_error: *mut StrfenceStreamChunkError,
) -> *mut StrfenceStreamChunker {
    std::panic::catch_unwind(AssertUnwindSafe(|| {
        let mut storage = Box::<StrfenceStreamChunker>::new_uninit();
        // SAFETY: The fresh `Box` provides valid, aligned, writable storage.
        let status = unsafe {
            strfence_stream_chunker_init_alloc(
                storage.as_mut_ptr(),
                max_bytes,
                out_status,
                out_error,
            )
        };
        if status == StrfenceStatus::Ok {
            // SAFETY: `strfence_stream_chunker_init_alloc` succeeded, so `storage` is initialized.
            Some(Box::into_raw(unsafe { storage.assume_init() }))
        } else {
            None
        }
    }))
    .unwrap_or_else(|_| {
        if !out_status.is_null() && out_status.is_aligned() {
            // SAFETY: Checked non-null and aligned.
            unsafe { out_status.write(StrfenceStatus::InternalError) };
        }
        None
    })
    .unwrap_or(ptr::null_mut())
}

/// Frees a [`StrfenceStreamChunker`]. Null is a safe no-op.
///
/// # Safety
///
/// `handle` must be null or a pointer returned by [`strfence_stream_chunker_new`]
/// that has not yet been freed and is not currently executing a callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_chunker_free(handle: *mut StrfenceStreamChunker) {
    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if !handle.is_null() && handle.is_aligned() {
            // SAFETY: Caller passes ownership of a live `Box::into_raw` handle once.
            drop(unsafe { Box::from_raw(handle) });
        }
    }));
}

/// Returns the maximum chunk size in bytes for `handle`.
///
/// # Safety
///
/// `handle` must be a valid chunker handle; `out_max_bytes` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_chunker_max_bytes(
    handle: *const StrfenceStreamChunker,
    out_max_bytes: *mut usize,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_max_bytes) {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        let Ok(inner) = handle_ref.inner.try_borrow() else {
            return StrfenceStatus::InvalidArgument;
        };
        match unsafe { write_out(out_max_bytes, inner.max_bytes) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

/// Returns the byte counter of `handle` in `*out_total_bytes`.
///
/// The counter is maintained by this C layer (`strfence::stream::StreamChunker` has no
/// `total_bytes`) and never moves backwards. After each [`strfence_stream_chunker_push`] that
/// returns `STRFENCE_STATUS_OK` it is the sum of the pushed `chunk_len` values, including the
/// bytes of a partial scalar still carried. After a push that returns
/// `STRFENCE_STATUS_INVALID_UTF8` it is the larger of the previous value and
/// `out_error.utf8.valid_up_to`. Errors from `flush`/`finish` and
/// `STRFENCE_STATUS_STREAM_FINISHED` leave it unchanged.
///
/// # Safety
///
/// `handle` must be a valid chunker handle; `out_total_bytes` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_chunker_total_bytes(
    handle: *const StrfenceStreamChunker,
    out_total_bytes: *mut u64,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_total_bytes) {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        let Ok(inner) = handle_ref.inner.try_borrow() else {
            return StrfenceStatus::InvalidArgument;
        };
        match unsafe { write_out(out_total_bytes, inner.total_bytes) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

unsafe fn chunker_run(
    inner: &mut ChunkerInner,
    cb: StrfenceChunkCallback,
    user_data: *mut core::ffi::c_void,
    out_error: *mut StrfenceStreamChunkError,
    op: impl FnOnce(&mut StreamChunker<'static>, &mut dyn FnMut(&str)) -> Result<(), StreamChunkError>,
) -> StrfenceStatus {
    // Keep `current_pulled`: the caller may be pushing that very chunk back.
    if let Some(func) = cb {
        while let Some(pending) = inner.queued_chunks.pop_front() {
            // SAFETY: Caller supplies valid C callback `func` and `user_data`.
            unsafe { func(pending.as_ptr(), pending.len(), user_data) };
        }
    }
    let Some(chunker) = inner.chunker.as_mut() else {
        return StrfenceStatus::InternalError;
    };
    let queue = &mut inner.queued_chunks;
    let mut emit = |part: &str| {
        if let Some(func) = cb {
            // SAFETY: Caller supplies valid C callback `func` and `user_data`;
            // `inner` remains exclusively borrowed via `RefCell` to guard re-entrancy.
            unsafe { func(part.as_ptr(), part.len(), user_data) };
        } else {
            queue.push_back(part.as_bytes().to_vec().into_boxed_slice());
        }
    };
    match op(chunker, &mut emit) {
        Ok(()) => StrfenceStatus::Ok,
        Err(err) => unsafe { record_stream_chunk_error(out_error, err) },
    }
}

/// Processes `chunk` in callback mode (`cb != NULL`) or pull mode (`cb == NULL`). A `chunk` that
/// overlaps the borrowed chunk buffer is rejected with `STRFENCE_STATUS_INVALID_ARGUMENT` before
/// anything is read or delivered, leaving `handle` unchanged.
///
/// # Safety
///
/// `handle` must be a valid chunker handle; `chunk` must be non-null and readable for
/// `chunk_len` bytes; if `cb` is non-null it must not re-enter or free `handle`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_chunker_push(
    handle: *mut StrfenceStreamChunker,
    chunk: *const u8,
    chunk_len: usize,
    cb: StrfenceChunkCallback,
    user_data: *mut core::ffi::c_void,
    out_error: *mut StrfenceStreamChunkError,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        if let Err(s) = check_range(chunk, chunk_len) {
            return s;
        }
        let Ok(mut inner) = handle_ref.inner.try_borrow_mut() else {
            return StrfenceStatus::InvalidArgument;
        };
        // Also after `finish`: the core chunker borrows its buffer until the handle is dropped.
        if let Err(s) = check_not_lent(inner.raw_slice, chunk, chunk_len) {
            return s;
        }
        let bytes = match unsafe { raw_slice(chunk, chunk_len) } {
            Ok(b) => b,
            Err(s) => return s,
        };
        // The counter follows the rule the Python binding applies: it only moves forwards.
        let mut pushed_ok = false;
        let mut invalid_up_to: Option<u64> = None;
        let status = unsafe {
            chunker_run(&mut inner, cb, user_data, out_error, |chunker, emit| {
                let res = chunker.push(bytes, emit);
                match &res {
                    Ok(()) => pushed_ok = true,
                    Err(StreamChunkError::InvalidUtf8(utf8_err)) => {
                        invalid_up_to = Some(utf8_err.valid_up_to());
                    }
                    Err(_) => {}
                }
                res
            })
        };
        if pushed_ok {
            inner.total_bytes = inner.total_bytes.saturating_add(bytes.len() as u64);
        }
        if let Some(valid_up_to) = invalid_up_to {
            inner.total_bytes = inner.total_bytes.max(valid_up_to);
        }
        status
    })
}

/// Flushes buffered complete UTF-8 scalars in callback or pull mode.
///
/// # Safety
///
/// `handle` must be a valid chunker handle; if `cb` is non-null it must not re-enter
/// or free `handle`; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_chunker_flush(
    handle: *mut StrfenceStreamChunker,
    cb: StrfenceChunkCallback,
    user_data: *mut core::ffi::c_void,
    out_error: *mut StrfenceStreamChunkError,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        let Ok(mut inner) = handle_ref.inner.try_borrow_mut() else {
            return StrfenceStatus::InvalidArgument;
        };
        unsafe {
            chunker_run(&mut inner, cb, user_data, out_error, |chunker, emit| {
                chunker.flush(emit)
            })
        }
    })
}

/// Finalizes the stream and delivers the final chunk in callback or pull mode.
///
/// # Safety
///
/// `handle` must be a valid chunker handle; if `cb` is non-null it must not re-enter
/// or free `handle`; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_chunker_finish(
    handle: *mut StrfenceStreamChunker,
    cb: StrfenceChunkCallback,
    user_data: *mut core::ffi::c_void,
    out_error: *mut StrfenceStreamChunkError,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        let Ok(mut inner) = handle_ref.inner.try_borrow_mut() else {
            return StrfenceStatus::InvalidArgument;
        };
        unsafe {
            chunker_run(&mut inner, cb, user_data, out_error, |chunker, emit| {
                chunker.finish(emit)
            })
        }
    })
}

/// Pulls the next queued chunk emitted in pull mode (`cb == NULL`).
///
/// # Safety
///
/// `handle` must be a valid chunker handle; `out_ptr`, `out_len`, and `out_has_chunk`
/// must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_chunker_next_chunk(
    handle: *mut StrfenceStreamChunker,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
    out_has_chunk: *mut bool,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_ptr) {
            return s;
        }
        if let Err(s) = check_out_ptr(out_len) {
            return s;
        }
        if let Err(s) = check_out_ptr(out_has_chunk) {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        let Ok(mut inner) = handle_ref.inner.try_borrow_mut() else {
            return StrfenceStatus::InvalidArgument;
        };
        if let Some(chunk) = inner.queued_chunks.pop_front() {
            inner.current_pulled = Some(chunk);
            // Export the pointer derived from the stored reference: writing through `inner`
            // retags the borrow stack, so a pointer taken from `chunk` before the store
            // would be invalid by the time the caller dereferences it (Stacked Borrows).
            let current = inner.current_pulled.as_deref().unwrap_or_default();
            let ptr = current.as_ptr();
            let len = current.len();
            if let Err(s) = unsafe { write_out(out_ptr, ptr) } {
                return s;
            }
            if let Err(s) = unsafe { write_out(out_len, len) } {
                return s;
            }
            if let Err(s) = unsafe { write_out(out_has_chunk, true) } {
                return s;
            }
        } else {
            inner.current_pulled = None;
            if let Err(s) = unsafe { write_out(out_ptr, EMPTY_BYTES.as_ptr()) } {
                return s;
            }
            if let Err(s) = unsafe { write_out(out_len, 0) } {
                return s;
            }
            if let Err(s) = unsafe { write_out(out_has_chunk, false) } {
                return s;
            }
        }
        StrfenceStatus::Ok
    })
}

/// One-shot recovery of valid, undelivered buffered text after a stream failure.
///
/// # Safety
///
/// `handle` must be a valid chunker handle; `out_ptr`, `out_len`, and `out_has_data`
/// must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_stream_chunker_recover(
    handle: *mut StrfenceStreamChunker,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
    out_has_data: *mut bool,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_ptr) {
            return s;
        }
        if let Err(s) = check_out_ptr(out_len) {
            return s;
        }
        if let Err(s) = check_out_ptr(out_has_data) {
            return s;
        }
        let handle_ref = match unsafe { handle_ref(handle) } {
            Ok(h) => h,
            Err(s) => return s,
        };
        let Ok(mut inner) = handle_ref.inner.try_borrow_mut() else {
            return StrfenceStatus::InvalidArgument;
        };
        let Some(chunker) = inner.chunker.as_mut() else {
            return StrfenceStatus::InternalError;
        };
        let recovered = chunker
            .recover()
            .map(|s| s.as_bytes().to_vec().into_boxed_slice());
        if let Some(buf) = recovered {
            inner.recovered = Some(buf);
            // See `strfence_stream_chunker_next_chunk`: derive the pointer after the store.
            let stored = inner.recovered.as_deref().unwrap_or_default();
            let ptr = stored.as_ptr();
            let len = stored.len();
            if let Err(s) = unsafe { write_out(out_ptr, ptr) } {
                return s;
            }
            if let Err(s) = unsafe { write_out(out_len, len) } {
                return s;
            }
            if let Err(s) = unsafe { write_out(out_has_data, true) } {
                return s;
            }
        } else {
            inner.recovered = None;
            if let Err(s) = unsafe { write_out(out_ptr, EMPTY_BYTES.as_ptr()) } {
                return s;
            }
            if let Err(s) = unsafe { write_out(out_len, 0) } {
                return s;
            }
            if let Err(s) = unsafe { write_out(out_has_data, false) } {
                return s;
            }
        }
        StrfenceStatus::Ok
    })
}

// -------------------------------------------------------------------------- //
// Preview: Line & Word Clamping                                              //
// -------------------------------------------------------------------------- //

/// Validates `input` and clamps to whole LF/CRLF lines within `max_bytes`.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_preview_clamp_lines(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    out_result: *mut StrfenceClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_clamp_op(input, input_len, out_result, out_error, |b| {
            clamp_utf8_lines(b, max_bytes)
        })
    }
}

/// Validates `input` and clamps to whole lines within `max_bytes`, reserving `suffix_bytes` on truncation.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_preview_clamp_lines_for_suffix(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    suffix_bytes: usize,
    out_result: *mut StrfenceClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_clamp_op(input, input_len, out_result, out_error, |b| {
            clamp_utf8_lines_for_suffix(b, max_bytes, suffix_bytes)
        })
    }
}

/// Validates `input` and clamps to at most `max_lines` lines and `max_bytes` bytes.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_preview_clamp_max_lines(
    input: *const u8,
    input_len: usize,
    max_lines: usize,
    max_bytes: usize,
    out_result: *mut StrfenceClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_clamp_op(input, input_len, out_result, out_error, |b| {
            clamp_utf8_max_lines(b, max_lines, max_bytes)
        })
    }
}

/// Validates `input` and clamps to at most `max_lines` lines and `max_bytes` bytes, reserving
/// `suffix_bytes` of the byte cap when either cap truncates.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_preview_clamp_max_lines_for_suffix(
    input: *const u8,
    input_len: usize,
    max_lines: usize,
    max_bytes: usize,
    suffix_bytes: usize,
    out_result: *mut StrfenceClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_clamp_op(input, input_len, out_result, out_error, |b| {
            clamp_utf8_max_lines_for_suffix(b, max_lines, max_bytes, suffix_bytes)
        })
    }
}

/// Validates `input` and clamps to word boundaries within `max_bytes`.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_preview_clamp_words(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    out_result: *mut StrfenceClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_clamp_op(input, input_len, out_result, out_error, |b| {
            clamp_utf8_words(b, max_bytes)
        })
    }
}

/// Validates `input` and clamps to word boundaries within `max_bytes`, reserving `suffix_bytes` on truncation.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_preview_clamp_words_for_suffix(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    suffix_bytes: usize,
    out_result: *mut StrfenceClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_clamp_op(input, input_len, out_result, out_error, |b| {
            clamp_utf8_words_for_suffix(b, max_bytes, suffix_bytes)
        })
    }
}

// -------------------------------------------------------------------------- //
// Markdown Previews & Chunks                                                 //
// -------------------------------------------------------------------------- //

fn map_markdown_clamp(res: MarkdownPiece<'_>) -> StrfenceMarkdownClampResult {
    StrfenceMarkdownClampResult {
        retained_len: res.body().len(),
        rendered_len: res.rendered_len(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        was_truncated: res.was_truncated(),
        closes_fence: res.closes_fence(),
    }
}

fn map_markdown_chunk(chunk: &MarkdownChunk<'_>) -> StrfenceMarkdownChunk {
    StrfenceMarkdownChunk {
        offset: chunk.offset(),
        body_len: chunk.body().len(),
        rendered_len: chunk.rendered_len(),
        reopens_fence: chunk.reopens_fence(),
        closes_fence: chunk.closes_fence(),
    }
}

/// Validates `input` and clamps to a Markdown prefix whose rendered form, including a closing
/// fence for the code block it ends in, fits within `max_bytes`.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_markdown_clamp(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    out_result: *mut StrfenceMarkdownClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_markdown(b, max_bytes),
            map_markdown_clamp,
        )
    }
}

/// Validates `input` and clamps to a rendered Markdown prefix within `max_bytes`, reserving
/// `suffix_bytes` on truncation.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_markdown_clamp_for_suffix(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    suffix_bytes: usize,
    out_result: *mut StrfenceMarkdownClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_markdown_for_suffix(b, max_bytes, suffix_bytes),
            map_markdown_clamp,
        )
    }
}

/// Validates `input` and writes its rendered Markdown preview into `dst`.
///
/// # Safety
///
/// `dst` must be non-null and writable for `dst_len` bytes; `input` must be non-null and readable
/// for `input_len` bytes and disjoint from `dst`; `out_result` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_markdown_write_into(
    dst: *mut u8,
    dst_len: usize,
    input: *const u8,
    input_len: usize,
    out_result: *mut StrfenceMarkdownClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        strfence_markdown_write_into_for_suffix(
            dst, dst_len, input, input_len, 0, out_result, out_error,
        )
    }
}

/// Validates `input` and writes its rendered Markdown preview into `dst`, leaving
/// `suffix_bytes` free after it on truncation.
///
/// # Safety
///
/// `dst` must be non-null and writable for `dst_len` bytes; `input` must be non-null and readable
/// for `input_len` bytes and disjoint from `dst`; `out_result` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_markdown_write_into_for_suffix(
    dst: *mut u8,
    dst_len: usize,
    input: *const u8,
    input_len: usize,
    suffix_bytes: usize,
    out_result: *mut StrfenceMarkdownClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_write_into(
            RawWriteBuffers {
                dst,
                dst_len,
                input,
                input_len,
            },
            out_result,
            out_error,
            |dst, text| {
                let piece = clamp_str_markdown_for_suffix(text, dst.len(), suffix_bytes);
                assert!(piece.write_into(dst).is_some(), "a preview fits its budget");
                piece
            },
            map_markdown_clamp,
        )
    }
}

/// In-place Markdown chunker over a borrowed `input`.
pub struct StrfenceMarkdownChunker {
    /// The borrowed `input`, compared with every `dst` and never dereferenced.
    input: *const [u8],
    /// `None` after a failed init.
    chunks: Option<MarkdownChunks<'static>>,
}

// The core iterator decides this size, so a change there must not outgrow the storage that
// callers reserve with the header's constants.
const _: () = assert!(
    size_of::<StrfenceMarkdownChunker>() <= MARKDOWN_CHUNKER_STORAGE_SIZE
        && align_of::<StrfenceMarkdownChunker>() <= MARKDOWN_CHUNKER_STORAGE_ALIGN
);

/// Byte size of a `StrfenceMarkdownChunker` on this target.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_markdown_chunker_sizeof() -> usize {
    size_of::<StrfenceMarkdownChunker>()
}

/// Required alignment of a `StrfenceMarkdownChunker` on this target.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_markdown_chunker_alignof() -> usize {
    align_of::<StrfenceMarkdownChunker>()
}

/// Validates `input` upfront and initializes a Markdown chunker directly in caller-provided
/// storage (at least `STRFENCE_MARKDOWN_CHUNKER_SIZE` bytes, aligned to
/// `STRFENCE_MARKDOWN_CHUNKER_ALIGN`), performing no heap allocation. It needs no release.
///
/// # Safety
///
/// `storage` must be non-null, aligned, and writable for the full handle size; `input` must be
/// non-null and readable for `input_len` bytes and remain valid/immutable while the chunker is
/// used; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_markdown_chunker_init(
    storage: *mut StrfenceMarkdownChunker,
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    out_error: *mut StrfenceChunkError,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        if let Err(s) = check_in_place_storage(storage) {
            return s;
        }
        let handle = StrfenceMarkdownChunker {
            input: ptr::slice_from_raw_parts(input, input_len),
            chunks: None,
        };
        // SAFETY: `storage` is non-null and aligned; caller guarantees writable storage.
        unsafe { storage.write(handle) };
        let bytes = match unsafe { raw_slice(input, input_len) } {
            Ok(b) => b,
            Err(s) => return s,
        };
        let (status, detail) = match chunk_utf8_markdown(bytes, max_bytes) {
            Ok(chunks) => {
                // SAFETY: `storage` holds the handle written above.
                unsafe { (*storage).chunks = Some(chunks) };
                return StrfenceStatus::Ok;
            }
            Err(MarkdownChunkError::ZeroLimit) => return StrfenceStatus::ZeroLimit,
            Err(MarkdownChunkError::InvalidUtf8(utf8_err)) => (
                StrfenceStatus::InvalidUtf8,
                StrfenceChunkError {
                    utf8: map_utf8_error(utf8_err),
                    ..StrfenceChunkError::default()
                },
            ),
            Err(MarkdownChunkError::LimitTooSmall {
                offset,
                required,
                limit,
            }) => (
                StrfenceStatus::LimitTooSmall,
                StrfenceChunkError {
                    utf8: StrfenceUtf8Error::default(),
                    offset,
                    required,
                    limit,
                },
            ),
        };
        if !out_error.is_null() && out_error.is_aligned() {
            // SAFETY: Checked non-null and aligned.
            unsafe { out_error.write(detail) };
        }
        status
    })
}

/// Writes the next rendered chunk into `dst` and describes it in `out_chunk`.
///
/// A `dst` shorter than the chunk returns [`StrfenceStatus::BufferTooSmall`] with `out_chunk`
/// filled, and one that overlaps the borrowed `input` returns
/// [`StrfenceStatus::InvalidArgument`]. Neither writes to `dst` or advances. A chunker whose init
/// refused `input` or `max_bytes` also returns [`StrfenceStatus::InvalidArgument`].
///
/// # Safety
///
/// `chunker` must have been initialized by [`strfence_markdown_chunker_init`] and its underlying
/// `input` buffer must remain valid; `dst` must be non-null and writable for `dst_len` bytes;
/// `out_chunk` and `out_has_chunk` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_markdown_chunker_next(
    chunker: *mut StrfenceMarkdownChunker,
    dst: *mut u8,
    dst_len: usize,
    out_chunk: *mut StrfenceMarkdownChunk,
    out_has_chunk: *mut bool,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_chunk) {
            return s;
        }
        if let Err(s) = check_out_ptr(out_has_chunk) {
            return s;
        }
        if let Err(s) = check_in_place_storage(chunker) {
            return s;
        }
        if let Err(s) = check_range(dst, dst_len) {
            return s;
        }
        // SAFETY: Caller guarantees an initialized chunker; only its storage is borrowed here.
        let chunker = unsafe { &mut *chunker };
        // The handle advances only once the chunk is written.
        let Some(mut chunks) = chunker.chunks.clone() else {
            return StrfenceStatus::InvalidArgument;
        };
        if let Err(s) = check_not_lent(chunker.input, dst, dst_len) {
            return s;
        }
        let next = chunks.next();
        let detail = match &next {
            Some(chunk) => map_markdown_chunk(chunk),
            None => StrfenceMarkdownChunk {
                offset: chunker.input.len(),
                ..StrfenceMarkdownChunk::default()
            },
        };
        if let Err(s) = unsafe { write_out(out_chunk, detail) } {
            return s;
        }
        if let Err(s) = unsafe { write_out(out_has_chunk, next.is_some()) } {
            return s;
        }
        if let Some(chunk) = next {
            let dst = match unsafe { raw_slice_mut(dst, dst_len) } {
                Ok(d) => d,
                Err(s) => return s,
            };
            if chunk.write_into(dst).is_none() {
                return StrfenceStatus::BufferTooSmall;
            }
            chunker.chunks = Some(chunks);
        }
        StrfenceStatus::Ok
    })
}

// -------------------------------------------------------------------------- //
// UTF-16 Code-Unit Budgets                                                   //
// -------------------------------------------------------------------------- //

fn map_utf16_res(res: Utf16ClampResult<'_>) -> StrfenceUtf16ClampResult {
    StrfenceUtf16ClampResult {
        retained_len: res.text().len(),
        utf16_len: res.utf16_len(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        was_truncated: res.was_truncated(),
    }
}

/// Validates `input` and computes its exact UTF-16 code-unit length.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_utf16_len` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_utf16_len(
    input: *const u8,
    input_len: usize,
    out_utf16_len: *mut usize,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe { run_str_query(input, input_len, out_utf16_len, out_error, utf16_len) }
}

/// Validates `input` and clamps to at most `max_units` UTF-16 code units.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_utf16_clamp(
    input: *const u8,
    input_len: usize,
    max_units: usize,
    out_result: *mut StrfenceUtf16ClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_utf16(b, max_units),
            map_utf16_res,
        )
    }
}

/// Validates `input` and clamps to at most `max_units` UTF-16 code units, reserving `suffix_units` on truncation.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_utf16_clamp_for_suffix(
    input: *const u8,
    input_len: usize,
    max_units: usize,
    suffix_units: usize,
    out_result: *mut StrfenceUtf16ClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_utf16_for_suffix(b, max_units, suffix_units),
            map_utf16_res,
        )
    }
}

// -------------------------------------------------------------------------- //
// RFC 8259 JSON Escaping Budgets                                             //
// -------------------------------------------------------------------------- //

fn map_json_clamp(res: EscapedClampResult<'_>) -> StrfenceEscapedClampResult {
    StrfenceEscapedClampResult {
        retained_len: res.text().len(),
        escaped_len: res.escaped_len(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        was_truncated: res.was_truncated(),
    }
}

fn map_json_write(res: EscapedWriteResult) -> StrfenceEscapedWriteResult {
    StrfenceEscapedWriteResult {
        written_bytes: res.written_bytes(),
        raw_prefix_len: res.raw_prefix_len(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        was_truncated: res.was_truncated(),
    }
}

/// Validates `input` and computes its RFC 8259 JSON-escaped byte length.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_escaped_len` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_json_escaped_len(
    input: *const u8,
    input_len: usize,
    out_escaped_len: *mut usize,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_str_query(
            input,
            input_len,
            out_escaped_len,
            out_error,
            json_escaped_len,
        )
    }
}

/// Validates `input` and clamps to an RFC 8259 JSON-escaped byte budget.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_json_clamp(
    input: *const u8,
    input_len: usize,
    max_escaped_bytes: usize,
    out_result: *mut StrfenceEscapedClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_json_escaped(b, max_escaped_bytes),
            map_json_clamp,
        )
    }
}

/// Validates `input` and clamps to an RFC 8259 JSON-escaped byte budget with suffix reservation.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_json_clamp_for_suffix(
    input: *const u8,
    input_len: usize,
    max_escaped_bytes: usize,
    suffix_escaped_bytes: usize,
    out_result: *mut StrfenceEscapedClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_json_escaped_for_suffix(b, max_escaped_bytes, suffix_escaped_bytes),
            map_json_clamp,
        )
    }
}

/// Validates `input` and writes the longest fitting RFC 8259 JSON-escaped prefix into `dst`.
///
/// # Safety
///
/// `dst` must be non-null and writable for `dst_len` bytes; `input` must be non-null and readable
/// for `input_len` bytes and disjoint from `dst`; `out_result` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_json_write_into(
    dst: *mut u8,
    dst_len: usize,
    input: *const u8,
    input_len: usize,
    out_result: *mut StrfenceEscapedWriteResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_write_into(
            RawWriteBuffers {
                dst,
                dst_len,
                input,
                input_len,
            },
            out_result,
            out_error,
            write_json_escaped_into,
            map_json_write,
        )
    }
}

// -------------------------------------------------------------------------- //
// RFC 4180 CSV Field Budgets                                                 //
// -------------------------------------------------------------------------- //

fn map_csv_clamp(res: CsvClampResult<'_>) -> StrfenceCsvClampResult {
    StrfenceCsvClampResult {
        retained_len: res.text().len(),
        encoded_len: res.encoded_len(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        needs_quoting: res.needs_quoting(),
        was_truncated: res.was_truncated(),
    }
}

fn map_csv_write(res: CsvWriteResult) -> StrfenceCsvWriteResult {
    StrfenceCsvWriteResult {
        written_bytes: res.written_bytes(),
        raw_prefix_len: res.raw_prefix_len(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        quoted: res.quoted(),
        was_truncated: res.was_truncated(),
    }
}

/// Validates `input` and checks whether it requires RFC 4180 CSV quoting.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_needs_quoting` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_csv_needs_quoting(
    input: *const u8,
    input_len: usize,
    out_needs_quoting: *mut bool,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_str_query(
            input,
            input_len,
            out_needs_quoting,
            out_error,
            needs_csv_quoting,
        )
    }
}

/// Validates `input` and computes its RFC 4180 CSV field byte length.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_encoded_len` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_csv_field_len(
    input: *const u8,
    input_len: usize,
    out_encoded_len: *mut usize,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe { run_str_query(input, input_len, out_encoded_len, out_error, csv_field_len) }
}

/// Validates `input` and clamps to an RFC 4180 CSV field byte budget.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_csv_clamp(
    input: *const u8,
    input_len: usize,
    max_encoded_bytes: usize,
    out_result: *mut StrfenceCsvClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_csv_field(b, max_encoded_bytes),
            map_csv_clamp,
        )
    }
}

/// Validates `input` and clamps to an RFC 4180 CSV field byte budget with suffix reservation.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_csv_clamp_for_suffix(
    input: *const u8,
    input_len: usize,
    max_encoded_bytes: usize,
    suffix_bytes: usize,
    out_result: *mut StrfenceCsvClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_csv_field_for_suffix(b, max_encoded_bytes, suffix_bytes),
            map_csv_clamp,
        )
    }
}

/// Validates `input` and writes the longest fitting RFC 4180 CSV field into `dst`.
///
/// # Safety
///
/// `dst` must be non-null and writable for `dst_len` bytes; `input` must be non-null and readable
/// for `input_len` bytes and disjoint from `dst`; `out_result` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_csv_write_into(
    dst: *mut u8,
    dst_len: usize,
    input: *const u8,
    input_len: usize,
    out_result: *mut StrfenceCsvWriteResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_write_into(
            RawWriteBuffers {
                dst,
                dst_len,
                input,
                input_len,
            },
            out_result,
            out_error,
            write_csv_field_into,
            map_csv_write,
        )
    }
}

// -------------------------------------------------------------------------- //
// RFC 3986 URL Percent-Encoding Budgets                                      //
// -------------------------------------------------------------------------- //

fn map_url_clamp(res: UrlClampResult<'_>) -> StrfenceUrlClampResult {
    StrfenceUrlClampResult {
        retained_len: res.text().len(),
        encoded_len: res.encoded_len(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        was_truncated: res.was_truncated(),
    }
}

fn map_url_write(res: UrlWriteResult) -> StrfenceUrlWriteResult {
    StrfenceUrlWriteResult {
        written_bytes: res.written_bytes(),
        raw_prefix_len: res.raw_prefix_len(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        was_truncated: res.was_truncated(),
    }
}

/// Validates `input` and computes its RFC 3986 percent-encoded byte length.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_encoded_len` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_url_percent_encoded_len(
    input: *const u8,
    input_len: usize,
    out_encoded_len: *mut usize,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_str_query(
            input,
            input_len,
            out_encoded_len,
            out_error,
            percent_encoded_len,
        )
    }
}

/// Validates `input` and clamps to an RFC 3986 percent-encoded byte budget.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_url_clamp(
    input: *const u8,
    input_len: usize,
    max_encoded_bytes: usize,
    out_result: *mut StrfenceUrlClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_percent_encoded(b, max_encoded_bytes),
            map_url_clamp,
        )
    }
}

/// Validates `input` and clamps to an RFC 3986 percent-encoded byte budget with suffix reservation.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_url_clamp_for_suffix(
    input: *const u8,
    input_len: usize,
    max_encoded_bytes: usize,
    suffix_encoded_bytes: usize,
    out_result: *mut StrfenceUrlClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_percent_encoded_for_suffix(b, max_encoded_bytes, suffix_encoded_bytes),
            map_url_clamp,
        )
    }
}

/// Validates `input` and writes the longest fitting RFC 3986 percent-encoded prefix into `dst`.
///
/// # Safety
///
/// `dst` must be non-null and writable for `dst_len` bytes; `input` must be non-null and readable
/// for `input_len` bytes and disjoint from `dst`; `out_result` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_url_write_into(
    dst: *mut u8,
    dst_len: usize,
    input: *const u8,
    input_len: usize,
    out_result: *mut StrfenceUrlWriteResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_write_into(
            RawWriteBuffers {
                dst,
                dst_len,
                input,
                input_len,
            },
            out_result,
            out_error,
            write_percent_encoded_into,
            map_url_write,
        )
    }
}

// -------------------------------------------------------------------------- //
// XML/HTML Escaping Budgets                                                  //
// -------------------------------------------------------------------------- //

fn map_xml_clamp(res: XmlClampResult<'_>) -> StrfenceXmlClampResult {
    StrfenceXmlClampResult {
        retained_len: res.text().len(),
        escaped_len: res.escaped_len(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        was_truncated: res.was_truncated(),
    }
}

fn map_xml_write(res: XmlWriteResult) -> StrfenceXmlWriteResult {
    StrfenceXmlWriteResult {
        written_bytes: res.written_bytes(),
        raw_prefix_len: res.raw_prefix_len(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        was_truncated: res.was_truncated(),
    }
}

/// Validates `input` and computes its XML/HTML-escaped byte length.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_escaped_len` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_xml_escaped_len(
    input: *const u8,
    input_len: usize,
    out_escaped_len: *mut usize,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_str_query(
            input,
            input_len,
            out_escaped_len,
            out_error,
            xml_escaped_len,
        )
    }
}

/// Validates `input` and clamps to an XML/HTML-escaped byte budget.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_xml_clamp(
    input: *const u8,
    input_len: usize,
    max_escaped_bytes: usize,
    out_result: *mut StrfenceXmlClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_xml_escaped(b, max_escaped_bytes),
            map_xml_clamp,
        )
    }
}

/// Validates `input` and clamps to an XML/HTML-escaped byte budget with suffix reservation.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_xml_clamp_for_suffix(
    input: *const u8,
    input_len: usize,
    max_escaped_bytes: usize,
    suffix_escaped_bytes: usize,
    out_result: *mut StrfenceXmlClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_xml_escaped_for_suffix(b, max_escaped_bytes, suffix_escaped_bytes),
            map_xml_clamp,
        )
    }
}

/// Validates `input` and writes the longest fitting XML/HTML-escaped prefix into `dst`.
///
/// # Safety
///
/// `dst` must be non-null and writable for `dst_len` bytes; `input` must be non-null and readable
/// for `input_len` bytes and disjoint from `dst`; `out_result` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_xml_write_into(
    dst: *mut u8,
    dst_len: usize,
    input: *const u8,
    input_len: usize,
    out_result: *mut StrfenceXmlWriteResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_write_into(
            RawWriteBuffers {
                dst,
                dst_len,
                input,
                input_len,
            },
            out_result,
            out_error,
            write_xml_escaped_into,
            map_xml_write,
        )
    }
}

// -------------------------------------------------------------------------- //
// C-FFI NUL Handling                                                         //
// -------------------------------------------------------------------------- //

fn map_cstr_write(res: CStrWriteResult) -> StrfenceCStrWriteResult {
    StrfenceCStrWriteResult {
        written_bytes: res.written_bytes(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        nul_terminated: res.nul_terminated(),
        truncated_at_nul: res.truncated_at_nul(),
        was_truncated: res.was_truncated(),
        retained_prefix_bytes: res.retained_prefix_bytes(),
        suffix_applied: res.suffix_applied(),
    }
}

fn map_until_nul_plan(res: UntilNulPlan<'_>) -> StrfenceUntilNulPlan {
    StrfenceUntilNulPlan {
        retained_len: res.text().len(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        was_truncated: res.was_truncated(),
        stopped_at_nul: res.stopped_at_nul(),
    }
}

fn map_nul_plan(res: NulSanitizedPlan<'_>) -> StrfenceNulSanitizedPlan {
    StrfenceNulSanitizedPlan {
        retained_len: res.text().len(),
        sanitized_len: res.sanitized_len(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        had_nul: res.had_nul(),
        was_truncated: res.was_truncated(),
    }
}

fn map_nul_write(res: NulSanitizedWriteResult) -> StrfenceNulSanitizedWriteResult {
    StrfenceNulSanitizedWriteResult {
        written_bytes: res.written_bytes(),
        raw_prefix_len: res.raw_prefix_len(),
        original_len: res.original_len(),
        dropped_bytes: res.dropped_bytes(),
        had_nul: res.had_nul(),
        nul_terminated: res.nul_terminated(),
        was_truncated: res.was_truncated(),
    }
}

/// Validates `input` and borrows the longest NUL-free UTF-8 prefix within `max_bytes`.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_clamp_until_nul(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    out_result: *mut StrfenceClampResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_clamp_op(input, input_len, out_result, out_error, |b| {
            clamp_utf8_until_nul(b, max_bytes)
        })
    }
}

/// Validates `input` and plans the longest NUL-free UTF-8 prefix within `max_bytes`,
/// reporting whether an interior `\0` (`stopped_at_nul`) or the byte cap ended it.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_clamp_until_nul_plan(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    out_result: *mut StrfenceUntilNulPlan,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_until_nul_plan(b, max_bytes),
            map_until_nul_plan,
        )
    }
}

/// Validates `input` and plans a NUL-free UTF-8 prefix within `max_bytes`, reserving
/// `suffix_bytes` only when the byte cap (not an interior `\0`) truncated the prefix.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_clamp_until_nul_for_suffix(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    suffix_bytes: usize,
    out_result: *mut StrfenceUntilNulPlan,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_until_nul_for_suffix(b, max_bytes, suffix_bytes),
            map_until_nul_plan,
        )
    }
}

/// Trusted form of [`strfence_cstr_clamp_until_nul`]: the first `\0` within the first
/// `max_bytes` bytes, otherwise the scalar boundary at or before that cap, without validating
/// the buffer. Runs in O(min(max_bytes, input_len)).
///
/// `input` must be valid UTF-8 for a meaningful result. Never returns
/// [`StrfenceStatus::InvalidUtf8`], not even for a malformed byte past the `\0`; on malformed
/// input `retained_len` is an unspecified offset within `[0, min(max_bytes, input_len)]`.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_clamp_until_nul_trusted(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    out_result: *mut StrfenceClampResult,
) -> StrfenceStatus {
    unsafe {
        run_trusted_query(input, input_len, out_result, |bytes| {
            clamp_result_from_lens(trusted_nul_boundary(bytes, max_bytes), bytes.len())
        })
    }
}

/// Validates `input` and writes a NUL-free, scalar-clamped prefix plus `\0` into `dst`.
///
/// # Safety
///
/// `dst` must be non-null and writable for `dst_len` bytes; `input` must be non-null and readable
/// for `input_len` bytes and disjoint from `dst`; `out_result` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_write_prefix(
    dst: *mut u8,
    dst_len: usize,
    input: *const u8,
    input_len: usize,
    out_result: *mut StrfenceCStrWriteResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_write_into(
            RawWriteBuffers {
                dst,
                dst_len,
                input,
                input_len,
            },
            out_result,
            out_error,
            write_cstr_prefix,
            map_cstr_write,
        )
    }
}

/// Validates `input` and `suffix`, then writes a NUL-free, scalar-clamped prefix of `input`,
/// `suffix` when the payload cap truncated it, and a trailing `\0` into `dst`.
///
/// # Safety
///
/// `dst` must be non-null and writable for `dst_len` bytes; `input` must be non-null and
/// readable for `input_len` bytes and disjoint from `dst`; `suffix` must be non-null and
/// readable for `suffix_len` bytes and disjoint from `dst`; `out_result` must be non-null and
/// aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_write_prefix_for_suffix(
    dst: *mut u8,
    dst_len: usize,
    input: *const u8,
    input_len: usize,
    suffix: *const u8,
    suffix_len: usize,
    out_result: *mut StrfenceCStrWriteResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_write_into_suffixed(
            RawWriteBuffers {
                dst,
                dst_len,
                input,
                input_len,
            },
            Some((suffix, suffix_len)),
            out_result,
            out_error,
            |dst, text, suffix| write_cstr_prefix_for_suffix(dst, text, suffix.unwrap_or("")),
            map_cstr_write,
        )
    }
}

/// Validates `input` and plans a `\0`-to-U+FFFD sanitized prefix within `max_bytes`.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_clamp_nul_sanitized(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    out_result: *mut StrfenceNulSanitizedPlan,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_nul_sanitized(b, max_bytes),
            map_nul_plan,
        )
    }
}

/// Validates `input` and plans a `\0`-to-U+FFFD sanitized prefix with suffix reservation.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_result` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_clamp_nul_sanitized_for_suffix(
    input: *const u8,
    input_len: usize,
    max_bytes: usize,
    suffix_bytes: usize,
    out_result: *mut StrfenceNulSanitizedPlan,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_utf8_result(
            input,
            input_len,
            out_result,
            out_error,
            |b| clamp_utf8_nul_sanitized_for_suffix(b, max_bytes, suffix_bytes),
            map_nul_plan,
        )
    }
}

/// Validates `input` and writes `\0`-to-U+FFFD sanitized UTF-8 into `dst`, optionally NUL-terminating.
///
/// # Safety
///
/// `dst` must be non-null and writable for `dst_len` bytes; `input` must be non-null and readable
/// for `input_len` bytes and disjoint from `dst`; `out_result` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_write_nul_sanitized(
    dst: *mut u8,
    dst_len: usize,
    input: *const u8,
    input_len: usize,
    nul_terminate: bool,
    out_result: *mut StrfenceNulSanitizedWriteResult,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_write_into(
            RawWriteBuffers {
                dst,
                dst_len,
                input,
                input_len,
            },
            out_result,
            out_error,
            |d, s| write_nul_sanitized(d, s, nul_terminate),
            map_nul_write,
        )
    }
}

// -------------------------------------------------------------------------- //
// In-place Streaming Encoded Writers (zero heap allocation)                  //
// -------------------------------------------------------------------------- //

// A writer is dead after its `*_finish`: the caller may have freed `dst` and reused the storage.
// While the storage still holds the finished handle, every later call reports
// `StrfenceStatus::StreamFinished`; that is a diagnostic aid, not a license to call, since
// reused storage no longer holds it.

/// Validates `input` completely before handing it to an in-place writer, so a failed write
/// leaves the writer untouched. An `input` that overlaps the lent destination is rejected
/// before it is read.
///
/// # Safety
///
/// `inner` must point into storage initialized by a `*_writer_init*` function; `input` must be
/// readable for `input_len` bytes; `out_error` must be null or writable.
unsafe fn writer_write<W: fmt::Write>(
    inner: *mut WriterInner<W>,
    input: *const u8,
    input_len: usize,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        if let Err(s) = check_in_place_storage(inner) {
            return s;
        }
        if let Err(s) = check_range(input, input_len) {
            return s;
        }
        // SAFETY: Caller guarantees an initialized writer; only its storage is borrowed here.
        let inner = unsafe { &mut *inner };
        let Some(writer) = inner.writer.as_mut() else {
            return StrfenceStatus::StreamFinished;
        };
        if let Err(s) = check_not_lent(inner.raw_slice, input, input_len) {
            return s;
        }
        let bytes = match unsafe { raw_slice(input, input_len) } {
            Ok(b) => b,
            Err(s) => return s,
        };
        let text = match core::str::from_utf8(bytes) {
            Ok(t) => t,
            Err(err) => return unsafe { record_utf8_error(out_error, err) },
        };
        match writer.write_str(text) {
            Ok(()) => StrfenceStatus::Ok,
            Err(_) => StrfenceStatus::InternalError,
        }
    })
}

/// Stores `query` of an in-place writer in `out`, for the `*_writer_*` accessors.
///
/// # Safety
///
/// `inner` must point into storage initialized by a `*_writer_init*` function; `out` must be
/// null or writable.
unsafe fn writer_query<W, T>(
    inner: *const WriterInner<W>,
    out: *mut T,
    query: impl FnOnce(&W) -> T,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_in_place_storage(inner.cast_mut()) {
            return s;
        }
        if let Err(s) = check_out_ptr(out) {
            return s;
        }
        // SAFETY: Caller guarantees an initialized writer.
        let Some(writer) = (unsafe { &(*inner).writer }) else {
            return StrfenceStatus::StreamFinished;
        };
        match unsafe { write_out(out, query(writer)) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

/// Moves the core writer out of an in-place handle for `finish`, leaving the handle finished.
///
/// # Safety
///
/// `inner` must point into storage initialized by a `*_writer_init*` function.
unsafe fn writer_take<W>(inner: *mut WriterInner<W>) -> Result<W, StrfenceStatus> {
    check_in_place_storage(inner)?;
    // SAFETY: Caller guarantees an initialized writer.
    let writer = unsafe { &mut (*inner).writer };
    writer.take().ok_or(StrfenceStatus::StreamFinished)
}

macro_rules! encoded_writer {
    (
        $handle:ident, $core:ty,
        sizeof: $sizeof:ident, alignof: $alignof:ident, init: $init:ident,
        init_with_suffix: $init_with_suffix:ident,
        capacity: $capacity:ident, written: $written:ident, retained: $retained:ident,
        original: $original:ident, truncated: $truncated:ident, write: $write:ident, finish: $finish:ident,
        $what:literal
    ) => {
        #[doc = concat!("Byte size of an in-place `", stringify!($handle), "`.")]
        #[unsafe(no_mangle)]
        pub extern "C" fn $sizeof() -> usize {
            size_of::<$handle>()
        }

        #[doc = concat!("Required alignment of an in-place `", stringify!($handle), "`.")]
        #[unsafe(no_mangle)]
        pub extern "C" fn $alignof() -> usize {
            align_of::<$handle>()
        }

        #[doc = concat!("Initializes an in-place ", $what, " over `dst` (at most `dst_len` bytes) in caller-provided storage. Performs no heap allocation. `dst` must remain valid and unmodified until `", stringify!($finish), "`.")]
        ///
        /// # Safety
        ///
        /// `writer` must be non-null, aligned, and writable for the full handle size; `dst` must
        /// be non-null and uniquely writable for `dst_len` bytes, outliving the writer.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $init(writer: *mut $handle, dst: *mut u8, dst_len: usize) -> StrfenceStatus {
            ffi_guard(|| {
                if let Err(s) = check_storage_and_buffer(writer, dst, dst_len) {
                    return s;
                }
                let raw = ptr::slice_from_raw_parts_mut(dst, dst_len);
                // SAFETY: `dst` is unique for `dst_len` bytes and outlives the handle.
                let inner = unsafe { WriterInner::lend(raw, <$core>::new) };
                // SAFETY: `writer` checked above; the `'static` borrow moves into the handle.
                unsafe { writer.write($handle { inner }) };
                StrfenceStatus::Ok
            })
        }

        #[doc = concat!("Initializes an in-place ", $what, " like `", stringify!($init), "`, with an optional truncation `suffix` appended once encoded output overflows `dst_len`.")]
        ///
        /// The suffix is validated as strict UTF-8, copied verbatim (not encoded), and not
        /// reserved up front. A `suffix` that overlaps `dst` is rejected with
        /// `STRFENCE_STATUS_INVALID_ARGUMENT`.
        #[doc = concat!("It must stay alive and unmodified until `", stringify!($finish), "`. Performs no heap allocation.")]
        ///
        /// # Safety
        ///
        /// `writer` must be non-null, aligned, and writable for the full handle size; `dst` must
        /// be non-null and uniquely writable for `dst_len` bytes, outliving the writer; `suffix`
        /// must be non-null, readable for `suffix_len` bytes, disjoint from `dst`, and outlive
        /// the writer; `out_error` may be null.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $init_with_suffix(
            writer: *mut $handle,
            dst: *mut u8,
            dst_len: usize,
            suffix: *const u8,
            suffix_len: usize,
            out_error: *mut StrfenceUtf8Error,
        ) -> StrfenceStatus {
            ffi_guard(|| {
                if let Err(s) = unsafe { clear_optional(out_error) } {
                    return s;
                }
                if let Err(s) = check_storage_and_buffer(writer, dst, dst_len) {
                    return s;
                }
                let raw = ptr::slice_from_raw_parts_mut(dst, dst_len);
                // SAFETY: The caller keeps `suffix` alive and unmodified until finish.
                let suffix_static: &'static str =
                    match unsafe { validate_suffix(raw, suffix, suffix_len, out_error) } {
                        Ok(t) => t,
                        Err(s) => return s,
                    };
                // SAFETY: `dst` is unique for `dst_len` bytes, disjoint from `suffix`, and
                // outlives the handle.
                let inner =
                    unsafe { WriterInner::lend(raw, |buf| <$core>::with_suffix(buf, suffix_static)) };
                // SAFETY: `writer` checked above; the `'static` borrows move into the handle.
                unsafe { writer.write($handle { inner }) };
                StrfenceStatus::Ok
            })
        }

        /// Returns the total encoded byte capacity of `writer`.
        ///
        /// # Safety
        ///
        /// `writer` must point to an initialized writer; `out` must be non-null and aligned.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $capacity(writer: *const $handle, out: *mut usize) -> StrfenceStatus {
            // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
            unsafe { writer_query(ptr::addr_of!((*writer).inner), out, <$core>::capacity) }
        }

        /// Returns the encoded bytes written so far.
        ///
        /// # Safety
        ///
        /// `writer` must point to an initialized writer; `out` must be non-null and aligned.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $written(writer: *const $handle, out: *mut usize) -> StrfenceStatus {
            // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
            unsafe { writer_query(ptr::addr_of!((*writer).inner), out, <$core>::written_bytes) }
        }

        /// Returns the raw unencoded input bytes represented by the output written so far.
        ///
        /// # Safety
        ///
        /// `writer` must point to an initialized writer; `out` must be non-null and aligned.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $retained(writer: *const $handle, out: *mut usize) -> StrfenceStatus {
            // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
            unsafe { writer_query(ptr::addr_of!((*writer).inner), out, <$core>::retained_raw_bytes) }
        }

        /// Returns the total raw bytes passed to `writer`, including dropped bytes.
        ///
        /// # Safety
        ///
        /// `writer` must point to an initialized writer; `out` must be non-null and aligned.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $original(writer: *const $handle, out: *mut usize) -> StrfenceStatus {
            // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
            unsafe { writer_query(ptr::addr_of!((*writer).inner), out, <$core>::original_len) }
        }

        /// Returns whether encoded output has exceeded the writer capacity.
        ///
        /// # Safety
        ///
        /// `writer` must point to an initialized writer; `out` must be non-null and aligned.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $truncated(writer: *const $handle, out: *mut bool) -> StrfenceStatus {
            // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
            unsafe { writer_query(ptr::addr_of!((*writer).inner), out, <$core>::was_truncated) }
        }

        /// Validates `input` as UTF-8 completely, then encodes it into `writer` without splitting a
        /// scalar or escape sequence. An `input` that overlaps `dst` is rejected with
        /// `STRFENCE_STATUS_INVALID_ARGUMENT` before it is read, leaving `writer` unchanged.
        ///
        /// # Safety
        ///
        /// `writer` must point to an initialized writer; `input` must be non-null and readable
        /// for `input_len` bytes; `out_error` may be null.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $write(
            writer: *mut $handle,
            input: *const u8,
            input_len: usize,
            out_error: *mut StrfenceUtf8Error,
        ) -> StrfenceStatus {
            // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
            unsafe { writer_write(ptr::addr_of_mut!((*writer).inner), input, input_len, out_error) }
        }

        /// Finalizes `writer`, appending the truncation suffix when capacity truncated the
        /// input, and writes the summary to `out_result` (`written_bytes` includes an applied
        /// suffix; the raw counts do not). `dst` is no longer borrowed and the storage may be
        /// reused afterwards; until it is, later calls on `writer` return
        /// `STRFENCE_STATUS_STREAM_FINISHED`.
        ///
        /// # Safety
        ///
        /// `writer` must point to an initialized writer that is not used again before a new
        #[doc = concat!("`", stringify!($init), "`; `out_result` must be non-null and aligned.")]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $finish(
            writer: *mut $handle,
            out_result: *mut StrfenceEncodedWriteResult,
        ) -> StrfenceStatus {
            ffi_guard(|| {
                if let Err(s) = check_out_ptr(out_result) { return s; }
                // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
                let core = match unsafe { writer_take(ptr::addr_of_mut!((*writer).inner)) } {
                    Ok(w) => w,
                    Err(s) => return s,
                };
                let res = core.finish();
                let mapped = StrfenceEncodedWriteResult {
                    written_bytes: res.written_bytes(),
                    retained_raw_bytes: res.retained_raw_bytes(),
                    original_len: res.original_len(),
                    dropped_bytes: res.dropped_bytes(),
                    was_truncated: res.was_truncated(),
                    suffix_applied: res.suffix_applied(),
                };
                match unsafe { write_out(out_result, mapped) } { Ok(()) => StrfenceStatus::Ok, Err(s) => s }
            })
        }
    };
}

encoded_writer!(
    StrfenceJsonWriter, BoundedJsonWriter<'static, 'static>,
    sizeof: strfence_json_writer_sizeof, alignof: strfence_json_writer_alignof, init: strfence_json_writer_init,
    init_with_suffix: strfence_json_writer_init_with_suffix,
    capacity: strfence_json_writer_capacity, written: strfence_json_writer_written_bytes,
    retained: strfence_json_writer_retained_raw_bytes, original: strfence_json_writer_original_len,
    truncated: strfence_json_writer_was_truncated, write: strfence_json_writer_write, finish: strfence_json_writer_finish,
    "RFC 8259 JSON-escaping writer"
);
encoded_writer!(
    StrfenceUrlWriter, BoundedUrlWriter<'static, 'static>,
    sizeof: strfence_url_writer_sizeof, alignof: strfence_url_writer_alignof, init: strfence_url_writer_init,
    init_with_suffix: strfence_url_writer_init_with_suffix,
    capacity: strfence_url_writer_capacity, written: strfence_url_writer_written_bytes,
    retained: strfence_url_writer_retained_raw_bytes, original: strfence_url_writer_original_len,
    truncated: strfence_url_writer_was_truncated, write: strfence_url_writer_write, finish: strfence_url_writer_finish,
    "RFC 3986 percent-encoding writer"
);
encoded_writer!(
    StrfenceXmlWriter, BoundedXmlWriter<'static, 'static>,
    sizeof: strfence_xml_writer_sizeof, alignof: strfence_xml_writer_alignof, init: strfence_xml_writer_init,
    init_with_suffix: strfence_xml_writer_init_with_suffix,
    capacity: strfence_xml_writer_capacity, written: strfence_xml_writer_written_bytes,
    retained: strfence_xml_writer_retained_raw_bytes, original: strfence_xml_writer_original_len,
    truncated: strfence_xml_writer_was_truncated, write: strfence_xml_writer_write, finish: strfence_xml_writer_finish,
    "XML/HTML-escaping writer"
);

/// Byte size of an in-place `StrfenceCStrWriter`.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_cstr_writer_sizeof() -> usize {
    size_of::<StrfenceCStrWriter>()
}

/// Required alignment of an in-place `StrfenceCStrWriter`.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_cstr_writer_alignof() -> usize {
    align_of::<StrfenceCStrWriter>()
}

/// Initializes an in-place NUL-terminated C-FFI writer over `dst` in caller-provided storage,
/// reserving one trailing `\0` byte whenever `dst_len > 0`. `nul_sanitized` selects U+FFFD
/// replacement of interior `\0` instead of stopping before it. Performs no heap allocation.
///
/// # Safety
///
/// `writer` must be non-null, aligned, and writable for the full handle size; `dst` must be
/// non-null and uniquely writable for `dst_len` bytes, outliving the writer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_writer_init(
    writer: *mut StrfenceCStrWriter,
    dst: *mut u8,
    dst_len: usize,
    nul_sanitized: bool,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_storage_and_buffer(writer, dst, dst_len) {
            return s;
        }
        let raw = ptr::slice_from_raw_parts_mut(dst, dst_len);
        let new = if nul_sanitized {
            BoundedCStrWriter::nul_sanitized
        } else {
            BoundedCStrWriter::until_nul
        };
        // SAFETY: `dst` is unique for `dst_len` bytes and outlives the handle.
        let inner = unsafe { WriterInner::lend(raw, new) };
        // SAFETY: `writer` checked above; the `'static` borrow moves into the handle.
        unsafe { writer.write(StrfenceCStrWriter { inner }) };
        StrfenceStatus::Ok
    })
}

/// Initializes an in-place NUL-terminated C-FFI writer like `strfence_cstr_writer_init`, with
/// an optional truncation `suffix` appended before the `\0` once payload capacity truncates
/// the formatted input. The suffix is validated as strict UTF-8 without `\0` and must stay
/// alive and unmodified until `strfence_cstr_writer_finish`. Performs no heap allocation.
///
/// # Safety
///
/// `writer` must be non-null, aligned, and writable for the full handle size; `dst` must be
/// non-null and uniquely writable for `dst_len` bytes, outliving the writer; `suffix` must be
/// non-null, readable for `suffix_len` bytes, disjoint from `dst`, and outlive the writer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_writer_init_with_suffix(
    writer: *mut StrfenceCStrWriter,
    dst: *mut u8,
    dst_len: usize,
    nul_sanitized: bool,
    suffix: *const u8,
    suffix_len: usize,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        if let Err(s) = check_storage_and_buffer(writer, dst, dst_len) {
            return s;
        }
        let raw = ptr::slice_from_raw_parts_mut(dst, dst_len);
        // SAFETY: The caller keeps `suffix` alive and unmodified until finish.
        let suffix_static: &'static str =
            match unsafe { validate_cstr_suffix(raw, suffix, suffix_len, out_error) } {
                Ok(t) => t,
                Err(s) => return s,
            };
        let new = if nul_sanitized {
            BoundedCStrWriter::nul_sanitized_with_suffix
        } else {
            BoundedCStrWriter::until_nul_with_suffix
        };
        // SAFETY: `dst` is unique for `dst_len` bytes, disjoint from `suffix`, and outlives the
        // handle.
        let inner = unsafe { WriterInner::lend(raw, |buf| new(buf, suffix_static)) };
        // SAFETY: `writer` checked above; the `'static` borrows move into the handle.
        unsafe { writer.write(StrfenceCStrWriter { inner }) };
        StrfenceStatus::Ok
    })
}

/// Returns the total byte capacity of `writer`, including the reserved trailing `\0`.
///
/// # Safety
///
/// `writer` must point to an initialized writer; `out` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_writer_capacity(
    writer: *const StrfenceCStrWriter,
    out: *mut usize,
) -> StrfenceStatus {
    // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
    unsafe {
        writer_query(
            ptr::addr_of!((*writer).inner),
            out,
            BoundedCStrWriter::capacity,
        )
    }
}

/// Returns the payload bytes written so far, excluding the trailing `\0`.
///
/// # Safety
///
/// `writer` must point to an initialized writer; `out` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_writer_written_bytes(
    writer: *const StrfenceCStrWriter,
    out: *mut usize,
) -> StrfenceStatus {
    // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
    unsafe {
        writer_query(
            ptr::addr_of!((*writer).inner),
            out,
            BoundedCStrWriter::written_bytes,
        )
    }
}

/// Returns the raw input bytes represented by the payload written so far.
///
/// # Safety
///
/// `writer` must point to an initialized writer; `out` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_writer_retained_raw_bytes(
    writer: *const StrfenceCStrWriter,
    out: *mut usize,
) -> StrfenceStatus {
    // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
    unsafe {
        writer_query(
            ptr::addr_of!((*writer).inner),
            out,
            BoundedCStrWriter::retained_raw_bytes,
        )
    }
}

/// Returns the total raw bytes passed to `writer`, including dropped bytes.
///
/// # Safety
///
/// `writer` must point to an initialized writer; `out` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_writer_original_len(
    writer: *const StrfenceCStrWriter,
    out: *mut usize,
) -> StrfenceStatus {
    // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
    unsafe {
        writer_query(
            ptr::addr_of!((*writer).inner),
            out,
            BoundedCStrWriter::original_len,
        )
    }
}

/// Returns whether payload capacity or an interior `\0` has truncated `writer`.
///
/// # Safety
///
/// `writer` must point to an initialized writer; `out` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_writer_was_truncated(
    writer: *const StrfenceCStrWriter,
    out: *mut bool,
) -> StrfenceStatus {
    // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
    unsafe {
        writer_query(
            ptr::addr_of!((*writer).inner),
            out,
            BoundedCStrWriter::was_truncated,
        )
    }
}

/// Returns the payload capacity (`dst_len - 1`) of `writer`. A truncation suffix configured
/// through `strfence_cstr_writer_init_with_suffix` is carved out of this capacity only once
/// output overflows, so it is not subtracted here.
///
/// # Safety
///
/// `writer` must point to an initialized writer; `out` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_writer_payload_capacity(
    writer: *const StrfenceCStrWriter,
    out: *mut usize,
) -> StrfenceStatus {
    // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
    unsafe {
        writer_query(
            ptr::addr_of!((*writer).inner),
            out,
            BoundedCStrWriter::payload_capacity,
        )
    }
}

/// Returns whether an interior `\0` has stopped `writer`, or (`nul_sanitized`) whether the
/// output retained so far holds a U+FFFD that replaced one. Under `nul_sanitized` this returns to
/// `false` when reserving the truncation suffix drops the only replacement.
///
/// # Safety
///
/// `writer` must point to an initialized writer; `out` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_writer_had_nul(
    writer: *const StrfenceCStrWriter,
    out: *mut bool,
) -> StrfenceStatus {
    // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
    unsafe {
        writer_query(
            ptr::addr_of!((*writer).inner),
            out,
            BoundedCStrWriter::had_nul,
        )
    }
}

/// Validates `input` as UTF-8 completely, then writes it into the C-FFI `writer`. An `input`
/// that overlaps `dst` is rejected with `STRFENCE_STATUS_INVALID_ARGUMENT` before it is read,
/// leaving `writer` unchanged.
///
/// # Safety
///
/// `writer` must point to an initialized writer; `input` must be non-null and readable for
/// `input_len` bytes; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_writer_write(
    writer: *mut StrfenceCStrWriter,
    input: *const u8,
    input_len: usize,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
    unsafe {
        writer_write(
            ptr::addr_of_mut!((*writer).inner),
            input,
            input_len,
            out_error,
        )
    }
}

/// Finalizes `writer`, appending the truncation suffix when payload capacity truncated the
/// formatted input, writing the trailing `\0` when `dst_len > 0`, and reporting the summary
/// (`written_bytes` includes an applied suffix; the raw counts do not). `dst` is no longer
/// borrowed and the storage may be reused afterwards; until it is, later calls on `writer` return
/// `STRFENCE_STATUS_STREAM_FINISHED`.
///
/// # Safety
///
/// `writer` must point to an initialized writer that is not used again before a new
/// `strfence_cstr_writer_init`; `out_result` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_cstr_writer_finish(
    writer: *mut StrfenceCStrWriter,
    out_result: *mut StrfenceBoundedCStrResult,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_result) {
            return s;
        }
        // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
        let core = match unsafe { writer_take(ptr::addr_of_mut!((*writer).inner)) } {
            Ok(w) => w,
            Err(s) => return s,
        };
        let res = core.finish();
        let mapped = StrfenceBoundedCStrResult {
            written_bytes: res.written_bytes(),
            retained_raw_bytes: res.retained_raw_bytes(),
            original_len: res.original_len(),
            dropped_bytes: res.dropped_bytes(),
            was_truncated: res.was_truncated(),
            nul_terminated: res.nul_terminated(),
            had_nul: res.had_nul(),
            suffix_applied: res.suffix_applied(),
        };
        match unsafe { write_out(out_result, mapped) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

/// Byte size of an in-place `StrfenceBoundedWriter`.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_bounded_writer_sizeof() -> usize {
    size_of::<StrfenceBoundedWriter>()
}

/// Required alignment of an in-place `StrfenceBoundedWriter`.
#[unsafe(no_mangle)]
pub extern "C" fn strfence_bounded_writer_alignof() -> usize {
    align_of::<StrfenceBoundedWriter>()
}

/// Initializes an in-place bounded UTF-8 writer over `dst` in caller-provided storage with an
/// optional truncation `suffix` (appended only when output overflows `dst_len`). Performs no
/// heap allocation. `dst` and `suffix` must remain valid and unmodified until
/// `strfence_bounded_writer_finish`, and must not overlap
/// (`STRFENCE_STATUS_INVALID_ARGUMENT`).
///
/// # Safety
///
/// `writer` must be non-null, aligned, and writable for the full handle size; `dst` must be
/// non-null and uniquely writable for `dst_len` bytes, outliving the writer; `suffix` must be
/// non-null, readable for `suffix_len` bytes, disjoint from `dst`, and outlive the writer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_bounded_writer_init(
    writer: *mut StrfenceBoundedWriter,
    dst: *mut u8,
    dst_len: usize,
    suffix: *const u8,
    suffix_len: usize,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = unsafe { clear_optional(out_error) } {
            return s;
        }
        if let Err(s) = check_storage_and_buffer(writer, dst, dst_len) {
            return s;
        }
        let raw = ptr::slice_from_raw_parts_mut(dst, dst_len);
        // SAFETY: The caller keeps `suffix` alive and unmodified until finish.
        let suffix_static: &'static str =
            match unsafe { validate_suffix(raw, suffix, suffix_len, out_error) } {
                Ok(t) => t,
                Err(s) => return s,
            };
        // SAFETY: `dst` is unique for `dst_len` bytes, disjoint from `suffix`, and outlives the
        // handle.
        let inner =
            unsafe { WriterInner::lend(raw, |buf| BoundedWriter::with_suffix(buf, suffix_static)) };
        // SAFETY: `writer` checked above; the `'static` borrows move into the handle.
        unsafe { writer.write(StrfenceBoundedWriter { inner }) };
        StrfenceStatus::Ok
    })
}

/// Returns the total byte capacity of `writer`: the `dst_len` passed to
/// `strfence_bounded_writer_init`. The truncation suffix is not reserved up front; it is
/// carved out of this capacity only once output overflows, so there is no separate payload
/// capacity to report.
///
/// # Safety
///
/// `writer` must point to an initialized writer; `out` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_bounded_writer_capacity(
    writer: *const StrfenceBoundedWriter,
    out: *mut usize,
) -> StrfenceStatus {
    // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
    unsafe { writer_query(ptr::addr_of!((*writer).inner), out, BoundedWriter::capacity) }
}

/// Validates `input` as UTF-8 completely, then writes it into the bounded `writer`. An `input`
/// that overlaps `dst` is rejected with `STRFENCE_STATUS_INVALID_ARGUMENT` before it is read,
/// leaving `writer` unchanged.
///
/// # Safety
///
/// `writer` must point to an initialized writer; `input` must be non-null and readable for
/// `input_len` bytes; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_bounded_writer_write(
    writer: *mut StrfenceBoundedWriter,
    input: *const u8,
    input_len: usize,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
    unsafe {
        writer_write(
            ptr::addr_of_mut!((*writer).inner),
            input,
            input_len,
            out_error,
        )
    }
}

/// Returns the total raw bytes passed to `writer`, including dropped bytes.
///
/// # Safety
///
/// `writer` must point to an initialized writer; `out` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_bounded_writer_original_len(
    writer: *const StrfenceBoundedWriter,
    out: *mut usize,
) -> StrfenceStatus {
    // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
    unsafe {
        writer_query(
            ptr::addr_of!((*writer).inner),
            out,
            BoundedWriter::original_len,
        )
    }
}

/// Returns whether formatted output has exceeded the writer capacity.
///
/// # Safety
///
/// `writer` must point to an initialized writer; `out` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_bounded_writer_was_truncated(
    writer: *const StrfenceBoundedWriter,
    out: *mut bool,
) -> StrfenceStatus {
    // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
    unsafe {
        writer_query(
            ptr::addr_of!((*writer).inner),
            out,
            BoundedWriter::was_truncated,
        )
    }
}

/// Finalizes `writer`, appending the suffix when applicable, and reports the summary. `dst` is no
/// longer borrowed and the storage may be reused afterwards; until it is, later calls on `writer`
/// return `STRFENCE_STATUS_STREAM_FINISHED`.
///
/// # Safety
///
/// `writer` must point to an initialized writer that is not used again before a new
/// `strfence_bounded_writer_init`; `out_result` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_bounded_writer_finish(
    writer: *mut StrfenceBoundedWriter,
    out_result: *mut StrfenceBoundedWriteResult,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_result) {
            return s;
        }
        // SAFETY: `writer` is checked inside; `inner` is the single field of the handle.
        let core = match unsafe { writer_take(ptr::addr_of_mut!((*writer).inner)) } {
            Ok(w) => w,
            Err(s) => return s,
        };
        let res = core.finish();
        let mapped = StrfenceBoundedWriteResult {
            written_bytes: res.written_bytes(),
            retained_prefix_bytes: res.retained_prefix_bytes(),
            original_len: res.original_len(),
            dropped_bytes: res.dropped_bytes(),
            was_truncated: res.was_truncated(),
            suffix_applied: res.suffix_applied(),
        };
        match unsafe { write_out(out_result, mapped) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

// -------------------------------------------------------------------------- //
// Display Hygiene                                                            //
// -------------------------------------------------------------------------- //

fn map_hygiene_char(found: Option<(usize, char)>) -> StrfenceHygieneMatch {
    match found {
        Some((byte_offset, ch)) => StrfenceHygieneMatch {
            found: true,
            byte_offset,
            codepoint: u32::from(ch),
        },
        None => StrfenceHygieneMatch::default(),
    }
}

/// Validates `input` and checks for any Unicode bidirectional control character.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_found` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_hygiene_contains_bidi_control(
    input: *const u8,
    input_len: usize,
    out_found: *mut bool,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_str_query(
            input,
            input_len,
            out_found,
            out_error,
            contains_bidi_control,
        )
    }
}

/// Validates `input` and returns the first Unicode bidirectional control character if present.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_match` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_hygiene_first_bidi_control(
    input: *const u8,
    input_len: usize,
    out_match: *mut StrfenceHygieneMatch,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_str_query(input, input_len, out_match, out_error, |s| {
            map_hygiene_char(first_bidi_control(s))
        })
    }
}

/// Validates `input` and checks for unsafe display control characters.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_found` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_hygiene_contains_unsafe_display_control(
    input: *const u8,
    input_len: usize,
    out_found: *mut bool,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_str_query(
            input,
            input_len,
            out_found,
            out_error,
            contains_unsafe_display_control,
        )
    }
}

/// Validates `input` and returns the first unsafe display control character if present.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_match` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_hygiene_first_unsafe_display_control(
    input: *const u8,
    input_len: usize,
    out_match: *mut StrfenceHygieneMatch,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_str_query(input, input_len, out_match, out_error, |s| {
            map_hygiene_char(first_unsafe_display_control(s))
        })
    }
}

/// Validates `input` and checks for `U+2028`/`U+2029` line/paragraph separators.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_found` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_hygiene_contains_line_separator_control(
    input: *const u8,
    input_len: usize,
    out_found: *mut bool,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_str_query(
            input,
            input_len,
            out_found,
            out_error,
            contains_line_separator_control,
        )
    }
}

/// Validates `input` and returns the first `U+2028`/`U+2029` separator if present.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_match` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_hygiene_first_line_separator_control(
    input: *const u8,
    input_len: usize,
    out_match: *mut StrfenceHygieneMatch,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_str_query(input, input_len, out_match, out_error, |s| {
            map_hygiene_char(first_line_separator_control(s))
        })
    }
}

/// Validates `input` and checks for bare carriage returns (`\r` not followed by `\n`).
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_found` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_hygiene_contains_bare_cr(
    input: *const u8,
    input_len: usize,
    out_found: *mut bool,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe { run_str_query(input, input_len, out_found, out_error, contains_bare_cr) }
}

/// Validates `input` and returns the byte offset of the first bare carriage return if present.
///
/// # Safety
///
/// `input` must be non-null and readable for `input_len` bytes; `out_match` must be
/// non-null and aligned; `out_error` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_hygiene_first_bare_cr(
    input: *const u8,
    input_len: usize,
    out_match: *mut StrfenceHygieneMatch,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        run_str_query(
            input,
            input_len,
            out_match,
            out_error,
            |s| match first_bare_cr(s) {
                Some(byte_offset) => StrfenceHygieneMatch {
                    found: true,
                    byte_offset,
                    codepoint: u32::from('\r'),
                },
                None => StrfenceHygieneMatch::default(),
            },
        )
    }
}

/// Converts a code point received from C into a Unicode scalar value. Rust `char` is exactly
/// the set of scalar values, so only surrogates (`0xD800..=0xDFFF`) and values above
/// `U+10FFFF` are rejected; such inputs are never classified as "not a control".
fn scalar(codepoint: u32) -> Result<char, StrfenceStatus> {
    core::char::from_u32(codepoint).ok_or(StrfenceStatus::InvalidArgument)
}

/// Classifies one code point with `predicate` and writes the result to `out`.
///
/// # Safety
///
/// `out` must be non-null and aligned; the caller guarantees valid writable storage.
unsafe fn run_scalar_query(
    codepoint: u32,
    out: *mut bool,
    predicate: fn(char) -> bool,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out) {
            return s;
        }
        let ch = match scalar(codepoint) {
            Ok(ch) => ch,
            Err(s) => return s,
        };
        // SAFETY: `out` checked above; caller guarantees valid writable storage.
        match unsafe { write_out(out, predicate(ch)) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

/// Copies up to `cap` entries of `table` to `out` as code points and writes the full table
/// length to `out_len`. `out` is only dereferenced when `cap > 0`.
///
/// # Safety
///
/// `out` must be writable for `cap` code points when `cap > 0`; `out_len` must be non-null,
/// aligned, and writable.
unsafe fn run_scalar_table_query(
    table: &[char],
    out: *mut u32,
    cap: usize,
    out_len: *mut usize,
) -> StrfenceStatus {
    ffi_guard(|| {
        if let Err(s) = check_out_ptr(out_len) {
            return s;
        }
        if cap > 0 {
            if out.is_null() {
                return StrfenceStatus::NullPointer;
            }
            if !out.is_aligned() {
                return StrfenceStatus::InvalidArgument;
            }
            // `cap` only limits the copy: at most `table.len()` entries are ever written, so
            // the destination range cannot overflow.
            for (index, ch) in table.iter().enumerate().take(cap) {
                // SAFETY: `out` is non-null and aligned for `cap` code points and `index < cap`.
                unsafe { out.add(index).write(u32::from(*ch)) };
            }
        }
        // SAFETY: `out_len` checked above; caller guarantees valid writable storage.
        match unsafe { write_out(out_len, table.len()) } {
            Ok(()) => StrfenceStatus::Ok,
            Err(s) => s,
        }
    })
}

/// Classifies one code point without encoding it: writes `true` to `out` when `codepoint` is
/// one of the 12 Unicode bidirectional controls (`strfence::hygiene::is_bidi_control`).
/// Returns `STRFENCE_STATUS_INVALID_ARGUMENT` for a code point that is not a Unicode scalar
/// value (`0xD800..=0xDFFF` or above `0x10FFFF`) instead of reporting `false`.
///
/// # Safety
///
/// `out` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_hygiene_is_bidi_control(
    codepoint: u32,
    out: *mut bool,
) -> StrfenceStatus {
    unsafe { run_scalar_query(codepoint, out, is_bidi_control) }
}

/// Classifies one code point without encoding it: writes `true` to `out` when `codepoint` is
/// an unsafe display control (`strfence::hygiene::is_unsafe_display_control`: C0 controls
/// other than `\t`, `\n`, and `\r`, ASCII DEL (`\x7f`), C1 controls (`U+0080..=U+009F`), or
/// any bidirectional control). Returns `STRFENCE_STATUS_INVALID_ARGUMENT` for a non-scalar
/// code point instead of `false`.
///
/// # Safety
///
/// `out` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_hygiene_is_unsafe_display_control(
    codepoint: u32,
    out: *mut bool,
) -> StrfenceStatus {
    unsafe { run_scalar_query(codepoint, out, is_unsafe_display_control) }
}

/// Classifies one code point without encoding it: writes `true` to `out` when `codepoint` is
/// `U+2028` or `U+2029` (`strfence::hygiene::is_line_separator_control`). Returns
/// `STRFENCE_STATUS_INVALID_ARGUMENT` for a non-scalar code point instead of `false`.
///
/// # Safety
///
/// `out` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_hygiene_is_line_separator_control(
    codepoint: u32,
    out: *mut bool,
) -> StrfenceStatus {
    unsafe { run_scalar_query(codepoint, out, is_line_separator_control) }
}

/// Writes the code points of `strfence::hygiene::BIDI_CONTROLS` (12 entries) to `out`, at
/// most `cap` of them, and the full table length to `out_len`. `out` may be null only when
/// `cap == 0`, which turns the call into a length query. Performs no heap allocation.
///
/// # Safety
///
/// `out` must be non-null, aligned, and writable for `cap` code points when `cap > 0`;
/// `out_len` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_hygiene_bidi_controls(
    out: *mut u32,
    cap: usize,
    out_len: *mut usize,
) -> StrfenceStatus {
    unsafe { run_scalar_table_query(&BIDI_CONTROLS, out, cap, out_len) }
}

/// Writes the code points of `strfence::hygiene::LINE_SEPARATOR_CONTROLS` (`U+2028`,
/// `U+2029`) to `out`, at most `cap` of them, and the full table length to `out_len`. `out`
/// may be null only when `cap == 0`, which turns the call into a length query. Performs no
/// heap allocation.
///
/// # Safety
///
/// `out` must be non-null, aligned, and writable for `cap` code points when `cap > 0`;
/// `out_len` must be non-null and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfence_hygiene_line_separator_controls(
    out: *mut u32,
    cap: usize,
    out_len: *mut usize,
) -> StrfenceStatus {
    unsafe { run_scalar_table_query(&LINE_SEPARATOR_CONTROLS, out, cap, out_len) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffi_guard_catches_unexpected_panic_without_unwinding() {
        let status = ffi_guard(|| panic!("synthetic boundary panic"));
        assert_eq!(status, StrfenceStatus::InternalError);
    }

    #[test]
    fn in_place_storage_constants_bound_every_layout_on_this_target() {
        // The header's STRFENCE_*_SIZE / STRFENCE_*_ALIGN macros are upper bounds on the real
        // layouts that must hold on every target; this pins them against those compiled here.
        // `StrfenceMarkdownChunker` is already checked at compile time, next to its definition.
        assert!(size_of::<StrfenceUtf8Validator>() <= UTF8_VALIDATOR_STORAGE_SIZE);
        assert!(align_of::<StrfenceUtf8Validator>() <= UTF8_VALIDATOR_STORAGE_ALIGN);
        assert!(size_of::<StrfenceStreamClamper>() <= STREAM_CLAMPER_STORAGE_SIZE);
        assert!(align_of::<StrfenceStreamClamper>() <= STREAM_CLAMPER_STORAGE_ALIGN);
        assert!(size_of::<StrfenceStreamChunker>() <= STREAM_CHUNKER_STORAGE_SIZE);
        assert!(align_of::<StrfenceStreamChunker>() <= STREAM_CHUNKER_STORAGE_ALIGN);
        for handle_size in [
            size_of::<StrfenceJsonWriter>(),
            size_of::<StrfenceUrlWriter>(),
            size_of::<StrfenceXmlWriter>(),
            size_of::<StrfenceCStrWriter>(),
            size_of::<StrfenceBoundedWriter>(),
        ] {
            assert!(handle_size <= WRITER_STORAGE_SIZE);
        }
        for handle_align in [
            align_of::<StrfenceJsonWriter>(),
            align_of::<StrfenceUrlWriter>(),
            align_of::<StrfenceXmlWriter>(),
            align_of::<StrfenceCStrWriter>(),
            align_of::<StrfenceBoundedWriter>(),
        ] {
            assert!(handle_align <= WRITER_STORAGE_ALIGN);
        }
    }

    #[test]
    fn in_place_validator_lifecycle_never_allocates_handles() {
        // 8-byte-aligned caller storage, exactly as `STRFENCE_UTF8_VALIDATOR_STORAGE` provides.
        let mut storage = [0_u64; UTF8_VALIDATOR_STORAGE_SIZE / 8];
        let ptr = storage.as_mut_ptr().cast::<StrfenceUtf8Validator>();
        assert!(size_of_val(&storage) >= size_of::<StrfenceUtf8Validator>());
        // Misaligned storage is rejected before anything is written.
        assert_eq!(
            unsafe { strfence_utf8_validator_init(ptr.byte_add(1)) },
            StrfenceStatus::InvalidArgument
        );
        assert_eq!(
            unsafe { strfence_utf8_validator_init(core::ptr::null_mut()) },
            StrfenceStatus::NullPointer
        );
        assert_eq!(
            unsafe { strfence_utf8_validator_init(ptr) },
            StrfenceStatus::Ok
        );
        let mut total = 0;
        assert_eq!(
            unsafe { strfence_utf8_validator_push(ptr, b"ok".as_ptr(), 2, core::ptr::null_mut()) },
            StrfenceStatus::Ok
        );
        assert_eq!(
            unsafe { strfence_utf8_validator_finish(ptr, &mut total, core::ptr::null_mut()) },
            StrfenceStatus::Ok
        );
        assert_eq!(total, 2);
        unsafe { strfence_utf8_validator_deinit(ptr) };
        unsafe { strfence_utf8_validator_deinit(core::ptr::null_mut()) };
    }

    #[test]
    fn disjoint_and_overflow_checks_reject_bad_ranges() {
        let mut buf = [0_u8; 8];
        let base = buf.as_mut_ptr();
        assert_eq!(check_disjoint(base, 4, unsafe { base.add(4) }, 4), Ok(()));
        assert_eq!(
            check_disjoint(base, 5, unsafe { base.add(4) }, 4),
            Err(StrfenceStatus::InvalidArgument)
        );
        assert_eq!(check_disjoint(base, 0, base, 8), Ok(()));
        // An empty range overlaps nothing, even strictly inside the other one.
        let inside = base.wrapping_add(3);
        assert_eq!(check_disjoint(inside, 0, base, 8), Ok(()));
        assert_eq!(check_disjoint(base, 8, inside, 0), Ok(()));
        assert_eq!(
            unsafe { raw_slice(base, usize::MAX) },
            Err(StrfenceStatus::LengthOverflow)
        );
        assert!(alloc_boxed_slice(usize::MAX).is_none());
    }
}

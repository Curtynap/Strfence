#ifndef STRFENCE_H
#define STRFENCE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* Alignment specifier for in-place storage on C11, C99, C++, and MSVC.
 * Nested conditionals keep undefined macros out of #if expressions (MSVC C4668). */
#if defined(_MSC_VER)
#define STRFENCE_ALIGNED(n) __declspec(align(n))
#elif defined(__cplusplus)
#define STRFENCE_ALIGNED(n) alignas(n)
#elif defined(__STDC_VERSION__)
#if __STDC_VERSION__ >= 201112L
#include <stdalign.h>
#define STRFENCE_ALIGNED(n) alignas(n)
#else
#define STRFENCE_ALIGNED(n) __attribute__((aligned(n)))
#endif
#else
#define STRFENCE_ALIGNED(n) __attribute__((aligned(n)))
#endif

#ifdef __cplusplus
extern "C" {
#endif

/**
 * Strfence C99/C11 FFI bindings. The library version is available at compile time as
 * the `STRFENCE_VERSION_MAJOR`/`_MINOR`/`_PATCH` macros and `STRFENCE_VERSION_STRING`
 * next to `strfence_version` below, so a consumer can compare its header with the
 * library it links against.
 *
 * General contracts:
 * - Strict non-null contract: unless explicitly marked "optional, may be NULL",
 *   all pointer arguments MUST be non-null (even when the accompanying length
 *   is 0; use a valid non-null pointer such as (const uint8_t *)"" for empty
 *   slices). Passing NULL for a required pointer returns
 *   STRFENCE_STATUS_NULL_POINTER.
 * - Length contract: byte buffer lengths MUST be <= PTRDIFF_MAX (isize::MAX)
 *   and must not wrap the address space. Violations return
 *   STRFENCE_STATUS_LENGTH_OVERFLOW.
 * - Aliasing contract: destination (`dst`) and source (`input`) buffers passed
 *   to `*_write_*` functions must not overlap in memory; overlapping non-empty
 *   ranges return STRFENCE_STATUS_INVALID_ARGUMENT.
 * - Borrowed buffers: a buffer handed to an in-place constructor (`prefix_buf`,
 *   `chunk_buf`, or a writer's `dst`) belongs to the handle, and the caller must
 *   neither read nor write it, until `*_writer_finish` for a writer,
 *   `strfence_stream_clamper_finish` for a clamper (`prefix_buf` may then be
 *   read, but not modified before `*_deinit`), and `*_deinit` for a chunker. It
 *   must not overlap the `suffix` of the same constructor nor any `chunk` or
 *   `input` passed to the handle: such an overlap returns
 *   STRFENCE_STATUS_INVALID_ARGUMENT, and a handle already initialized stays
 *   unchanged and usable. A Markdown chunker borrows its `input` only for
 *   reading: the caller may read it too, but not modify it before the last
 *   `strfence_markdown_chunker_next` call, and a `dst` that overlaps it is
 *   refused in the same way.
 * - Short destination: only `strfence_stream_clamper_copy` with
 *   `dst_len < retained_len`, `strfence_markdown_chunker_next` with
 *   `dst_len < rendered_len`, and the stream chunker constructors with a buffer
 *   under 4 bytes return STRFENCE_STATUS_BUFFER_TOO_SMALL. `*_write_into*`,
 *   `strfence_cstr_write_*`, and the in-place writers never do: a `dst` too
 *   short for the whole encoded output, even `dst_len == 0`, is not an error
 *   but truncation -- STRFENCE_STATUS_OK with `was_truncated = true`, after
 *   writing only whole escape items (a scalar, escape sequence, or entity
 *   reference is never split).
 * - Validation contract: every function taking `(input, input_len)` validates all
 *   `input_len` bytes as strict UTF-8 before computing anything, whatever
 *   `max_bytes`, `max_chars`, or `index` say. A malformed byte anywhere -- past
 *   the cap, or past an interior `\0` -- returns STRFENCE_STATUS_INVALID_UTF8 and
 *   writes no result (only `out_error` is populated). That validation costs
 *   O(input_len) even for a tiny cap, so bound the input itself to bound the
 *   work. The `*_trusted` functions (`strfence_truncate_utf8_trusted`,
 *   `strfence_clamp_utf8_for_suffix_trusted`, `strfence_floor_char_boundary_trusted`,
 *   `strfence_clamp_chars_trusted`, `strfence_clamp_chars_for_suffix_trusted`,
 *   `strfence_cstr_clamp_until_nul_trusted`) never validate, never return
 *   STRFENCE_STATUS_INVALID_UTF8, and take no `out_error`.
 *   `strfence_chunk_utf8_init` and `strfence_markdown_chunker_init` are the other
 *   exceptions: they check their limit first, so `max_bytes == 0` returns
 *   STRFENCE_STATUS_ZERO_LIMIT without validating `input`.
 * - Threading contract: the library does no locking. The caller must serialise
 *   all calls on one handle, including those taking a `const` pointer. A handle
 *   may move between threads, and different handles may be used concurrently.
 * - Privacy contract: error diagnostics and status names never contain input
 *   payload bytes.
 * - Optional error out-parameters (`out_error`, `out_status`) are zeroed on
 *   entry when non-NULL and populated when the corresponding error occurs.
 * - In-place handles: every opaque streaming handle and encoded writer can be
 *   constructed directly in caller-provided storage using the `*_init` functions
 *   and the `STRFENCE_*_STORAGE(name)` macros below, performing no heap
 *   allocation when the caller also supplies the working buffer. In-place
 *   streaming handles are released with the matching `*_deinit` function (never
 *   `*_free`); a writer needs no release after its `*_writer_finish`. A Markdown
 *   chunker exists only in place, never allocates, and needs no release.
 *   Caller-supplied buffers must outlive the handle (see Borrowed buffers). The
 *   `STRFENCE_*_SIZE` / `STRFENCE_*_ALIGN` constants are upper bounds on the real
 *   size and alignment on every supported target, so storage declared with them
 *   is always sufficient; `strfence_*_sizeof()` and `strfence_*_alignof()` report
 *   the exact values at runtime.
 */

/* Sufficient in-place storage (bytes / alignment) on every supported target. The `_LITERAL`
 * forms are plain integer literals because MSVC's preprocessor only accepts a number token
 * inside `__declspec(align(...))`; the public `size_t` constants are derived from them. */
#define STRFENCE_UTF8_VALIDATOR_SIZE_LITERAL 128
#define STRFENCE_UTF8_VALIDATOR_ALIGN_LITERAL 8
#define STRFENCE_STREAM_CLAMPER_SIZE_LITERAL 192
#define STRFENCE_STREAM_CLAMPER_ALIGN_LITERAL 8
#define STRFENCE_STREAM_CHUNKER_SIZE_LITERAL 192
#define STRFENCE_STREAM_CHUNKER_ALIGN_LITERAL 8
#define STRFENCE_WRITER_SIZE_LITERAL 96
#define STRFENCE_WRITER_ALIGN_LITERAL 8
#define STRFENCE_MARKDOWN_CHUNKER_SIZE_LITERAL 1280
#define STRFENCE_MARKDOWN_CHUNKER_ALIGN_LITERAL 8

#define STRFENCE_UTF8_VALIDATOR_SIZE ((size_t)STRFENCE_UTF8_VALIDATOR_SIZE_LITERAL)
#define STRFENCE_UTF8_VALIDATOR_ALIGN ((size_t)STRFENCE_UTF8_VALIDATOR_ALIGN_LITERAL)
#define STRFENCE_STREAM_CLAMPER_SIZE ((size_t)STRFENCE_STREAM_CLAMPER_SIZE_LITERAL)
#define STRFENCE_STREAM_CLAMPER_ALIGN ((size_t)STRFENCE_STREAM_CLAMPER_ALIGN_LITERAL)
#define STRFENCE_STREAM_CHUNKER_SIZE ((size_t)STRFENCE_STREAM_CHUNKER_SIZE_LITERAL)
#define STRFENCE_STREAM_CHUNKER_ALIGN ((size_t)STRFENCE_STREAM_CHUNKER_ALIGN_LITERAL)
#define STRFENCE_WRITER_SIZE ((size_t)STRFENCE_WRITER_SIZE_LITERAL)
#define STRFENCE_WRITER_ALIGN ((size_t)STRFENCE_WRITER_ALIGN_LITERAL)
#define STRFENCE_MARKDOWN_CHUNKER_SIZE ((size_t)STRFENCE_MARKDOWN_CHUNKER_SIZE_LITERAL)
#define STRFENCE_MARKDOWN_CHUNKER_ALIGN ((size_t)STRFENCE_MARKDOWN_CHUNKER_ALIGN_LITERAL)

/** Declares aligned, uninitialized in-place storage for an opaque handle or writer. */
#define STRFENCE_ALIGNED_STORAGE(name, size, alignment) \
    STRFENCE_ALIGNED(alignment) unsigned char name[size]

/* Usage, here for a validator:
 *   STRFENCE_UTF8_VALIDATOR_STORAGE(storage);
 *   StrfenceUtf8Validator *validator = (StrfenceUtf8Validator *)storage;
 *   strfence_utf8_validator_init(validator);
 */
#define STRFENCE_UTF8_VALIDATOR_STORAGE(name) \
    STRFENCE_ALIGNED_STORAGE(name, STRFENCE_UTF8_VALIDATOR_SIZE_LITERAL, STRFENCE_UTF8_VALIDATOR_ALIGN_LITERAL)
#define STRFENCE_STREAM_CLAMPER_STORAGE(name) \
    STRFENCE_ALIGNED_STORAGE(name, STRFENCE_STREAM_CLAMPER_SIZE_LITERAL, STRFENCE_STREAM_CLAMPER_ALIGN_LITERAL)
#define STRFENCE_STREAM_CHUNKER_STORAGE(name) \
    STRFENCE_ALIGNED_STORAGE(name, STRFENCE_STREAM_CHUNKER_SIZE_LITERAL, STRFENCE_STREAM_CHUNKER_ALIGN_LITERAL)
#define STRFENCE_WRITER_STORAGE(name) \
    STRFENCE_ALIGNED_STORAGE(name, STRFENCE_WRITER_SIZE_LITERAL, STRFENCE_WRITER_ALIGN_LITERAL)
#define STRFENCE_MARKDOWN_CHUNKER_STORAGE(name) \
    STRFENCE_ALIGNED_STORAGE(name, STRFENCE_MARKDOWN_CHUNKER_SIZE_LITERAL, STRFENCE_MARKDOWN_CHUNKER_ALIGN_LITERAL)

/** Status codes returned by every fallible entrypoint. */
typedef enum StrfenceStatus {
    /** Operation succeeded. */
    STRFENCE_STATUS_OK = 0,
    /** A required pointer parameter was NULL. */
    STRFENCE_STATUS_NULL_POINTER = 1,
    /** A length parameter exceeded PTRDIFF_MAX or wrapped the address space. */
    STRFENCE_STATUS_LENGTH_OVERFLOW = 2,
    /** An argument violated a contract (e.g., overlapping buffers or invalid handle state). */
    STRFENCE_STATUS_INVALID_ARGUMENT = 3,
    /** Strict UTF-8 validation failed (see out_error for valid_up_to / error_len). */
    STRFENCE_STATUS_INVALID_UTF8 = 4,
    /** Chunk size limit was zero. */
    STRFENCE_STATUS_ZERO_LIMIT = 5,
    /** A UTF-8 scalar exceeded the requested chunk size limit. */
    STRFENCE_STATUS_CHARACTER_TOO_WIDE = 6,
    /**
     * A supplied buffer was smaller than required. Returned by the chunker constructors
     * (`strfence_stream_chunker_new`, `_init`, `_init_alloc`) when the chunk buffer is below
     * the 4-byte scalar width (its size is in `StrfenceStreamChunkError.provided_bytes`), by
     * `strfence_stream_clamper_copy` when `dst_len < retained_len`, and by
     * `strfence_markdown_chunker_next` when `dst_len < rendered_len` (no payload is written).
     * Never returned by `*_write_into*`, `*_writer_*`, or `strfence_cstr_write_*`: an
     * undersized `dst` returns STRFENCE_STATUS_OK with `was_truncated = true`.
     */
    STRFENCE_STATUS_BUFFER_TOO_SMALL = 7,
    /** Cumulative stream length would overflow uint64_t. */
    STRFENCE_STATUS_OFFSET_OVERFLOW = 8,
    /** Stream was already finalized cleanly with finish(), or an in-place writer was finalized
     * by its `*_writer_finish`. */
    STRFENCE_STATUS_STREAM_FINISHED = 9,
    /** Unexpected internal failure caught before crossing FFI boundary. */
    STRFENCE_STATUS_INTERNAL_ERROR = 10,
    /** A scalar, or a fenced code block that may have to be split, needs a larger Markdown chunk
     * limit (`StrfenceChunkError.required`). */
    STRFENCE_STATUS_LIMIT_TOO_SMALL = 11
} StrfenceStatus;

/** Strict UTF-8 validation failure details for finite byte slices. */
typedef struct StrfenceUtf8Error {
    /** Byte offset up to which the slice was valid UTF-8. */
    size_t valid_up_to;
    /** Length of invalid sequence (1..=3) when is_incomplete == false; 0 otherwise. */
    uint8_t error_len;
    /** True if the slice ended with an incomplete multi-byte UTF-8 sequence. */
    bool is_incomplete;
} StrfenceUtf8Error;

/** Strict UTF-8 validation failure details for byte streams. */
typedef struct StrfenceStreamUtf8Error {
    /** Cumulative stream byte offset up to which input was valid UTF-8. */
    uint64_t valid_up_to;
    /** Length of invalid sequence (1..=3) when is_incomplete == false; 0 otherwise. */
    uint8_t error_len;
    /** True if the stream ended with an incomplete multi-byte UTF-8 sequence. */
    bool is_incomplete;
} StrfenceStreamUtf8Error;

/** Result of clamping a slice to a UTF-8 prefix (`input[0..retained_len]`). */
typedef struct StrfenceClampResult {
    /** Byte length of the retained UTF-8 prefix (`input[0..retained_len]`). */
    size_t retained_len;
    /** Length of the whole `input` in bytes (`input_len`). */
    size_t original_len;
    /** `original_len - retained_len`: the input bytes the cap removed. */
    size_t dropped_bytes;
    /** True when the cap removed any input bytes (`retained_len < original_len`). */
    bool was_truncated;
} StrfenceClampResult;

/** Upfront error details from `strfence_chunk_utf8_init` and `strfence_markdown_chunker_init`. */
typedef struct StrfenceChunkError {
    /** Populated when status == STRFENCE_STATUS_INVALID_UTF8. */
    StrfenceUtf8Error utf8;
    /** Byte offset of oversized scalar when status == STRFENCE_STATUS_CHARACTER_TOO_WIDE; of that
     * scalar, or of the line that opens the code block, when status ==
     * STRFENCE_STATUS_LIMIT_TOO_SMALL. */
    size_t offset;
    /** UTF-8 byte width needed by that scalar (2..=4), or the smallest limit that works for that
     * code block. */
    size_t required;
    /** Requested chunk byte limit. */
    size_t limit;
} StrfenceChunkError;

/** A single nonempty UTF-8 chunk slice yielded by `StrfenceChunkCursor`. */
typedef struct StrfenceChunkSpan {
    /** Pointer into the caller's input buffer (`base + offset`). */
    const uint8_t *ptr;
    /** Byte offset of this chunk within the input buffer. */
    size_t offset;
    /** Byte length of this chunk (`1 <= len <= max_bytes`). */
    size_t len;
} StrfenceChunkSpan;

/**
 * Stack-allocatable pull iterator over lossless UTF-8 chunks.
 *
 * Must be initialized by `strfence_chunk_utf8_init` before calling
 * `strfence_chunk_cursor_next`. The caller's `input` buffer must remain valid
 * and unmodified for the lifetime of the cursor. Treat all fields as private.
 */
typedef struct StrfenceChunkCursor {
    /** Private cursor state: callers must neither read nor write it. */
    const uint8_t *base;
    /** Private cursor state: callers must neither read nor write it. */
    size_t total_len;
    /** Private cursor state: callers must neither read nor write it. */
    size_t offset;
    /** Private cursor state: callers must neither read nor write it. */
    size_t max_bytes;
    /** Private cursor state: callers must neither read nor write it. */
    uint64_t magic;
} StrfenceChunkCursor;

/** Error details for `StrfenceStreamChunker`. */
typedef struct StrfenceStreamChunkError {
    /** Populated when status == STRFENCE_STATUS_INVALID_UTF8. */
    StrfenceStreamUtf8Error utf8;
    /** Provided buffer capacity when status == STRFENCE_STATUS_BUFFER_TOO_SMALL. */
    size_t provided_bytes;
} StrfenceStreamChunkError;

/** Result of finalizing a `StrfenceStreamClamper`. */
typedef struct StrfenceStreamClampResult {
    /** Total byte length of the validated stream (the sum of every accepted `chunk_len`). */
    uint64_t original_len;
    /** `original_len - retained_prefix_bytes`: the stream bytes the `max_bytes` cap omitted; an
     * applied truncation suffix is not counted. */
    uint64_t dropped_bytes;
    /** Byte length of the finalized UTF-8 text (the first `retained_len` bytes of the buffer): the
     * retained stream prefix plus any applied truncation suffix. This is the length
     * `strfence_stream_clamper_data` reports and `strfence_stream_clamper_copy` needs. */
    size_t retained_len;
    /** True when clamping removed any bytes from the stream. */
    bool was_truncated;
    /** Stream bytes retained before any truncation suffix; equal to `retained_len` unless
     * `suffix_applied` is true. */
    size_t retained_prefix_bytes;
    /** True when a truncation suffix was appended after the retained prefix. */
    bool suffix_applied;
} StrfenceStreamClampResult;

/** Result of clamping Markdown to a preview that closes its fenced code block. */
typedef struct StrfenceMarkdownClampResult {
    /** Byte length of the body, the retained `input` prefix (`input[0..retained_len]`). */
    size_t retained_len;
    /** Byte length of the rendered preview: the body plus an added closing fence. */
    size_t rendered_len;
    /** Length of the whole `input` in bytes. */
    size_t original_len;
    /** Input bytes omitted from the body (`original_len - retained_len`). */
    size_t dropped_bytes;
    /** True when the budget removed any input bytes. */
    bool was_truncated;
    /** True when the rendered preview adds a closing fence after the body. */
    bool closes_fence;
} StrfenceMarkdownClampResult;

/** A rendered Markdown chunk written by `strfence_markdown_chunker_next`. */
typedef struct StrfenceMarkdownChunk {
    /** Byte offset of the body within `input`. */
    size_t offset;
    /** Byte length of the body (`input[offset..offset + body_len]`). */
    size_t body_len;
    /** Byte length of the rendered chunk (`<= max_bytes`): the body plus the reopened fence, list
     * markers, table header, `>` prefixes, and closing fence added to it. Equal to `body_len` when
     * nothing was. */
    size_t rendered_len;
    /** True when the rendered chunk reopens a code block before the body. */
    bool reopens_fence;
    /** True when the rendered chunk adds a closing fence after the body. */
    bool closes_fence;
} StrfenceMarkdownChunk;

/** Result of clamping UTF-8 text to a UTF-16 code-unit budget. */
typedef struct StrfenceUtf16ClampResult {
    /** Byte length of the retained UTF-8 prefix (`input[0..retained_len]`); never splits a
     * scalar. */
    size_t retained_len;
    /** Exact number of UTF-16 code units needed to encode that prefix (`<= max_units`). */
    size_t utf16_len;
    /** Length of the whole `input` in UTF-8 bytes. */
    size_t original_len;
    /** UTF-8 bytes omitted from the retained prefix (`original_len - retained_len`). */
    size_t dropped_bytes;
    /** True when clamping omitted any input bytes. */
    bool was_truncated;
} StrfenceUtf16ClampResult;

/** Result of clamping UTF-8 text against an RFC 8259 JSON-escaped byte budget. */
typedef struct StrfenceEscapedClampResult {
    /** Byte length of the retained unescaped UTF-8 prefix (`input[0..retained_len]`). */
    size_t retained_len;
    /** UTF-8 byte length of that prefix after RFC 8259 JSON escaping (excluding the
     * surrounding quotes). */
    size_t escaped_len;
    /** Length of the whole unescaped `input` in bytes. */
    size_t original_len;
    /** Unescaped input bytes omitted from the retained prefix (`original_len - retained_len`). */
    size_t dropped_bytes;
    /** True when the budget removed any input bytes. */
    bool was_truncated;
} StrfenceEscapedClampResult;

/** Result of writing RFC 8259 JSON-escaped text into a fixed caller buffer. */
typedef struct StrfenceEscapedWriteResult {
    /** JSON-escaped UTF-8 bytes written to `dst` (`dst[0..written_bytes]`). */
    size_t written_bytes;
    /** Byte length of the unescaped `input` prefix that the written bytes represent. */
    size_t raw_prefix_len;
    /** Length of the whole unescaped `input` in bytes. */
    size_t original_len;
    /** Unescaped input bytes omitted (`original_len - raw_prefix_len`). */
    size_t dropped_bytes;
    /** True when `dst` was too short for the whole escaped input. */
    bool was_truncated;
} StrfenceEscapedWriteResult;

/** Result of clamping UTF-8 text against an RFC 4180 CSV field byte budget. */
typedef struct StrfenceCsvClampResult {
    /** Byte length of the retained raw UTF-8 prefix (`input[0..retained_len]`). */
    size_t retained_len;
    /** UTF-8 byte length of that prefix after RFC 4180 field encoding, including the surrounding
     * quotes and doubled `"` bytes when `needs_quoting` is true. */
    size_t encoded_len;
    /** Length of the whole raw `input` in UTF-8 bytes. */
    size_t original_len;
    /** Raw input bytes omitted from the retained prefix (`original_len - retained_len`). */
    size_t dropped_bytes;
    /** True when the retained prefix needs surrounding double quotes because it contains `,`,
     * `"`, `\r`, or `\n`. */
    bool needs_quoting;
    /** True when the budget removed any input bytes. */
    bool was_truncated;
} StrfenceCsvClampResult;

/** Result of writing an RFC 4180 CSV field into a fixed caller buffer. */
typedef struct StrfenceCsvWriteResult {
    /** RFC 4180 encoded UTF-8 bytes written to `dst` (quotes and doubled `"` included). */
    size_t written_bytes;
    /** Byte length of the raw UTF-8 prefix that the written field represents. */
    size_t raw_prefix_len;
    /** Length of the whole raw `input` in UTF-8 bytes. */
    size_t original_len;
    /** Raw input bytes omitted (`original_len - raw_prefix_len`). */
    size_t dropped_bytes;
    /** True when the written field was enclosed in RFC 4180 double quotes. */
    bool quoted;
    /** True when `dst` was too short for the whole encoded field. */
    bool was_truncated;
} StrfenceCsvWriteResult;

/** Result of clamping UTF-8 text against an RFC 3986 percent-encoded byte budget. */
typedef struct StrfenceUrlClampResult {
    /** Byte length of the retained unencoded UTF-8 prefix (`input[0..retained_len]`). */
    size_t retained_len;
    /** ASCII byte length of that prefix after RFC 3986 percent-encoding. */
    size_t encoded_len;
    /** Length of the whole unencoded `input` in UTF-8 bytes. */
    size_t original_len;
    /** Unencoded input bytes omitted from the retained prefix (`original_len - retained_len`). */
    size_t dropped_bytes;
    /** True when the budget removed any input bytes. */
    bool was_truncated;
} StrfenceUrlClampResult;

/** Result of writing RFC 3986 percent-encoded text into a fixed caller buffer. */
typedef struct StrfenceUrlWriteResult {
    /** Percent-encoded ASCII bytes written to `dst`. */
    size_t written_bytes;
    /** Byte length of the unencoded UTF-8 prefix that the written bytes represent. */
    size_t raw_prefix_len;
    /** Length of the whole unencoded `input` in UTF-8 bytes. */
    size_t original_len;
    /** Unencoded input bytes omitted (`original_len - raw_prefix_len`). */
    size_t dropped_bytes;
    /** True when `dst` was too short for the whole percent-encoded input. */
    bool was_truncated;
} StrfenceUrlWriteResult;

/** Result of clamping UTF-8 text against an XML/HTML-escaped byte budget. */
typedef struct StrfenceXmlClampResult {
    /** Byte length of the retained unescaped UTF-8 prefix (`input[0..retained_len]`). */
    size_t retained_len;
    /** UTF-8 byte length of that prefix after XML/HTML escaping. */
    size_t escaped_len;
    /** Length of the whole unescaped `input` in bytes. */
    size_t original_len;
    /** Unescaped input bytes omitted from the retained prefix (`original_len - retained_len`). */
    size_t dropped_bytes;
    /** True when the budget removed any input bytes. */
    bool was_truncated;
} StrfenceXmlClampResult;

/** Result of writing XML/HTML-escaped text into a fixed caller buffer. */
typedef struct StrfenceXmlWriteResult {
    /** XML/HTML-escaped UTF-8 bytes written to `dst`. */
    size_t written_bytes;
    /** Byte length of the unescaped prefix that the written bytes represent. */
    size_t raw_prefix_len;
    /** Length of the whole unescaped `input` in bytes. */
    size_t original_len;
    /** Unescaped input bytes omitted (`original_len - raw_prefix_len`). */
    size_t dropped_bytes;
    /** True when `dst` was too short for the whole escaped input. */
    bool was_truncated;
} StrfenceXmlWriteResult;

/** Result of writing a NUL-terminated UTF-8 prefix via `strfence_cstr_write_prefix` or
 * `strfence_cstr_write_prefix_for_suffix`. */
typedef struct StrfenceCStrWriteResult {
    /** UTF-8 payload bytes written, excluding the trailing `\0` and including a truncation
     * suffix when `suffix_applied` is true. */
    size_t written_bytes;
    /** Length of the whole `input` in bytes. */
    size_t original_len;
    /** Original input bytes omitted (`original_len - retained_prefix_bytes`). */
    size_t dropped_bytes;
    /** True when a trailing `\0` was written (false only when `dst_len == 0`). */
    bool nul_terminated;
    /** True when the written prefix stopped immediately before an interior `\0` of `input`. */
    bool truncated_at_nul;
    /** True when clamping or the `\0` stop omitted any input bytes. */
    bool was_truncated;
    /** Input bytes retained in the payload before any truncation suffix (`written_bytes`
     * minus the suffix length). */
    size_t retained_prefix_bytes;
    /** True when a truncation suffix was appended after the retained prefix; it is never
     * appended after a prefix that an interior `\0` stopped (`truncated_at_nul`). */
    bool suffix_applied;
} StrfenceCStrWriteResult;

/** Plan describing a `\0`-to-U+FFFD sanitized prefix within a byte budget. */
typedef struct StrfenceNulSanitizedPlan {
    /** Byte length of the raw input prefix (`input[0..retained_len]`) whose sanitized output
     * fits within `max_bytes`. */
    size_t retained_len;
    /** UTF-8 byte length of that prefix after replacing each `\0` with U+FFFD (3 bytes). */
    size_t sanitized_len;
    /** Length of the whole `input` in bytes. */
    size_t original_len;
    /** Input bytes omitted from the retained prefix (`original_len - retained_len`). */
    size_t dropped_bytes;
    /** True when the retained prefix contains at least one `\0`, which the output replaces. */
    bool had_nul;
    /** True when the budget removed any input bytes. */
    bool was_truncated;
} StrfenceNulSanitizedPlan;

/** Plan describing the longest NUL-free UTF-8 prefix within a byte budget and why it ended,
 * from `strfence_cstr_clamp_until_nul_plan` and `strfence_cstr_clamp_until_nul_for_suffix`. */
typedef struct StrfenceUntilNulPlan {
    /** Length of the retained NUL-free prefix (`input[0..retained_len]`). */
    size_t retained_len;
    /** Length of the whole `input` in bytes. */
    size_t original_len;
    /** `original_len - retained_len`. */
    size_t dropped_bytes;
    /** True when `retained_len < original_len`, whichever of a `\0` or the byte cap ended the prefix. */
    bool was_truncated;
    /** True when an interior `\0` ended the prefix: `input[retained_len]` is `\0`, including a
     * `\0` sitting exactly at `max_bytes`. False when the byte cap or the end of the input
     * ended it. Append a truncation marker only when `was_truncated && !stopped_at_nul`. */
    bool stopped_at_nul;
} StrfenceUntilNulPlan;

/** Result of writing `\0`-to-U+FFFD sanitized text into a caller buffer. */
typedef struct StrfenceNulSanitizedWriteResult {
    /** Sanitized UTF-8 payload bytes written to `dst`, excluding any trailing `\0`. */
    size_t written_bytes;
    /** Byte length of the raw `input` prefix that the written output represents. */
    size_t raw_prefix_len;
    /** Length of the whole `input` in bytes. */
    size_t original_len;
    /** Input bytes omitted (`original_len - raw_prefix_len`). */
    size_t dropped_bytes;
    /** True when an interior `\0` in the written prefix was replaced with U+FFFD. */
    bool had_nul;
    /** True when a trailing `\0` byte was written after the payload. */
    bool nul_terminated;
    /** True when `dst` was too short for the whole sanitized input. */
    bool was_truncated;
} StrfenceNulSanitizedWriteResult;

/** Match result for display hygiene `first_*` functions. */
typedef struct StrfenceHygieneMatch {
    /** True when a control was found; every other field is zero when it is false. */
    bool found;
    /** Byte offset of the found control within `input`. */
    size_t byte_offset;
    /** Code point of the found control. */
    uint32_t codepoint;
} StrfenceHygieneMatch;

/** Result of finalizing an in-place JSON-, URL-, or XML-encoded writer. */
typedef struct StrfenceEncodedWriteResult {
    /** Encoded UTF-8 bytes written into `dst` (JSON-escaped, percent-encoded, or XML-escaped),
     * including an applied truncation suffix. */
    size_t written_bytes;
    /** Raw unencoded input bytes represented by the output before any truncation suffix. */
    size_t retained_raw_bytes;
    /** Total raw bytes passed to the writer across all `*_writer_write` calls, dropped bytes
     * included. */
    size_t original_len;
    /** Raw input bytes omitted from the output (`original_len - retained_raw_bytes`); an applied
     * truncation suffix is not counted. */
    size_t dropped_bytes;
    /** True when any formatted scalar could not fit within the capacity after encoding. */
    bool was_truncated;
    /** True when a truncation suffix was appended after the retained output: the input was
     * truncated and the suffix fits the capacity. */
    bool suffix_applied;
} StrfenceEncodedWriteResult;

/** Result of finalizing an in-place bounded UTF-8 writer with optional suffix. */
typedef struct StrfenceBoundedWriteResult {
    /** UTF-8 bytes written into `dst`: the retained prefix plus any appended truncation suffix. */
    size_t written_bytes;
    /** Original formatted input bytes retained in `dst` before any appended truncation suffix. */
    size_t retained_prefix_bytes;
    /** Total formatted bytes passed to the writer, including bytes received after truncation
     * began. */
    size_t original_len;
    /** Original input bytes omitted (`original_len - retained_prefix_bytes`); an appended
     * truncation suffix is not counted. */
    size_t dropped_bytes;
    /** True when any formatted bytes exceeded the `dst` capacity. */
    bool was_truncated;
    /** True when the truncation suffix was appended after the retained prefix. */
    bool suffix_applied;
} StrfenceBoundedWriteResult;

/** Result of finalizing an in-place NUL-terminated C-FFI writer. */
typedef struct StrfenceBoundedCStrResult {
    /** UTF-8 payload bytes written into `dst`, excluding the trailing `\0` and including an
     * appended truncation suffix. */
    size_t written_bytes;
    /** Raw formatted input bytes represented by the payload before any appended truncation
     * suffix. */
    size_t retained_raw_bytes;
    /** Total raw bytes passed to the writer across all `*_writer_write` calls, dropped bytes
     * included. */
    size_t original_len;
    /** Raw input bytes omitted from the payload (`original_len - retained_raw_bytes`); an
     * appended truncation suffix is not counted. */
    size_t dropped_bytes;
    /** True when payload capacity or an interior `\0` omitted any formatted input bytes. */
    bool was_truncated;
    /** True when a trailing `\0` was written (false only when `dst_len == 0`). */
    bool nul_terminated;
    /** True when an interior `\0` stopped the output (`nul_sanitized = false`), or when the
     * retained output contains a U+FFFD that replaced one (`nul_sanitized = true`). A
     * replacement dropped to make room for the truncation suffix does not count. */
    bool had_nul;
    /** True when a truncation suffix was appended before the `\0`: payload capacity (never an
     * interior `\0`) truncated the formatted input and the suffix fits the payload capacity.
     * `written_bytes` includes the suffix; `retained_raw_bytes`, `dropped_bytes`, and
     * `was_truncated` describe the formatted input alone. */
    bool suffix_applied;
} StrfenceBoundedCStrResult;

/** In-place bounded RFC 8259 JSON-escaping writer (caller storage, caller buffer). */
typedef struct StrfenceJsonWriter StrfenceJsonWriter;

/** In-place bounded RFC 3986 percent-encoding writer (caller storage, caller buffer). */
typedef struct StrfenceUrlWriter StrfenceUrlWriter;

/** In-place bounded XML/HTML-escaping writer (caller storage, caller buffer). */
typedef struct StrfenceXmlWriter StrfenceXmlWriter;

/** In-place bounded NUL-terminated C-FFI writer (caller storage, caller buffer). */
typedef struct StrfenceCStrWriter StrfenceCStrWriter;

/** In-place bounded UTF-8 writer with optional truncation suffix (caller storage, caller buffer). */
typedef struct StrfenceBoundedWriter StrfenceBoundedWriter;

/** Opaque handle for incremental UTF-8 stream validation. */
typedef struct StrfenceUtf8Validator StrfenceUtf8Validator;

/** Opaque handle for streaming UTF-8 prefix clamping into an owned or borrowed buffer, with an
 * optional truncation suffix. */
typedef struct StrfenceStreamClamper StrfenceStreamClamper;

/** Opaque handle for lossless streaming UTF-8 chunking. */
typedef struct StrfenceStreamChunker StrfenceStreamChunker;

/** In-place lossless Markdown chunker (caller storage, borrowed `input`). */
typedef struct StrfenceMarkdownChunker StrfenceMarkdownChunker;

/**
 * Callback invoked for each nonempty valid UTF-8 chunk emitted by `StrfenceStreamChunker`.
 * Callbacks must NOT call back into or free the same `StrfenceStreamChunker` handle.
 * A callback must return normally: it must not let a C++ exception escape and must not
 * `longjmp` out. Catch inside the callback and report the failure through `user_data`;
 * an exception that reaches the library is undefined behaviour.
 */
typedef void (*StrfenceChunkCallback)(const uint8_t *chunk, size_t chunk_len, void *user_data);

/* -------------------------------------------------------------------------- */
/* Version & Diagnostics                                                      */
/* -------------------------------------------------------------------------- */

/*
 * Library version. Keep the three numbers in step with the `strfence-ffi` package version;
 * the Rust tests compare them with the package version and the C smoke test compares
 * `STRFENCE_VERSION_STRING` with `strfence_version()`. The string is derived from the
 * numbers through the two helper levels below because a direct `#major` inside the outer
 * macro would stringify the macro names instead of their values.
 */
#define STRFENCE_VERSION_MAJOR 0
#define STRFENCE_VERSION_MINOR 0
#define STRFENCE_VERSION_PATCH 402
#define STRFENCE_STR_(x) #x
#define STRFENCE_VERSION_STR_(major, minor, patch) \
    STRFENCE_STR_(major) "." STRFENCE_STR_(minor) "." STRFENCE_STR_(patch)
#define STRFENCE_VERSION_STRING \
    STRFENCE_VERSION_STR_(STRFENCE_VERSION_MAJOR, STRFENCE_VERSION_MINOR, STRFENCE_VERSION_PATCH)

/** Returns the static NUL-terminated crate version string, equal to `STRFENCE_VERSION_STRING`. */
const char *strfence_version(void);

/**
 * Returns a static ASCII name for a `StrfenceStatus` code (never contains payload).
 * `status` is a plain integer, not a `StrfenceStatus` by value: any value that is not one
 * of the `StrfenceStatus` enumerators (a truncated, sign-extended, or newer code) returns
 * "UNKNOWN" rather than being undefined behaviour.
 */
const char *strfence_status_name(uint32_t status);

/* -------------------------------------------------------------------------- */
/* Core UTF-8 Truncation & Lossless Chunking                                  */
/* -------------------------------------------------------------------------- */

/**
 * Validates `input` as strict UTF-8 and computes the longest prefix <= `max_bytes`.
 * `input_len` and `max_bytes` are UTF-8 bytes.
 */
StrfenceStatus strfence_truncate_utf8(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    StrfenceClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Trusted form of `strfence_truncate_utf8`: computes the longest scalar-boundary
 * prefix <= `max_bytes` without validating. `input` MUST be valid UTF-8 for a
 * meaningful result. Does not validate and never returns
 * STRFENCE_STATUS_INVALID_UTF8; on malformed input `retained_len` is an
 * unspecified offset within [0, min(max_bytes, input_len)] (always in bounds,
 * never undefined behaviour). Runs in O(1). `input_len` and `max_bytes` are
 * UTF-8 bytes.
 */
StrfenceStatus strfence_truncate_utf8_trusted(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    StrfenceClampResult *out_result
);

/**
 * Validates `input` as strict UTF-8 and clamps within `max_bytes`, reserving
 * `suffix_bytes` only when truncation occurs. `input_len`, `max_bytes`, and
 * `suffix_bytes` are UTF-8 bytes.
 */
StrfenceStatus strfence_clamp_utf8_for_suffix(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    size_t suffix_bytes,
    StrfenceClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Trusted form of `strfence_clamp_utf8_for_suffix`: keeps everything when
 * `input_len <= max_bytes`, otherwise floors `max_bytes - suffix_bytes` (saturating)
 * to a scalar boundary, without validating. `input` MUST be valid UTF-8 for a
 * meaningful result. Does not validate and never returns
 * STRFENCE_STATUS_INVALID_UTF8; on malformed input `retained_len` is an
 * unspecified offset within [0, min(max_bytes, input_len)] (always in bounds,
 * never undefined behaviour). Runs in O(1). `input_len`, `max_bytes`, and
 * `suffix_bytes` are UTF-8 bytes.
 */
StrfenceStatus strfence_clamp_utf8_for_suffix_trusted(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    size_t suffix_bytes,
    StrfenceClampResult *out_result
);

/**
 * Validates `input` upfront and initializes `cursor` for lossless chunking.
 * Fails upfront with `STRFENCE_STATUS_ZERO_LIMIT`, `STRFENCE_STATUS_INVALID_UTF8`,
 * or `STRFENCE_STATUS_CHARACTER_TOO_WIDE` before any chunks can be pulled.
 * `max_bytes == 0` is reported first, whether or not `input` is valid UTF-8.
 * `input_len` and `max_bytes` are UTF-8 bytes.
 */
StrfenceStatus strfence_chunk_utf8_init(
    StrfenceChunkCursor *cursor,
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    StrfenceChunkError *out_error /* optional, may be NULL */
);

/**
 * Pulls the next nonempty chunk from `cursor`.
 * Sets `*out_has_chunk = true` and populates `out_span` while chunks remain;
 * sets `*out_has_chunk = false` when exhausted.
 */
StrfenceStatus strfence_chunk_cursor_next(
    StrfenceChunkCursor *cursor,
    StrfenceChunkSpan *out_span,
    bool *out_has_chunk
);

/**
 * Validates `input` as strict UTF-8 and writes the largest scalar-boundary offset
 * `<= min(index, input_len)` to `out_boundary`. Mirrors `strfence::floor_char_boundary`
 * in result only: this form validates the whole buffer first (see the Validation
 * contract), so it costs O(input_len) instead of O(1). Use
 * `strfence_floor_char_boundary_trusted` when the input is already known to be valid.
 * `input_len` is the UTF-8 byte length of `input` and `index` a byte offset into it.
 */
StrfenceStatus strfence_floor_char_boundary(
    const uint8_t *input,
    size_t input_len,
    size_t index,
    size_t *out_boundary,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Trusted form of `strfence_floor_char_boundary`: writes the largest
 * scalar-boundary offset `<= min(index, input_len)` to `out_boundary`, backing up
 * at most 3 bytes, without validating. `input` MUST be valid UTF-8 for a
 * meaningful result. Does not validate and never returns
 * STRFENCE_STATUS_INVALID_UTF8; on malformed input the boundary is an
 * unspecified offset within [0, min(index, input_len)] (always in bounds, never
 * undefined behaviour). Runs in O(1). `input_len` is the UTF-8 byte length of
 * `input` and `index` a byte offset into it.
 */
StrfenceStatus strfence_floor_char_boundary_trusted(
    const uint8_t *input,
    size_t input_len,
    size_t index,
    size_t *out_boundary
);

/**
 * Validates `input` and clamps to at most `max_chars` Unicode scalar values.
 * `out_result->retained_len` is the UTF-8 byte length of that prefix. `input_len` is
 * UTF-8 bytes; `max_chars` counts Unicode scalar values.
 */
StrfenceStatus strfence_clamp_chars(
    const uint8_t *input,
    size_t input_len,
    size_t max_chars,
    StrfenceClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates `input` and clamps to at most `max_chars` Unicode scalar values, reserving
 * `suffix_chars` only when `input` has more than `max_chars` scalars. `input_len` is
 * UTF-8 bytes; `max_chars` and `suffix_chars` count Unicode scalar values.
 */
StrfenceStatus strfence_clamp_chars_for_suffix(
    const uint8_t *input,
    size_t input_len,
    size_t max_chars,
    size_t suffix_chars,
    StrfenceClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Trusted form of `strfence_clamp_chars`: clamps to at most `max_chars` Unicode
 * scalar values, counted by lead bytes, without validating. `input` MUST be valid
 * UTF-8 for a meaningful result. Does not validate and never returns
 * STRFENCE_STATUS_INVALID_UTF8; on malformed input `retained_len` is an
 * unspecified offset within [0, input_len] (always in bounds, never undefined
 * behaviour). Runs in O(max_chars). `input_len` is UTF-8 bytes; `max_chars` counts
 * Unicode scalar values.
 */
StrfenceStatus strfence_clamp_chars_trusted(
    const uint8_t *input,
    size_t input_len,
    size_t max_chars,
    StrfenceClampResult *out_result
);

/**
 * Trusted form of `strfence_clamp_chars_for_suffix`: keeps everything when `input`
 * holds at most `max_chars` scalars, otherwise clamps to at most
 * `max_chars - suffix_chars` (saturating) of them, counted by lead bytes, without
 * validating. `input` MUST be valid UTF-8 for a meaningful result. Does not
 * validate and never returns STRFENCE_STATUS_INVALID_UTF8; on malformed input
 * `retained_len` is an unspecified offset within [0, input_len] (always in
 * bounds, never undefined behaviour). Runs in O(max_chars). `input_len` is UTF-8
 * bytes; `max_chars` and `suffix_chars` count Unicode scalar values.
 */
StrfenceStatus strfence_clamp_chars_for_suffix_trusted(
    const uint8_t *input,
    size_t input_len,
    size_t max_chars,
    size_t suffix_chars,
    StrfenceClampResult *out_result
);

/* -------------------------------------------------------------------------- */
/* Streaming: Utf8StreamValidator                                             */
/* -------------------------------------------------------------------------- */

/** Creates a new incremental UTF-8 validator. Returns NULL on allocation failure. */
StrfenceUtf8Validator *strfence_utf8_validator_new(void);

/** Frees a validator created by `strfence_utf8_validator_new`. NULL is a safe no-op. */
void strfence_utf8_validator_free(StrfenceUtf8Validator *handle);

/**
 * Validates the next chunk of bytes; latches any error fail-closed.
 * `chunk_len` is the byte length of `chunk`.
 */
StrfenceStatus strfence_utf8_validator_push(
    StrfenceUtf8Validator *handle,
    const uint8_t *chunk,
    size_t chunk_len,
    StrfenceStreamUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Finalizes the validator, rejecting any trailing incomplete scalar.
 * Does NOT free `handle`; subsequent `push`/`finish` calls return either
 * `STRFENCE_STATUS_STREAM_FINISHED` or the latched error. Call `*_free` to release.
 */
StrfenceStatus strfence_utf8_validator_finish(
    StrfenceUtf8Validator *handle,
    uint64_t *out_total_bytes, /* optional, may be NULL */
    StrfenceStreamUtf8Error *out_error /* optional, may be NULL */
);

/** Queries accepted byte count (matches `Utf8StreamValidator::total_bytes`). */
StrfenceStatus strfence_utf8_validator_total_bytes(
    const StrfenceUtf8Validator *handle,
    uint64_t *out_total_bytes
);

/** Byte size of an in-place validator on this target (<= STRFENCE_UTF8_VALIDATOR_SIZE). */
size_t strfence_utf8_validator_sizeof(void);

/** Required alignment of an in-place validator (<= STRFENCE_UTF8_VALIDATOR_ALIGN). */
size_t strfence_utf8_validator_alignof(void);

/**
 * Initializes a validator directly in caller-provided storage
 * (`STRFENCE_UTF8_VALIDATOR_STORAGE`). Performs no heap allocation. All `*_push`,
 * `*_finish`, and `*_total_bytes` calls accept the resulting pointer.
 */
StrfenceStatus strfence_utf8_validator_init(StrfenceUtf8Validator *storage);

/** Releases an in-place validator created by `strfence_utf8_validator_init`. NULL is a no-op. */
void strfence_utf8_validator_deinit(StrfenceUtf8Validator *storage);

/* -------------------------------------------------------------------------- */
/* Streaming: StreamClamper                                                   */
/* -------------------------------------------------------------------------- */

/**
 * Creates a streaming UTF-8 validator and prefix clamper owning an internal
 * `max_bytes` buffer. Returns NULL when `max_bytes > PTRDIFF_MAX`
 * (`STRFENCE_STATUS_LENGTH_OVERFLOW`) or when the buffer allocation fails
 * (`STRFENCE_STATUS_INTERNAL_ERROR`); `strfence_stream_clamper_new_with_status`
 * reports which of the two occurred. `max_bytes` counts bytes.
 */
StrfenceStreamClamper *strfence_stream_clamper_new(size_t max_bytes);

/**
 * Creates a clamper like `strfence_stream_clamper_new` and reports why a NULL return
 * happened. When `out_status` is non-NULL it is zeroed on entry and holds
 * `STRFENCE_STATUS_OK` with a handle, or otherwise `STRFENCE_STATUS_LENGTH_OVERFLOW` when
 * `max_bytes > PTRDIFF_MAX` or `STRFENCE_STATUS_INTERNAL_ERROR` when the buffer allocation
 * fails or an internal panic was caught. A misaligned `out_status` cannot be written, so
 * the call fails with NULL and leaves it untouched. `max_bytes` counts bytes.
 */
StrfenceStreamClamper *strfence_stream_clamper_new_with_status(
    size_t max_bytes,
    StrfenceStatus *out_status /* optional, may be NULL */
);

/**
 * Creates a clamper like `strfence_stream_clamper_new_with_status` with the optional
 * truncation `suffix` of `strfence_stream_clamper_init_with_suffix`, whose rules apply. Only
 * the prefix buffer is allocated: `suffix` is borrowed and must stay valid and unmodified until
 * `strfence_stream_clamper_finish` (or an earlier `strfence_stream_clamper_free`).
 * `*out_status` can also be STRFENCE_STATUS_NULL_POINTER for a NULL `suffix`,
 * STRFENCE_STATUS_INVALID_UTF8 for a malformed one (described by `out_error`), or
 * STRFENCE_STATUS_INVALID_ARGUMENT for a misaligned `out_error`. `max_bytes` counts bytes;
 * `suffix_len` is the byte length of `suffix`.
 */
StrfenceStreamClamper *strfence_stream_clamper_new_with_suffix(
    size_t max_bytes,
    const uint8_t *suffix,
    size_t suffix_len,
    StrfenceStatus *out_status, /* optional, may be NULL */
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/** Frees a `StrfenceStreamClamper` created by one of the `strfence_stream_clamper_new*`
 * functions. NULL is a safe no-op. */
void strfence_stream_clamper_free(StrfenceStreamClamper *handle);

/** Returns the configured capacity of the prefix buffer in bytes. A truncation suffix is carved
 * out of it only once the stream overflows it. */
StrfenceStatus strfence_stream_clamper_max_bytes(
    const StrfenceStreamClamper *handle,
    size_t *out_max_bytes
);

/** Queries cumulative accepted input bytes (`StreamClamper::total_bytes`). */
StrfenceStatus strfence_stream_clamper_total_bytes(
    const StrfenceStreamClamper *handle,
    uint64_t *out_total_bytes
);

/**
 * Validates `chunk` and captures leading prefix bytes into the prefix buffer. A `chunk` that
 * overlaps a borrowed `prefix_buf` returns STRFENCE_STATUS_INVALID_ARGUMENT (see the Borrowed
 * buffers contract). `chunk_len` is the byte length of `chunk`.
 */
StrfenceStatus strfence_stream_clamper_push(
    StrfenceStreamClamper *handle,
    const uint8_t *chunk,
    size_t chunk_len,
    StrfenceStreamUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Finalizes stream validation, appends the truncation suffix when the stream overflowed the
 * prefix buffer and the suffix fits it, and computes the clamped prefix metadata.
 * Does NOT free `handle`; retrieve retained bytes via `strfence_stream_clamper_data`
 * or `strfence_stream_clamper_copy` before calling `strfence_stream_clamper_free`.
 */
StrfenceStatus strfence_stream_clamper_finish(
    StrfenceStreamClamper *handle,
    StrfenceStreamClampResult *out_result,
    StrfenceStreamUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Borrows the finalized clamped UTF-8 text of `handle`: the retained prefix followed by any
 * applied truncation suffix. Only valid after `strfence_stream_clamper_finish` succeeds; the
 * returned pointer remains valid until `strfence_stream_clamper_free(handle)` or, for an
 * in-place handle, `strfence_stream_clamper_deinit(handle)`. `*out_len` is the byte length of
 * that text, equal to `retained_len`.
 */
StrfenceStatus strfence_stream_clamper_data(
    const StrfenceStreamClamper *handle,
    const uint8_t **out_ptr,
    size_t *out_len
);

/**
 * Copies the finalized clamped UTF-8 text, including any applied truncation suffix, into
 * caller buffer `dst`. Returns `STRFENCE_STATUS_BUFFER_TOO_SMALL` if `dst_len < retained_len`
 * and `STRFENCE_STATUS_INVALID_ARGUMENT` if `dst` overlaps that text in the prefix buffer.
 * `dst_len` is the byte length of `dst`.
 */
StrfenceStatus strfence_stream_clamper_copy(
    const StrfenceStreamClamper *handle,
    uint8_t *dst,
    size_t dst_len,
    size_t *out_written
);

/** Byte size of an in-place clamper on this target (<= STRFENCE_STREAM_CLAMPER_SIZE). */
size_t strfence_stream_clamper_sizeof(void);

/** Required alignment of an in-place clamper (<= STRFENCE_STREAM_CLAMPER_ALIGN). */
size_t strfence_stream_clamper_alignof(void);

/**
 * Initializes a clamper directly in caller-provided storage (`STRFENCE_STREAM_CLAMPER_STORAGE`),
 * borrowing `prefix_buf` (length = prefix cap) without any heap allocation. `prefix_buf` must
 * remain valid and unmodified until `strfence_stream_clamper_deinit`, and no pushed `chunk` may
 * overlap it (see the Borrowed buffers contract). After a successful
 * `strfence_stream_clamper_finish`, the retained prefix is the first `retained_len` bytes of
 * `prefix_buf` (also available via `strfence_stream_clamper_data`). `prefix_buf_len` is the
 * byte length of `prefix_buf` and the maximum retained prefix.
 */
StrfenceStatus strfence_stream_clamper_init(
    StrfenceStreamClamper *storage,
    uint8_t *prefix_buf,
    size_t prefix_buf_len
);

/**
 * Like `strfence_stream_clamper_init`, with an optional truncation `suffix` such as `"..."`.
 * A stream that fits `prefix_buf_len` is retained whole and gains no suffix. Once it
 * overflows, the retained prefix backs off to a scalar boundary within
 * `prefix_buf_len - suffix_len` and `strfence_stream_clamper_finish` appends the suffix, so the
 * text still fits `prefix_buf`. A suffix longer than `prefix_buf_len` leaves an empty prefix
 * and is omitted. Pass a valid non-null pointer such as `(const uint8_t *)""` with
 * `suffix_len == 0` for no suffix. `suffix` must be strict UTF-8 (STRFENCE_STATUS_INVALID_UTF8
 * otherwise), must not overlap `prefix_buf` (STRFENCE_STATUS_INVALID_ARGUMENT), and must stay
 * valid and unmodified until `strfence_stream_clamper_finish` (or an earlier
 * `strfence_stream_clamper_deinit`). `prefix_buf_len` is the byte length of `prefix_buf`;
 * `suffix_len` is the byte length of `suffix`.
 */
StrfenceStatus strfence_stream_clamper_init_with_suffix(
    StrfenceStreamClamper *storage,
    uint8_t *prefix_buf,
    size_t prefix_buf_len,
    const uint8_t *suffix,
    size_t suffix_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Initializes a clamper directly in caller-provided storage, allocating an owned `max_bytes`
 * prefix buffer on the heap. Returns `STRFENCE_STATUS_LENGTH_OVERFLOW` or
 * `STRFENCE_STATUS_INTERNAL_ERROR` instead of NULL. `max_bytes` counts bytes.
 */
StrfenceStatus strfence_stream_clamper_init_alloc(StrfenceStreamClamper *storage, size_t max_bytes);

/**
 * Like `strfence_stream_clamper_init_alloc`, with the optional truncation `suffix` of
 * `strfence_stream_clamper_init_with_suffix`, whose rules apply. Only the prefix buffer is
 * allocated: `suffix` is borrowed and must stay valid and unmodified until
 * `strfence_stream_clamper_finish` (or an earlier `strfence_stream_clamper_deinit`).
 * `max_bytes` counts bytes; `suffix_len` is the byte length of `suffix`.
 */
StrfenceStatus strfence_stream_clamper_init_alloc_with_suffix(
    StrfenceStreamClamper *storage,
    size_t max_bytes,
    const uint8_t *suffix,
    size_t suffix_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/** Releases an in-place clamper. NULL is a no-op. Call before freeing a borrowed prefix buffer. */
void strfence_stream_clamper_deinit(StrfenceStreamClamper *storage);

/* -------------------------------------------------------------------------- */
/* Streaming: StreamChunker                                                   */
/* -------------------------------------------------------------------------- */

/**
 * Creates a streaming lossless UTF-8 chunker with chunk limit `max_bytes` (>= 4).
 * On failure returns NULL and sets `*out_status` (`STRFENCE_STATUS_BUFFER_TOO_SMALL`
 * if `max_bytes < 4`, or `STRFENCE_STATUS_LENGTH_OVERFLOW` / allocation error).
 * `max_bytes` counts bytes.
 */
StrfenceStreamChunker *strfence_stream_chunker_new(
    size_t max_bytes,
    StrfenceStatus *out_status, /* optional, may be NULL */
    StrfenceStreamChunkError *out_error /* optional, may be NULL */
);

/** Frees a `StrfenceStreamChunker`. NULL is a safe no-op. */
void strfence_stream_chunker_free(StrfenceStreamChunker *handle);

/** Returns the maximum output chunk size in bytes. */
StrfenceStatus strfence_stream_chunker_max_bytes(
    const StrfenceStreamChunker *handle,
    size_t *out_max_bytes
);

/**
 * Returns the chunker byte counter in `*out_total_bytes`. The counter is maintained by
 * this C layer (`strfence::stream::StreamChunker` has no `total_bytes`) under the same
 * rule as the Python binding, and it never moves backwards: after each
 * `strfence_stream_chunker_push` that returns STRFENCE_STATUS_OK it is the sum of the
 * pushed `chunk_len` values, including the bytes of a partial scalar still carried; after
 * a push that returns STRFENCE_STATUS_INVALID_UTF8 it is the larger of the previous value
 * and `out_error.utf8.valid_up_to`. Errors from `strfence_stream_chunker_flush`/`_finish`
 * and STRFENCE_STATUS_STREAM_FINISHED leave it unchanged.
 */
StrfenceStatus strfence_stream_chunker_total_bytes(
    const StrfenceStreamChunker *handle,
    uint64_t *out_total_bytes
);

/**
 * Processes `chunk`.
 * If `cb != NULL`, delivers any previously queued pull chunks followed by newly
 * emitted chunks directly to `cb(ptr, len, user_data)`.
 * If `cb == NULL`, queues emitted chunks internally to be pulled via
 * `strfence_stream_chunker_next_chunk` (`user_data` is ignored).
 * A `chunk` that overlaps a borrowed `chunk_buf` returns STRFENCE_STATUS_INVALID_ARGUMENT
 * without delivering anything (see the Borrowed buffers contract).
 * `chunk_len` is the byte length of `chunk`.
 */
StrfenceStatus strfence_stream_chunker_push(
    StrfenceStreamChunker *handle,
    const uint8_t *chunk,
    size_t chunk_len,
    StrfenceChunkCallback cb, /* optional, may be NULL for pull mode */
    void *user_data,          /* optional, may be NULL */
    StrfenceStreamChunkError *out_error /* optional, may be NULL */
);

/**
 * Flushes complete buffered characters (retaining any 1..=3 byte partial scalar).
 * Supports both callback mode (`cb != NULL`) and pull mode (`cb == NULL`).
 */
StrfenceStatus strfence_stream_chunker_flush(
    StrfenceStreamChunker *handle,
    StrfenceChunkCallback cb, /* optional, may be NULL for pull mode */
    void *user_data,          /* optional, may be NULL */
    StrfenceStreamChunkError *out_error /* optional, may be NULL */
);

/**
 * Finalizes the stream and delivers the last buffered chunk, or fails on an
 * incomplete trailing scalar. Supports callback (`cb != NULL`) and pull (`cb == NULL`).
 */
StrfenceStatus strfence_stream_chunker_finish(
    StrfenceStreamChunker *handle,
    StrfenceChunkCallback cb, /* optional, may be NULL for pull mode */
    void *user_data,          /* optional, may be NULL */
    StrfenceStreamChunkError *out_error /* optional, may be NULL */
);

/**
 * Pulls the next queued chunk produced in pull mode (`cb == NULL`).
 * `*out_ptr` remains valid until the next `next_chunk`, `push`, `flush`,
 * `finish`, `recover`, or `free` call on `handle`. `*out_len` is the byte
 * length of the chunk.
 */
StrfenceStatus strfence_stream_chunker_next_chunk(
    StrfenceStreamChunker *handle,
    const uint8_t **out_ptr,
    size_t *out_len,
    bool *out_has_chunk
);

/**
 * One-shot recovery of valid, undelivered buffered text after a stream error.
 * Sets `*out_has_data = true` once if non-empty buffered text was available;
 * subsequent calls set `*out_has_data = false`. `*out_ptr` remains valid until
 * `strfence_stream_chunker_free(handle)` or another `recover` call. `*out_len` is
 * the byte length of the recovered text.
 */
StrfenceStatus strfence_stream_chunker_recover(
    StrfenceStreamChunker *handle,
    const uint8_t **out_ptr,
    size_t *out_len,
    bool *out_has_data
);

/** Byte size of an in-place chunker on this target (<= STRFENCE_STREAM_CHUNKER_SIZE). */
size_t strfence_stream_chunker_sizeof(void);

/** Required alignment of an in-place chunker (<= STRFENCE_STREAM_CHUNKER_ALIGN). */
size_t strfence_stream_chunker_alignof(void);

/**
 * Initializes a chunker directly in caller-provided storage (`STRFENCE_STREAM_CHUNKER_STORAGE`),
 * borrowing `chunk_buf` (>= 4 bytes; its length is the maximum chunk size) without any heap
 * allocation in callback mode (`cb != NULL`). Pull mode (`cb == NULL`) still queues copies.
 * `chunk_buf` must remain valid and unmodified until `strfence_stream_chunker_deinit`, and no
 * pushed `chunk` may overlap it (see the Borrowed buffers contract). `chunk_buf_len` is the
 * byte length of `chunk_buf` and the maximum chunk size.
 */
StrfenceStatus strfence_stream_chunker_init(
    StrfenceStreamChunker *storage,
    uint8_t *chunk_buf,
    size_t chunk_buf_len,
    StrfenceStreamChunkError *out_error /* optional, may be NULL */
);

/**
 * Initializes a chunker directly in caller-provided storage, allocating an owned `max_bytes`
 * chunk buffer on the heap. Returns the status and also writes it to `out_status`.
 * `max_bytes` counts bytes.
 */
StrfenceStatus strfence_stream_chunker_init_alloc(
    StrfenceStreamChunker *storage,
    size_t max_bytes,
    StrfenceStatus *out_status, /* optional, may be NULL */
    StrfenceStreamChunkError *out_error /* optional, may be NULL */
);

/** Releases an in-place chunker. NULL is a no-op. Call before freeing a borrowed chunk buffer. */
void strfence_stream_chunker_deinit(StrfenceStreamChunker *storage);

/* -------------------------------------------------------------------------- */
/* Preview: Line & Word Clamping                                              */
/* -------------------------------------------------------------------------- */

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to the longest
 * prefix of whole LF/CRLF lines within `max_bytes`, backing up to the last `\n` inside the cap
 * and never leaving an orphan `\r` of a `\r\n`. When the first line alone exceeds the cap,
 * falls back to a scalar boundary. `input_len` and `max_bytes` are UTF-8 bytes.
 */
StrfenceStatus strfence_preview_clamp_lines(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    StrfenceClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to whole LF/CRLF
 * lines within `max_bytes`, reserving `suffix_bytes` of that budget only when truncation
 * occurs, so the retained prefix then ends a line within `max_bytes - suffix_bytes`
 * (saturating). `input_len`, `max_bytes`, and `suffix_bytes` are UTF-8 bytes.
 */
StrfenceStatus strfence_preview_clamp_lines_for_suffix(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    size_t suffix_bytes,
    StrfenceClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to at most
 * `max_lines` lines (a trailing `\n` or `\r\n` terminates the last line rather than starting a
 * new one) and at most `max_bytes`, cutting before the `max_lines`-th line terminator or at
 * the last whole line within the byte cap, whichever comes first. `input_len` and `max_bytes`
 * are UTF-8 bytes; `max_lines` counts lines.
 */
StrfenceStatus strfence_preview_clamp_max_lines(
    const uint8_t *input,
    size_t input_len,
    size_t max_lines,
    size_t max_bytes,
    StrfenceClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it like
 * `strfence_preview_clamp_max_lines`, reserving `suffix_bytes` of `max_bytes` only when
 * truncation occurs. Input with at most `max_lines` lines and at most `max_bytes` bytes is kept
 * whole; otherwise, also when only the line cap is exceeded, the retained prefix fits within
 * `max_bytes - suffix_bytes` (saturating). The suffix is not counted against `max_lines`.
 * `input_len`, `max_bytes`, and `suffix_bytes` are UTF-8 bytes; `max_lines` counts lines.
 */
StrfenceStatus strfence_preview_clamp_max_lines_for_suffix(
    const uint8_t *input,
    size_t input_len,
    size_t max_lines,
    size_t max_bytes,
    size_t suffix_bytes,
    StrfenceClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to a Unicode
 * whitespace word boundary within `max_bytes`, trimming the whitespace before the cut. When
 * no non-empty word boundary exists inside the cap, falls back to a scalar boundary.
 * `input_len` and `max_bytes` are UTF-8 bytes.
 */
StrfenceStatus strfence_preview_clamp_words(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    StrfenceClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to a Unicode
 * whitespace word boundary within `max_bytes`, reserving `suffix_bytes` of that budget only
 * when truncation occurs. `input_len`, `max_bytes`, and `suffix_bytes` are UTF-8 bytes.
 */
StrfenceStatus strfence_preview_clamp_words_for_suffix(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    size_t suffix_bytes,
    StrfenceClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/* -------------------------------------------------------------------------- */
/* Markdown Previews & Chunks                                                 */
/* -------------------------------------------------------------------------- */

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to a Markdown
 * prefix, the body, whose rendered form fits within `max_bytes`. The rendered form is the body
 * plus, when `closes_fence` is true, a line that closes the fenced code block the body ends in.
 * Input of at most `max_bytes` is kept whole and unchanged, even if it leaves a fence open.
 * Longer input is cut at a block boundary, a line end, or whitespace where possible, and the
 * body is empty when nothing useful fits. This function only plans the preview;
 * `strfence_markdown_write_into` writes it. `input_len` and `max_bytes` are UTF-8 bytes.
 */
StrfenceStatus strfence_markdown_clamp(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    StrfenceMarkdownClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it like
 * `strfence_markdown_clamp`, reserving `suffix_bytes` of `max_bytes` only when truncation occurs
 * (`was_truncated`), so the rendered form then fits within `max_bytes - suffix_bytes`
 * (saturating). The suffix must start with a line break: text on the same line as a closing
 * fence, whether added or already in the body, stops it from closing the block. `input_len`,
 * `max_bytes`, and `suffix_bytes` are UTF-8 bytes.
 */
StrfenceStatus strfence_markdown_clamp_for_suffix(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    size_t suffix_bytes,
    StrfenceMarkdownClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and writes the rendered preview
 * that `strfence_markdown_clamp` plans for a budget of `dst_len` to `dst[0..rendered_len]`. A
 * `dst` too short for the whole `input`, even `dst_len == 0`, is not an error (see the Short
 * destination contract): the function returns STRFENCE_STATUS_OK with `was_truncated = true`.
 * The only error statuses are STRFENCE_STATUS_NULL_POINTER,
 * STRFENCE_STATUS_LENGTH_OVERFLOW, STRFENCE_STATUS_INVALID_ARGUMENT (overlapping `dst` and
 * `input`, or a misaligned out-pointer), and STRFENCE_STATUS_INVALID_UTF8. `dst_len` and
 * `input_len` are bytes.
 */
StrfenceStatus strfence_markdown_write_into(
    uint8_t *dst,
    size_t dst_len,
    const uint8_t *input,
    size_t input_len,
    StrfenceMarkdownClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Writes a preview like `strfence_markdown_write_into`, leaving `suffix_bytes` of `dst` free
 * after it when `input` does not fit whole (see `strfence_markdown_clamp_for_suffix`). The
 * caller appends the suffix: when `was_truncated` is true, copy it to `dst + rendered_len`. It
 * must start with a line break. A `suffix_bytes` above `dst_len` leaves an empty preview and no
 * room for the suffix, which must then be omitted. `dst_len`, `input_len`, and `suffix_bytes` are
 * UTF-8 bytes.
 */
StrfenceStatus strfence_markdown_write_into_for_suffix(
    uint8_t *dst,
    size_t dst_len,
    const uint8_t *input,
    size_t input_len,
    size_t suffix_bytes,
    StrfenceMarkdownClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/** Byte size of a Markdown chunker on this target (<= STRFENCE_MARKDOWN_CHUNKER_SIZE). */
size_t strfence_markdown_chunker_sizeof(void);

/** Required alignment of a Markdown chunker (<= STRFENCE_MARKDOWN_CHUNKER_ALIGN). */
size_t strfence_markdown_chunker_alignof(void);

/**
 * Validates `input` upfront and initializes a Markdown chunker directly in caller-provided
 * storage (`STRFENCE_MARKDOWN_CHUNKER_STORAGE`). Every chunk fits within `max_bytes` when
 * rendered, and the bodies of all chunks joined are exactly `input`. A fenced code block that has
 * to be split is closed at the end of its chunk and reopened at the start of the next. A chunk
 * that starts inside a list item or a table repeats the list markers or the table's header. Input
 * of at most `max_bytes` is one unchanged chunk, and empty input has no chunks.
 *
 * Fails upfront with STRFENCE_STATUS_ZERO_LIMIT, STRFENCE_STATUS_INVALID_UTF8, or
 * STRFENCE_STATUS_LIMIT_TOO_SMALL. `storage` then holds no chunks, and
 * `strfence_markdown_chunker_next` returns STRFENCE_STATUS_INVALID_ARGUMENT for it.
 * `max_bytes == 0` is reported first, whether or not `input` is valid UTF-8.
 *
 * `input` is borrowed: it must remain valid and unmodified until the last
 * `strfence_markdown_chunker_next` call (see the Borrowed buffers contract). The chunker needs no
 * release. `input_len` and `max_bytes` are UTF-8 bytes.
 */
StrfenceStatus strfence_markdown_chunker_init(
    StrfenceMarkdownChunker *storage,
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    StrfenceChunkError *out_error /* optional, may be NULL */
);

/**
 * Writes the next rendered chunk to `dst[0..rendered_len]`.
 * Sets `*out_has_chunk = true` and populates `out_chunk` while chunks remain;
 * sets `*out_has_chunk = false` when exhausted, with an empty `out_chunk` at the end of `input`.
 *
 * A `dst` shorter than the chunk returns STRFENCE_STATUS_BUFFER_TOO_SMALL: both outputs describe
 * the chunk, but nothing is written to `dst` and the chunker does not advance, so a retry with
 * `rendered_len` bytes writes the same chunk. `dst_len >= max_bytes` is always enough. A `dst`
 * that overlaps the borrowed `input` returns STRFENCE_STATUS_INVALID_ARGUMENT and does not
 * advance either. `dst_len` is the byte length of `dst`.
 */
StrfenceStatus strfence_markdown_chunker_next(
    StrfenceMarkdownChunker *chunker,
    uint8_t *dst,
    size_t dst_len,
    StrfenceMarkdownChunk *out_chunk,
    bool *out_has_chunk
);

/* -------------------------------------------------------------------------- */
/* UTF-16 Code-Unit Budgets                                                   */
/* -------------------------------------------------------------------------- */

/**
 * Validates the whole of `input` (see the Validation contract) and writes its exact UTF-16
 * length to `*out_utf16_len`: one code unit per scalar below U+10000 and two (a surrogate
 * pair) per supplementary scalar. `input_len` is the UTF-8 byte length of `input`;
 * `*out_utf16_len` counts UTF-16 code units.
 */
StrfenceStatus strfence_utf16_len(
    const uint8_t *input,
    size_t input_len,
    size_t *out_utf16_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to the longest
 * prefix whose UTF-16 encoding uses at most `max_units` code units, never splitting a scalar
 * or a surrogate pair. `input_len` is UTF-8 bytes; `max_units` counts UTF-16 code units.
 */
StrfenceStatus strfence_utf16_clamp(
    const uint8_t *input,
    size_t input_len,
    size_t max_units,
    StrfenceUtf16ClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to at most
 * `max_units` UTF-16 code units, reserving `suffix_units` of them only when the input exceeds
 * `max_units` (`was_truncated`), so the retained prefix then fits within
 * `max_units - suffix_units` (saturating). `input_len` is UTF-8 bytes; `max_units` and
 * `suffix_units` count UTF-16 code units.
 */
StrfenceStatus strfence_utf16_clamp_for_suffix(
    const uint8_t *input,
    size_t input_len,
    size_t max_units,
    size_t suffix_units,
    StrfenceUtf16ClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/* -------------------------------------------------------------------------- */
/* RFC 8259 JSON Escaping Budgets                                             */
/* -------------------------------------------------------------------------- */

/**
 * Validates the whole of `input` (see the Validation contract) and writes the exact byte
 * length of its RFC 8259 JSON string escaping to `*out_escaped_len`, excluding the
 * surrounding quotes: `"` and `\` escape to 2 bytes, `\b`, `\t`, `\n`, `\f`, and `\r` to 2
 * bytes, every other control byte `0x00..=0x1F` to a 6-byte `\u00xx`, and every other scalar
 * passes through verbatim. `input_len` is UTF-8 bytes; `*out_escaped_len` counts escaped bytes.
 */
StrfenceStatus strfence_json_escaped_len(
    const uint8_t *input,
    size_t input_len,
    size_t *out_escaped_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to the longest
 * prefix whose RFC 8259 JSON escaping (excluding the surrounding quotes) fits within
 * `max_escaped_bytes`; an escape sequence is never split. `input_len` is UTF-8 bytes;
 * `max_escaped_bytes` counts escaped bytes.
 */
StrfenceStatus strfence_json_clamp(
    const uint8_t *input,
    size_t input_len,
    size_t max_escaped_bytes,
    StrfenceEscapedClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to an RFC 8259
 * JSON-escaped budget of `max_escaped_bytes`, reserving `suffix_escaped_bytes` of it only
 * when truncation occurs (`was_truncated`). `input_len` is UTF-8 bytes; `max_escaped_bytes`
 * and `suffix_escaped_bytes` count escaped bytes.
 */
StrfenceStatus strfence_json_clamp_for_suffix(
    const uint8_t *input,
    size_t input_len,
    size_t max_escaped_bytes,
    size_t suffix_escaped_bytes,
    StrfenceEscapedClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and writes the longest fitting
 * RFC 8259 JSON-escaped prefix into `dst`. A `dst` too short for the whole escaped input, even
 * `dst_len == 0`, is not an error (see the Short destination contract): the function returns
 * STRFENCE_STATUS_OK with `was_truncated = true` after writing only whole escape sequences.
 * The only error statuses are STRFENCE_STATUS_NULL_POINTER,
 * STRFENCE_STATUS_LENGTH_OVERFLOW, STRFENCE_STATUS_INVALID_ARGUMENT (overlapping `dst` and
 * `input`, or a misaligned out-pointer), and STRFENCE_STATUS_INVALID_UTF8. `dst_len` and
 * `input_len` are bytes.
 */
StrfenceStatus strfence_json_write_into(
    uint8_t *dst,
    size_t dst_len,
    const uint8_t *input,
    size_t input_len,
    StrfenceEscapedWriteResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/* -------------------------------------------------------------------------- */
/* RFC 4180 CSV Field Budgets                                                 */
/* -------------------------------------------------------------------------- */

/**
 * Validates the whole of `input` (see the Validation contract) and writes `true` to
 * `*out_needs_quoting` if and only if `input` contains `,`, `"`, `\r`, or `\n`.
 * `input_len` is UTF-8 bytes.
 */
StrfenceStatus strfence_csv_needs_quoting(
    const uint8_t *input,
    size_t input_len,
    bool *out_needs_quoting,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and writes its exact RFC 4180
 * field byte length to `*out_encoded_len`: the 2 surrounding quote bytes when `input` contains
 * `,`, `"`, `\r`, or `\n`, plus 2 bytes for every `"` (each doubles to `""`). `input_len` is
 * UTF-8 bytes; `*out_encoded_len` counts encoded bytes.
 */
StrfenceStatus strfence_csv_field_len(
    const uint8_t *input,
    size_t input_len,
    size_t *out_encoded_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to the longest
 * prefix whose RFC 4180 field encoding fits within `max_encoded_bytes`, never leaving an
 * unclosed quote or splitting a scalar. When the budget cannot hold the 2-byte quote transition
 * that the first `,`, `"`, `\r`, or `\n` triggers, the prefix stops before it and stays
 * unquoted (`needs_quoting = false`). `input_len` is UTF-8 bytes; `max_encoded_bytes` counts
 * encoded bytes.
 */
StrfenceStatus strfence_csv_clamp(
    const uint8_t *input,
    size_t input_len,
    size_t max_encoded_bytes,
    StrfenceCsvClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to an RFC 4180
 * field budget of `max_encoded_bytes`, reserving `suffix_bytes` of it only when truncation
 * occurs (`was_truncated`). `suffix_bytes` is the length of a plain marker that contains none
 * of `,`, `"`, `\r`, or `\n`; when `needs_quoting` is true the caller emits that marker
 * inside the closing quote. `input_len` is UTF-8 bytes; `max_encoded_bytes` and
 * `suffix_bytes` count bytes.
 */
StrfenceStatus strfence_csv_clamp_for_suffix(
    const uint8_t *input,
    size_t input_len,
    size_t max_encoded_bytes,
    size_t suffix_bytes,
    StrfenceCsvClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and writes the longest fitting
 * RFC 4180 CSV field into `dst`, quoted with doubled `"` bytes when the written prefix needs
 * quoting. A `dst` too short for the whole encoded field, even `dst_len == 0`, is not an error
 * (see the Short destination contract): the function returns STRFENCE_STATUS_OK with
 * `was_truncated = true` after writing only whole escape items. The only error statuses are
 * STRFENCE_STATUS_NULL_POINTER, STRFENCE_STATUS_LENGTH_OVERFLOW,
 * STRFENCE_STATUS_INVALID_ARGUMENT (overlapping `dst` and `input`, or a misaligned
 * out-pointer), and STRFENCE_STATUS_INVALID_UTF8. `dst_len` and `input_len` are bytes.
 */
StrfenceStatus strfence_csv_write_into(
    uint8_t *dst,
    size_t dst_len,
    const uint8_t *input,
    size_t input_len,
    StrfenceCsvWriteResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/* -------------------------------------------------------------------------- */
/* RFC 3986 URL Percent-Encoding Budgets                                      */
/* -------------------------------------------------------------------------- */

/**
 * Validates the whole of `input` (see the Validation contract) and writes its exact RFC 3986
 * percent-encoded byte length to `*out_encoded_len`: every byte outside the unreserved set
 * `A-Z a-z 0-9 - . _ ~` becomes a 3-byte uppercase `%XX` triplet, so a UTF-8 scalar of
 * `k` bytes expands to `3 * k` encoded bytes. `input_len` is UTF-8 bytes;
 * `*out_encoded_len` counts encoded bytes.
 */
StrfenceStatus strfence_url_percent_encoded_len(
    const uint8_t *input,
    size_t input_len,
    size_t *out_encoded_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to the longest
 * prefix whose RFC 3986 percent-encoding fits within `max_encoded_bytes`; a scalar and its
 * `%XX` triplets are never split. `input_len` is UTF-8 bytes; `max_encoded_bytes` counts
 * encoded bytes.
 */
StrfenceStatus strfence_url_clamp(
    const uint8_t *input,
    size_t input_len,
    size_t max_encoded_bytes,
    StrfenceUrlClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to an RFC 3986
 * percent-encoded budget of `max_encoded_bytes`, reserving `suffix_encoded_bytes` of it only
 * when truncation occurs (`was_truncated`). `input_len` is UTF-8 bytes; `max_encoded_bytes`
 * and `suffix_encoded_bytes` count encoded bytes.
 */
StrfenceStatus strfence_url_clamp_for_suffix(
    const uint8_t *input,
    size_t input_len,
    size_t max_encoded_bytes,
    size_t suffix_encoded_bytes,
    StrfenceUrlClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and writes the longest fitting
 * RFC 3986 percent-encoded prefix into `dst`. A `dst` too short for the whole encoded input,
 * even `dst_len == 0`, is not an error (see the Short destination contract): the function
 * returns STRFENCE_STATUS_OK with `was_truncated = true` after writing only whole escape
 * items. The only error statuses are STRFENCE_STATUS_NULL_POINTER,
 * STRFENCE_STATUS_LENGTH_OVERFLOW, STRFENCE_STATUS_INVALID_ARGUMENT (overlapping `dst` and
 * `input`, or a misaligned out-pointer), and STRFENCE_STATUS_INVALID_UTF8. `dst_len` and
 * `input_len` are bytes.
 */
StrfenceStatus strfence_url_write_into(
    uint8_t *dst,
    size_t dst_len,
    const uint8_t *input,
    size_t input_len,
    StrfenceUrlWriteResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/* -------------------------------------------------------------------------- */
/* XML/HTML Escaping Budgets                                                  */
/* -------------------------------------------------------------------------- */

/**
 * Validates the whole of `input` (see the Validation contract) and writes its exact XML/HTML
 * escaped byte length to `*out_escaped_len`: `&` becomes `&amp;`, `<` `&lt;`, `>` `&gt;`,
 * `"` `&quot;`, and `'` `&#39;`, while every other scalar passes through verbatim.
 * `input_len` is UTF-8 bytes; `*out_escaped_len` counts escaped bytes.
 */
StrfenceStatus strfence_xml_escaped_len(
    const uint8_t *input,
    size_t input_len,
    size_t *out_escaped_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to the longest
 * prefix whose XML/HTML escaping fits within `max_escaped_bytes`; an entity reference is never
 * split. `input_len` is UTF-8 bytes; `max_escaped_bytes` counts escaped bytes.
 */
StrfenceStatus strfence_xml_clamp(
    const uint8_t *input,
    size_t input_len,
    size_t max_escaped_bytes,
    StrfenceXmlClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and clamps it to an XML/HTML
 * escaped budget of `max_escaped_bytes`, reserving `suffix_escaped_bytes` of it only when
 * truncation occurs (`was_truncated`). `input_len` is UTF-8 bytes; `max_escaped_bytes` and
 * `suffix_escaped_bytes` count escaped bytes.
 */
StrfenceStatus strfence_xml_clamp_for_suffix(
    const uint8_t *input,
    size_t input_len,
    size_t max_escaped_bytes,
    size_t suffix_escaped_bytes,
    StrfenceXmlClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and writes the longest fitting
 * XML/HTML-escaped prefix into `dst`. A `dst` too short for the whole escaped input, even
 * `dst_len == 0`, is not an error (see the Short destination contract): the function returns
 * STRFENCE_STATUS_OK with `was_truncated = true` after writing only whole escape items. The
 * only error statuses are STRFENCE_STATUS_NULL_POINTER, STRFENCE_STATUS_LENGTH_OVERFLOW,
 * STRFENCE_STATUS_INVALID_ARGUMENT (overlapping `dst` and `input`, or a misaligned
 * out-pointer), and STRFENCE_STATUS_INVALID_UTF8. `dst_len` and `input_len` are bytes.
 */
StrfenceStatus strfence_xml_write_into(
    uint8_t *dst,
    size_t dst_len,
    const uint8_t *input,
    size_t input_len,
    StrfenceXmlWriteResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/* -------------------------------------------------------------------------- */
/* C-FFI NUL Handling                                                         */
/* -------------------------------------------------------------------------- */

/**
 * Validates the whole of `input` (see the Validation contract) and clamps to the longest
 * NUL-free prefix within `max_bytes`: the first `\0`, or `max_bytes` floored to a scalar
 * boundary, whichever comes first. A malformed byte past the `\0` or past `max_bytes`
 * still returns STRFENCE_STATUS_INVALID_UTF8. `out_result->was_truncated` is true whenever
 * an interior `\0` or the byte cap stopped the scan (`retained_len < input_len`); use
 * `strfence_cstr_clamp_until_nul_plan` to tell the two apart. `input_len` and `max_bytes`
 * are UTF-8 bytes.
 */
StrfenceStatus strfence_cstr_clamp_until_nul(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    StrfenceClampResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Like `strfence_cstr_clamp_until_nul`, but reports why the prefix ended through
 * `out_result->stopped_at_nul`: true when `input[retained_len]` is a `\0` (including one
 * exactly at `max_bytes`), false when the byte cap or the end of the input ended it. The
 * same whole-buffer Validation contract applies. `input_len` and `max_bytes` are UTF-8 bytes.
 */
StrfenceStatus strfence_cstr_clamp_until_nul_plan(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    StrfenceUntilNulPlan *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Like `strfence_cstr_clamp_until_nul_plan`, but reserves `suffix_bytes` of the budget only
 * when the byte cap truncated the prefix: `retained_len + suffix_bytes <= max_bytes` then
 * (when `suffix_bytes <= max_bytes`). A prefix that an interior `\0` stopped
 * (`stopped_at_nul`) is the complete NUL-fenced string and is returned unchanged, so append
 * a marker only when `was_truncated && !stopped_at_nul`. The same whole-buffer Validation
 * contract applies. `input_len`, `max_bytes`, and `suffix_bytes` are UTF-8 bytes.
 */
StrfenceStatus strfence_cstr_clamp_until_nul_for_suffix(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    size_t suffix_bytes,
    StrfenceUntilNulPlan *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Trusted form of `strfence_cstr_clamp_until_nul`: the first `\0` within the first
 * `max_bytes` bytes, otherwise `min(max_bytes, input_len)` floored to a scalar
 * boundary, without validating. `input` MUST be valid UTF-8 for a meaningful
 * result. Does not validate and never returns STRFENCE_STATUS_INVALID_UTF8, not
 * even for a malformed byte past the `\0`; on malformed input `retained_len` is
 * an unspecified offset within [0, min(max_bytes, input_len)] (always in bounds,
 * never undefined behaviour). Runs in O(min(max_bytes, input_len)). `input_len` and
 * `max_bytes` are UTF-8 bytes.
 */
StrfenceStatus strfence_cstr_clamp_until_nul_trusted(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    StrfenceClampResult *out_result
);

/**
 * Validates the whole of `input` (see the Validation contract) and writes a NUL-free,
 * scalar-clamped prefix plus a trailing `\0` into `dst`. A `dst` too short for the whole
 * input, even `dst_len == 0`, is not an error (see the Short destination contract): the
 * function returns STRFENCE_STATUS_OK with `was_truncated = true`, never
 * STRFENCE_STATUS_BUFFER_TOO_SMALL. The only error statuses are STRFENCE_STATUS_NULL_POINTER,
 * STRFENCE_STATUS_LENGTH_OVERFLOW, STRFENCE_STATUS_INVALID_ARGUMENT (overlapping `dst` and
 * `input`, or a misaligned out-pointer), and STRFENCE_STATUS_INVALID_UTF8. `dst_len` and
 * `input_len` are bytes.
 */
StrfenceStatus strfence_cstr_write_prefix(
    uint8_t *dst,
    size_t dst_len,
    const uint8_t *input,
    size_t input_len,
    StrfenceCStrWriteResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Like `strfence_cstr_write_prefix`, but appends `suffix` (strict UTF-8, validated like
 * `input`) before the `\0` when the payload cap `dst_len - 1`, never an interior `\0`,
 * truncated the prefix, and only when `suffix_len > 0 && suffix_len <= dst_len - 1`. A
 * longer suffix leaves an empty prefix and is omitted; a `\0` stop keeps the whole
 * NUL-fenced prefix with no suffix. `suffix` is copied verbatim, must not overlap `dst`
 * (STRFENCE_STATUS_INVALID_ARGUMENT), and must not contain a `\0` byte
 * (STRFENCE_STATUS_INVALID_ARGUMENT), since a C string cannot carry one. `written_bytes`
 * includes the suffix while `retained_prefix_bytes`, `dropped_bytes`, and `was_truncated`
 * describe the input alone. Pass any valid non-null pointer with `suffix_len == 0` for no
 * suffix (identical to `strfence_cstr_write_prefix`). `dst_len`, `input_len`, and
 * `suffix_len` are bytes.
 */
StrfenceStatus strfence_cstr_write_prefix_for_suffix(
    uint8_t *dst,
    size_t dst_len,
    const uint8_t *input,
    size_t input_len,
    const uint8_t *suffix,
    size_t suffix_len,
    StrfenceCStrWriteResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and plans the longest
 * prefix whose `\0`-to-U+FFFD sanitized output fits within `max_bytes`. A malformed
 * byte past `max_bytes` still returns STRFENCE_STATUS_INVALID_UTF8. `input_len` is the
 * UTF-8 byte length of `input`; `max_bytes` counts sanitized bytes.
 */
StrfenceStatus strfence_cstr_clamp_nul_sanitized(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    StrfenceNulSanitizedPlan *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and plans a `\0`-to-U+FFFD
 * sanitized prefix fitting within `max_bytes`, reserving `suffix_bytes` only when
 * truncation occurs. A malformed byte past `max_bytes` still returns
 * STRFENCE_STATUS_INVALID_UTF8. `input_len` is the UTF-8 byte length of `input`;
 * `max_bytes` and `suffix_bytes` count sanitized bytes.
 */
StrfenceStatus strfence_cstr_clamp_nul_sanitized_for_suffix(
    const uint8_t *input,
    size_t input_len,
    size_t max_bytes,
    size_t suffix_bytes,
    StrfenceNulSanitizedPlan *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and writes a `\0`-to-U+FFFD
 * sanitized prefix into `dst`, with a trailing `\0` when `nul_terminate` is true and
 * `dst_len > 0`. A `dst` too short for the whole sanitized input, even `dst_len == 0`, is not
 * an error (see the Short destination contract): the function returns STRFENCE_STATUS_OK with
 * `was_truncated = true` after writing only whole items, so a U+FFFD replacement is never
 * split. The only error statuses are STRFENCE_STATUS_NULL_POINTER,
 * STRFENCE_STATUS_LENGTH_OVERFLOW, STRFENCE_STATUS_INVALID_ARGUMENT (overlapping `dst` and
 * `input`, or a misaligned out-pointer), and STRFENCE_STATUS_INVALID_UTF8. `dst_len` and
 * `input_len` are bytes.
 */
StrfenceStatus strfence_cstr_write_nul_sanitized(
    uint8_t *dst,
    size_t dst_len,
    const uint8_t *input,
    size_t input_len,
    bool nul_terminate,
    StrfenceNulSanitizedWriteResult *out_result,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/* -------------------------------------------------------------------------- */
/* In-place Streaming Encoded Writers (zero heap allocation)                  */
/* -------------------------------------------------------------------------- */

/*
 * Every writer below is an in-place `core::fmt::Write` adapter over a caller buffer:
 *   1. `STRFENCE_WRITER_STORAGE(storage);`
 *   2. `strfence_<kind>_writer_init((Strfence<Kind>Writer *)storage, dst, dst_len, ...);`
 *   3. `strfence_<kind>_writer_write(writer, input, input_len, &err);` zero or more times;
 *      `input` is validated as strict UTF-8 *before* anything is written.
 *   4. `strfence_<kind>_writer_finish(writer, &result);` after which `dst` is no longer
 *      borrowed and `storage` may be reused. No other call releases a writer.
 * `dst` must remain valid and unmodified until `finish`, and no `input` may overlap it (see the
 * Borrowed buffers contract). Encoded scalars, escape sequences, and entity references are
 * never split; once an item no longer fits the writer latches truncation and ignores later
 * payload while still counting `original_len`.
 *
 * A finished writer must not be used again before a new `*_writer_init*` on its storage. While
 * the storage is still untouched, every such call (write, finish, or accessor) returns
 * STRFENCE_STATUS_STREAM_FINISHED without touching `dst`; once the storage has been reused or
 * released, calling is undefined behaviour.
 *
 * Every kind has a constructor taking a truncation suffix: `strfence_bounded_writer_init`
 * itself and `strfence_<kind>_writer_init_with_suffix` for the others. Output that fits
 * `dst_len` gains no suffix and nothing is reserved up front. Once output overflows, it backs
 * off to the last whole item within `dst_len - suffix_len` and `finish` appends the suffix. A
 * suffix longer than `dst_len` leaves the retained output empty and is omitted. The suffix is
 * copied verbatim, not encoded, so pass text that is already valid in the target format (for
 * a URL `%E2%80%A6`, not a literal ellipsis). Bytes of `dst` past `written_bytes` may hold
 * output from before the back-off.
 */

/** Byte size of an in-place `StrfenceJsonWriter` (<= STRFENCE_WRITER_SIZE). */
size_t strfence_json_writer_sizeof(void);
/** Required alignment of an in-place `StrfenceJsonWriter` (<= STRFENCE_WRITER_ALIGN). */
size_t strfence_json_writer_alignof(void);
/**
 * Initializes an in-place RFC 8259 JSON-escaping writer over `dst` (at most `dst_len` bytes) in
 * caller-provided storage (`STRFENCE_WRITER_STORAGE`). Performs no heap allocation. `dst` must
 * remain valid and unmodified until `strfence_json_writer_finish`. `dst_len` is bytes.
 */
StrfenceStatus strfence_json_writer_init(StrfenceJsonWriter *writer, uint8_t *dst, size_t dst_len);
/**
 * Like `strfence_json_writer_init`, with an optional truncation `suffix` that
 * `strfence_json_writer_finish` appends verbatim once encoded output has overflowed `dst_len`
 * (see the suffix rule at the top of this section). Pass a valid non-null pointer such as
 * `(const uint8_t *)""` with `suffix_len == 0` for no suffix. `suffix` must be strict UTF-8
 * (STRFENCE_STATUS_INVALID_UTF8 otherwise), must not overlap `dst`
 * (STRFENCE_STATUS_INVALID_ARGUMENT), and must stay valid and unmodified until
 * `strfence_json_writer_finish`. `dst_len` is the byte length of `dst`; `suffix_len` is the
 * byte length of `suffix`.
 */
StrfenceStatus strfence_json_writer_init_with_suffix(
    StrfenceJsonWriter *writer,
    uint8_t *dst,
    size_t dst_len,
    const uint8_t *suffix,
    size_t suffix_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);
/** Returns in `*out` the total encoded byte capacity of `writer`: the `dst_len` passed to its
 * constructor. */
StrfenceStatus strfence_json_writer_capacity(const StrfenceJsonWriter *writer, size_t *out);
/** Returns in `*out` the JSON-escaped bytes written so far. */
StrfenceStatus strfence_json_writer_written_bytes(const StrfenceJsonWriter *writer, size_t *out);
/** Returns in `*out` the raw unescaped input bytes represented by the output written so far. */
StrfenceStatus strfence_json_writer_retained_raw_bytes(const StrfenceJsonWriter *writer, size_t *out);
/** Returns in `*out` the total raw bytes passed to `writer`, including dropped bytes. */
StrfenceStatus strfence_json_writer_original_len(const StrfenceJsonWriter *writer, size_t *out);
/** Returns in `*out` whether encoded output has exceeded the writer capacity. */
StrfenceStatus strfence_json_writer_was_truncated(const StrfenceJsonWriter *writer, bool *out);
/**
 * Validates `input` as strict UTF-8 completely (`input_len` is its byte length), then encodes
 * it into `writer` without splitting a scalar or escape sequence. A failed validation or an
 * `input` that overlaps `dst` (STRFENCE_STATUS_INVALID_ARGUMENT) leaves `writer` untouched.
 */
StrfenceStatus strfence_json_writer_write(
    StrfenceJsonWriter *writer,
    const uint8_t *input,
    size_t input_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);
/** Finalizes `writer`, appending the truncation suffix when it applies, and writes the summary to
 * `out_result`. `writer` must not be used again before a new init; its storage may be reused. */
StrfenceStatus strfence_json_writer_finish(StrfenceJsonWriter *writer, StrfenceEncodedWriteResult *out_result);

/** Byte size of an in-place `StrfenceUrlWriter` (<= STRFENCE_WRITER_SIZE). */
size_t strfence_url_writer_sizeof(void);
/** Required alignment of an in-place `StrfenceUrlWriter` (<= STRFENCE_WRITER_ALIGN). */
size_t strfence_url_writer_alignof(void);
/**
 * Initializes an in-place RFC 3986 percent-encoding writer over `dst` (at most `dst_len` bytes)
 * in caller-provided storage (`STRFENCE_WRITER_STORAGE`). Performs no heap allocation. `dst`
 * must remain valid and unmodified until `strfence_url_writer_finish`. `dst_len` is bytes.
 */
StrfenceStatus strfence_url_writer_init(StrfenceUrlWriter *writer, uint8_t *dst, size_t dst_len);
/**
 * Like `strfence_url_writer_init`, with an optional truncation `suffix` that
 * `strfence_url_writer_finish` appends verbatim once encoded output has overflowed `dst_len`
 * (see the suffix rule at the top of this section). Pass a valid non-null pointer such as
 * `(const uint8_t *)""` with `suffix_len == 0` for no suffix. `suffix` must be strict UTF-8
 * (STRFENCE_STATUS_INVALID_UTF8 otherwise), must not overlap `dst`
 * (STRFENCE_STATUS_INVALID_ARGUMENT), and must stay valid and unmodified until
 * `strfence_url_writer_finish`. `dst_len` is the byte length of `dst`; `suffix_len` is the
 * byte length of `suffix`.
 */
StrfenceStatus strfence_url_writer_init_with_suffix(
    StrfenceUrlWriter *writer,
    uint8_t *dst,
    size_t dst_len,
    const uint8_t *suffix,
    size_t suffix_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);
/** Returns in `*out` the total encoded byte capacity of `writer`: the `dst_len` passed to its
 * constructor. */
StrfenceStatus strfence_url_writer_capacity(const StrfenceUrlWriter *writer, size_t *out);
/** Returns in `*out` the percent-encoded bytes written so far. */
StrfenceStatus strfence_url_writer_written_bytes(const StrfenceUrlWriter *writer, size_t *out);
/** Returns in `*out` the raw unencoded input bytes represented by the output written so far. */
StrfenceStatus strfence_url_writer_retained_raw_bytes(const StrfenceUrlWriter *writer, size_t *out);
/** Returns in `*out` the total raw bytes passed to `writer`, including dropped bytes. */
StrfenceStatus strfence_url_writer_original_len(const StrfenceUrlWriter *writer, size_t *out);
/** Returns in `*out` whether encoded output has exceeded the writer capacity. */
StrfenceStatus strfence_url_writer_was_truncated(const StrfenceUrlWriter *writer, bool *out);
/**
 * Validates `input` as strict UTF-8 completely (`input_len` is its byte length), then encodes
 * it into `writer` without splitting a scalar or `%XX` triplet. A failed validation or an
 * `input` that overlaps `dst` (STRFENCE_STATUS_INVALID_ARGUMENT) leaves `writer` untouched.
 */
StrfenceStatus strfence_url_writer_write(
    StrfenceUrlWriter *writer,
    const uint8_t *input,
    size_t input_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);
/** Finalizes `writer`, appending the truncation suffix when it applies, and writes the summary to
 * `out_result`. `writer` must not be used again before a new init; its storage may be reused. */
StrfenceStatus strfence_url_writer_finish(StrfenceUrlWriter *writer, StrfenceEncodedWriteResult *out_result);

/** Byte size of an in-place `StrfenceXmlWriter` (<= STRFENCE_WRITER_SIZE). */
size_t strfence_xml_writer_sizeof(void);
/** Required alignment of an in-place `StrfenceXmlWriter` (<= STRFENCE_WRITER_ALIGN). */
size_t strfence_xml_writer_alignof(void);
/**
 * Initializes an in-place XML/HTML-escaping writer over `dst` (at most `dst_len` bytes) in
 * caller-provided storage (`STRFENCE_WRITER_STORAGE`). Performs no heap allocation. `dst` must
 * remain valid and unmodified until `strfence_xml_writer_finish`. `dst_len` is bytes.
 */
StrfenceStatus strfence_xml_writer_init(StrfenceXmlWriter *writer, uint8_t *dst, size_t dst_len);
/**
 * Like `strfence_xml_writer_init`, with an optional truncation `suffix` that
 * `strfence_xml_writer_finish` appends verbatim once encoded output has overflowed `dst_len`
 * (see the suffix rule at the top of this section). Pass a valid non-null pointer such as
 * `(const uint8_t *)""` with `suffix_len == 0` for no suffix. `suffix` must be strict UTF-8
 * (STRFENCE_STATUS_INVALID_UTF8 otherwise), must not overlap `dst`
 * (STRFENCE_STATUS_INVALID_ARGUMENT), and must stay valid and unmodified until
 * `strfence_xml_writer_finish`. `dst_len` is the byte length of `dst`; `suffix_len` is the
 * byte length of `suffix`.
 */
StrfenceStatus strfence_xml_writer_init_with_suffix(
    StrfenceXmlWriter *writer,
    uint8_t *dst,
    size_t dst_len,
    const uint8_t *suffix,
    size_t suffix_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);
/** Returns in `*out` the total encoded byte capacity of `writer`: the `dst_len` passed to its
 * constructor. */
StrfenceStatus strfence_xml_writer_capacity(const StrfenceXmlWriter *writer, size_t *out);
/** Returns in `*out` the XML/HTML-escaped bytes written so far. */
StrfenceStatus strfence_xml_writer_written_bytes(const StrfenceXmlWriter *writer, size_t *out);
/** Returns in `*out` the raw unescaped input bytes represented by the output written so far. */
StrfenceStatus strfence_xml_writer_retained_raw_bytes(const StrfenceXmlWriter *writer, size_t *out);
/** Returns in `*out` the total raw bytes passed to `writer`, including dropped bytes. */
StrfenceStatus strfence_xml_writer_original_len(const StrfenceXmlWriter *writer, size_t *out);
/** Returns in `*out` whether encoded output has exceeded the writer capacity. */
StrfenceStatus strfence_xml_writer_was_truncated(const StrfenceXmlWriter *writer, bool *out);
/**
 * Validates `input` as strict UTF-8 completely (`input_len` is its byte length), then encodes
 * it into `writer` without splitting a scalar or entity reference. A failed validation or an
 * `input` that overlaps `dst` (STRFENCE_STATUS_INVALID_ARGUMENT) leaves `writer` untouched.
 */
StrfenceStatus strfence_xml_writer_write(
    StrfenceXmlWriter *writer,
    const uint8_t *input,
    size_t input_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);
/** Finalizes `writer`, appending the truncation suffix when it applies, and writes the summary to
 * `out_result`. `writer` must not be used again before a new init; its storage may be reused. */
StrfenceStatus strfence_xml_writer_finish(StrfenceXmlWriter *writer, StrfenceEncodedWriteResult *out_result);

/** Byte size of an in-place `StrfenceCStrWriter` (<= STRFENCE_WRITER_SIZE). */
size_t strfence_cstr_writer_sizeof(void);
/** Required alignment of an in-place `StrfenceCStrWriter` (<= STRFENCE_WRITER_ALIGN). */
size_t strfence_cstr_writer_alignof(void);
/**
 * Initializes an in-place NUL-terminated C-FFI writer over `dst` (at most `dst_len` bytes) in
 * caller-provided storage (`STRFENCE_WRITER_STORAGE`), reserving one trailing `\0` byte
 * whenever `dst_len > 0`. `nul_sanitized = false` stops before the first interior `\0`; `true`
 * replaces each with U+FFFD. Performs no heap allocation. `dst` must remain valid and
 * unmodified until `strfence_cstr_writer_finish`. `dst_len` is bytes.
 */
StrfenceStatus strfence_cstr_writer_init(
    StrfenceCStrWriter *writer,
    uint8_t *dst,
    size_t dst_len,
    bool nul_sanitized
);
/**
 * Like `strfence_cstr_writer_init`, but appends the optional truncation `suffix` before the
 * `\0` that `strfence_cstr_writer_finish` writes, when payload capacity (`dst_len - 1`),
 * never an interior `\0` in the `nul_sanitized = false` policy, truncated the formatted
 * input and `suffix_len <= dst_len - 1`. The suffix is not reserved up front: once output
 * overflows, the retained prefix backs off to make room for it (a longer suffix leaves an
 * empty prefix and is omitted). Pass a valid non-null pointer such as `(const uint8_t *)""`
 * with `suffix_len == 0` for no suffix. `suffix` must be strict UTF-8
 * (STRFENCE_STATUS_INVALID_UTF8 otherwise), must not contain a `\0` byte
 * (STRFENCE_STATUS_INVALID_ARGUMENT, since a C string cannot carry one), must not overlap
 * `dst` (STRFENCE_STATUS_INVALID_ARGUMENT), and must outlive the writer until
 * `strfence_cstr_writer_finish`. `dst_len` is the byte length of `dst`; `suffix_len`
 * is the byte length of `suffix`.
 */
StrfenceStatus strfence_cstr_writer_init_with_suffix(
    StrfenceCStrWriter *writer,
    uint8_t *dst,
    size_t dst_len,
    bool nul_sanitized,
    const uint8_t *suffix,
    size_t suffix_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);
/** Returns in `*out` the total byte capacity of `writer`, the `dst_len` passed to
 * `strfence_cstr_writer_init`, including the reserved trailing `\0`. */
StrfenceStatus strfence_cstr_writer_capacity(const StrfenceCStrWriter *writer, size_t *out);
/** Returns the payload capacity (`dst_len - 1`) of `writer` in `*out`; a suffix passed to
 * `strfence_cstr_writer_init_with_suffix` is carved out of it only once output overflows. */
StrfenceStatus strfence_cstr_writer_payload_capacity(const StrfenceCStrWriter *writer, size_t *out);
/** Returns in `*out` the payload bytes written so far, excluding the trailing `\0`. */
StrfenceStatus strfence_cstr_writer_written_bytes(const StrfenceCStrWriter *writer, size_t *out);
/** Returns in `*out` the raw input bytes represented by the payload written so far. */
StrfenceStatus strfence_cstr_writer_retained_raw_bytes(const StrfenceCStrWriter *writer, size_t *out);
/** Returns in `*out` the total raw bytes passed to `writer`, including dropped bytes. */
StrfenceStatus strfence_cstr_writer_original_len(const StrfenceCStrWriter *writer, size_t *out);
/**
 * Returns in `*out` whether payload capacity or an interior `\0` has truncated `writer`.
 * Only the `nul_sanitized = false` policy stops at an interior `\0`, and that stop counts
 * as truncation; under `nul_sanitized = true` a `\0` is replaced with U+FFFD and reported
 * by `strfence_cstr_writer_had_nul` alone, so there only payload capacity truncates.
 */
StrfenceStatus strfence_cstr_writer_was_truncated(const StrfenceCStrWriter *writer, bool *out);
/** Returns in `*out` whether an interior `\0` has stopped `writer` (`nul_sanitized = false`) or
 * whether the output retained so far contains a U+FFFD that replaced one
 * (`nul_sanitized = true`); the latter returns to false when making room for the truncation
 * suffix drops the only replacement. */
StrfenceStatus strfence_cstr_writer_had_nul(const StrfenceCStrWriter *writer, bool *out);
/**
 * Validates `input` as strict UTF-8 completely (`input_len` is its byte length), then writes it
 * into the C-FFI `writer` under its NUL policy. A failed validation or an `input` that overlaps
 * `dst` (STRFENCE_STATUS_INVALID_ARGUMENT) leaves `writer` untouched.
 */
StrfenceStatus strfence_cstr_writer_write(
    StrfenceCStrWriter *writer,
    const uint8_t *input,
    size_t input_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);
/** Writes the truncation suffix when payload capacity truncated the input, then the trailing
 * `\0` when `dst_len > 0`; `written_bytes` excludes the `\0` and includes an applied suffix,
 * which `retained_raw_bytes` and `dropped_bytes` do not. `writer` must not be used again before
 * a new init; its storage may be reused. */
StrfenceStatus strfence_cstr_writer_finish(StrfenceCStrWriter *writer, StrfenceBoundedCStrResult *out_result);

/** Byte size of an in-place `StrfenceBoundedWriter` (<= STRFENCE_WRITER_SIZE). */
size_t strfence_bounded_writer_sizeof(void);
/** Required alignment of an in-place `StrfenceBoundedWriter` (<= STRFENCE_WRITER_ALIGN). */
size_t strfence_bounded_writer_alignof(void);
/**
 * Initializes a bounded UTF-8 writer with an optional truncation `suffix` (appended only once
 * output overflows `dst_len`). Pass a valid non-null pointer such as `(const uint8_t *)""`
 * with `suffix_len == 0` for no suffix. `suffix` must be strict UTF-8
 * (STRFENCE_STATUS_INVALID_UTF8 otherwise), must not overlap `dst`
 * (STRFENCE_STATUS_INVALID_ARGUMENT), and, like `dst`, must stay valid and unmodified until
 * `strfence_bounded_writer_finish`. `dst_len` is the byte length of `dst`; `suffix_len` is the
 * byte length of `suffix`.
 */
StrfenceStatus strfence_bounded_writer_init(
    StrfenceBoundedWriter *writer,
    uint8_t *dst,
    size_t dst_len,
    const uint8_t *suffix,
    size_t suffix_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);
/** Returns the `dst_len` passed to `strfence_bounded_writer_init`; the suffix is reserved only once output overflows. */
StrfenceStatus strfence_bounded_writer_capacity(const StrfenceBoundedWriter *writer, size_t *out);
/** Returns in `*out` the total raw bytes passed to `writer`, including dropped bytes. */
StrfenceStatus strfence_bounded_writer_original_len(const StrfenceBoundedWriter *writer, size_t *out);
/** Returns in `*out` whether formatted output has exceeded the writer capacity. */
StrfenceStatus strfence_bounded_writer_was_truncated(const StrfenceBoundedWriter *writer, bool *out);
/**
 * Validates `input` as strict UTF-8 completely (`input_len` is its byte length), then writes it
 * into the bounded `writer`. A failed validation or an `input` that overlaps `dst`
 * (STRFENCE_STATUS_INVALID_ARGUMENT) leaves `writer` untouched.
 */
StrfenceStatus strfence_bounded_writer_write(
    StrfenceBoundedWriter *writer,
    const uint8_t *input,
    size_t input_len,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);
/** Finalizes `writer`, appending the suffix when applicable, and reports the summary to
 * `out_result`. `writer` must not be used again before a new init; its storage may be reused. */
StrfenceStatus strfence_bounded_writer_finish(StrfenceBoundedWriter *writer, StrfenceBoundedWriteResult *out_result);

/* -------------------------------------------------------------------------- */
/* Display Hygiene                                                            */
/* -------------------------------------------------------------------------- */

/**
 * Validates the whole of `input` (see the Validation contract) and writes `true` to
 * `*out_found` when it contains any of the 12 Unicode bidirectional formatting, override,
 * isolate, and mark controls covered by Trojan Source (`CVE-2021-42574`). `input_len` is UTF-8
 * bytes.
 */
StrfenceStatus strfence_hygiene_contains_bidi_control(
    const uint8_t *input,
    size_t input_len,
    bool *out_found,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and fills `out_match` with the
 * byte offset and code point of the first Unicode bidirectional control, or with `found = false`
 * (all other fields zero) when there is none. `input_len` is UTF-8 bytes.
 */
StrfenceStatus strfence_hygiene_first_bidi_control(
    const uint8_t *input,
    size_t input_len,
    StrfenceHygieneMatch *out_match,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and writes `true` to
 * `*out_found` when it contains an unsafe display control: a C0 control other than `\t`, `\n`,
 * and `\r` (including `\0` and ESC `\x1b`), ASCII DEL (`\x7f`), a C1 control
 * (`U+0080..=U+009F`), or a bidirectional control. `input_len` is UTF-8 bytes.
 */
StrfenceStatus strfence_hygiene_contains_unsafe_display_control(
    const uint8_t *input,
    size_t input_len,
    bool *out_found,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and fills `out_match` with the
 * first unsafe display control (the class of `strfence_hygiene_contains_unsafe_display_control`),
 * or with `found = false` when all of `input` is safe for plain display. `input_len` is UTF-8
 * bytes.
 */
StrfenceStatus strfence_hygiene_first_unsafe_display_control(
    const uint8_t *input,
    size_t input_len,
    StrfenceHygieneMatch *out_match,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and writes `true` to
 * `*out_found` when it contains `U+2028` (line separator) or `U+2029` (paragraph separator).
 * `input_len` is UTF-8 bytes.
 */
StrfenceStatus strfence_hygiene_contains_line_separator_control(
    const uint8_t *input,
    size_t input_len,
    bool *out_found,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and fills `out_match` with the
 * first `U+2028`/`U+2029` separator, or with `found = false` when there is none. `input_len`
 * is UTF-8 bytes.
 */
StrfenceStatus strfence_hygiene_first_line_separator_control(
    const uint8_t *input,
    size_t input_len,
    StrfenceHygieneMatch *out_match,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and writes `true` to
 * `*out_found` when it contains a bare carriage return (a `\r` not followed by `\n`).
 * `input_len` is UTF-8 bytes.
 */
StrfenceStatus strfence_hygiene_contains_bare_cr(
    const uint8_t *input,
    size_t input_len,
    bool *out_found,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/**
 * Validates the whole of `input` (see the Validation contract) and fills `out_match` with the
 * byte offset and code point (`\r`) of the first bare carriage return, or with `found = false`
 * when there is none. `input_len` is UTF-8 bytes.
 */
StrfenceStatus strfence_hygiene_first_bare_cr(
    const uint8_t *input,
    size_t input_len,
    StrfenceHygieneMatch *out_match,
    StrfenceUtf8Error *out_error /* optional, may be NULL */
);

/*
 * Per-scalar hygiene. Each predicate classifies one Unicode scalar value given as a code
 * point, without encoding it into a scratch buffer, and mirrors the function of the same
 * name in `strfence::hygiene`. A code point that is not a Unicode scalar value
 * (0xD800..=0xDFFF or above 0x10FFFF) returns STRFENCE_STATUS_INVALID_ARGUMENT instead of
 * reporting `false`. The table getters write `min(cap, N)` code points to `out` and always
 * the full table length N to `out_len`; `out` may be NULL only when `cap == 0`, which turns
 * the call into a length query. None of them allocate.
 */

/**
 * Mirrors `strfence::hygiene::is_bidi_control`: writes `true` to `out` when `codepoint` is
 * one of the 12 bidirectional controls covered by Trojan Source (`CVE-2021-42574`).
 */
StrfenceStatus strfence_hygiene_is_bidi_control(uint32_t codepoint, bool *out);

/**
 * Mirrors `strfence::hygiene::is_unsafe_display_control`: writes `true` to `out` when
 * `codepoint` is a C0 control other than `\t`, `\n`, and `\r`, ASCII DEL (`\x7f`), a C1
 * control (`U+0080..=U+009F`), or a bidirectional control.
 */
StrfenceStatus strfence_hygiene_is_unsafe_display_control(uint32_t codepoint, bool *out);

/**
 * Mirrors `strfence::hygiene::is_line_separator_control`: writes `true` to `out` when
 * `codepoint` is `U+2028` (line separator) or `U+2029` (paragraph separator).
 */
StrfenceStatus strfence_hygiene_is_line_separator_control(uint32_t codepoint, bool *out);

/**
 * Mirrors `strfence::hygiene::BIDI_CONTROLS` (12 code points). Writes `min(cap, 12)` of
 * them to `out` as code points and `12` to `out_len`. `out` must be aligned for `uint32_t`
 * when `cap > 0`; a misaligned `out` returns STRFENCE_STATUS_INVALID_ARGUMENT. `out_len`
 * counts code points: it always reports the full table length, whatever `cap` is.
 */
StrfenceStatus strfence_hygiene_bidi_controls(uint32_t *out, size_t cap, size_t *out_len);

/**
 * Mirrors `strfence::hygiene::LINE_SEPARATOR_CONTROLS` (`U+2028`, `U+2029`). Writes
 * `min(cap, 2)` of them to `out` as code points and `2` to `out_len`; the same `out`,
 * `cap`, and alignment rules as `strfence_hygiene_bidi_controls` apply. `out_len`
 * counts code points: it always reports the full table length, whatever `cap` is.
 */
StrfenceStatus strfence_hygiene_line_separator_controls(uint32_t *out, size_t cap, size_t *out_len);

#ifdef __cplusplus
}
#endif

#endif /* STRFENCE_H */

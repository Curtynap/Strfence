# How Strfence handles byte limits

The crate exposes two operations on UTF-8. Truncation returns the longest
prefix that fits. Chunking preserves the entire input by taking successive
prefixes. Both use Unicode scalar boundaries and preserve the original bytes.
The core is dependency-free, uses `#![no_std]` and forbids unsafe code. The
minimum Rust version is 1.85 (edition 2024).

## Complete input

| Operation | String | Byte slice | Successful result |
| --- | --- | --- | --- |
| Truncate | `truncate_str` | `truncate_utf8` | `ClampResult` with a borrowed prefix and original byte count |
| Chunk | `chunk_str` | `chunk_utf8` | `Chunks` iterator over borrowed slices |

Both chunk constructors reject zero first. For raw bytes, `chunk_utf8`
then uses `core::str::from_utf8` once, preserving the input-relative error.
With a limit below four, the constructors scan the characters before
returning the iterator. A character that cannot fit produces
`ChunkError::CharacterTooWide` with the byte offset, required width and
limit. With four or more bytes every scalar fits, so constructing a
`Chunks` iterator from a string takes constant time.

The iterator keeps a slice of the remaining input and the limit. Each
`next()` uses `floor_char_boundary` to choose the largest prefix that fits,
then advances by exactly the number of bytes it returned. Preflight
guarantees progress. No copies or allocations are needed. With `café!`
and a four-byte budget, the first slice ends at byte 3 and the next slice
starts at that same offset. Empty input yields no chunks.

## Truncation and validation

`clamp_str` and `clamp_utf8` are aliases of `truncate_str` and
`truncate_utf8`. The suffix and scalar-count helpers have both spellings too
(`clamp_str_for_suffix` / `truncate_str_for_suffix`, `clamp_utf8_chars` /
`truncate_utf8_chars`, and so on). For an already valid string, computing a cutoff takes
constant time. Starting at the requested offset or the end of the string,
`floor_char_boundary` backs up at most three bytes. Raw bytes also require
whole-input validation.

- Validate the full slice as strict UTF-8, including bytes beyond the cap and
  input passed with a zero cap. Full-slice caps delegate directly to
  `core::str::from_utf8`; in optimized and test builds (`not(debug_assertions)`
  or `test`), truncating caps validate the retained prefix with
  `core::str::from_utf8` and validate the discarded tail with a safe,
  vectorizable UTF-8 pass with 2 KiB early-error
  checkpoints. For large truncating slices (`>= 64 KiB` with a non-empty
  retained prefix up to `4 KiB`), the retained prefix is validated first so
  early malformed UTF-8 exits immediately without scanning the discarded tail.
  Conclusive prefix errors (`error_len().is_some()`) return directly, while
  incomplete sequences straddling the split boundary or malformed tails
  delegate to `core::str::from_utf8` on the full slice so the returned standard
  `core::str::Utf8Error` preserves the exact input-relative offset and error
  length. Non-test debug builds delegate directly to `core::str::from_utf8` to
  keep from-scratch debug compile latency minimal while preserving identical
  semantics.
- For valid input, return the longest prefix that fits the byte cap and ends
  at a Unicode scalar boundary. A zero cap returns empty text. A cap at least
  as large as the input length retains all of the text.
- The result borrows the original bytes. It implements `Clone`, `Copy`, `Debug`,
  `PartialEq`, `Eq`, `Hash`, `AsRef<str>`, `AsRef<[u8]>` and
  `core::fmt::Display`. The `const fn` accessors are `text()`,
  `original_len()`, `was_truncated()`, and `dropped_bytes()`. The call uses safe
  Rust and requires no heap allocation, payload copying, or input padding.
- Preserve the bytes of all retained scalars, including control and
  bidirectional characters. The prefix may split a grapheme cluster. Callers
  needing explicit checks for Trojan Source bidirectional controls
  (`CVE-2021-42574`) or terminal control characters can opt into
  `strfence::hygiene`.
- `clamp_str_for_suffix` and `clamp_utf8_for_suffix` reserve `suffix_bytes` only
  when truncation occurs; and `clamp_str_chars` / `clamp_str_chars_for_suffix`
  bound Unicode scalar count in a single pass. `clamp_utf8_chars` and
  `clamp_utf8_chars_for_suffix` do the same for raw bytes and validate the whole
  slice, as `clamp_utf8` does.
- `floor_char_boundary_utf8` is `floor_char_boundary` for bytes that the caller
  has already validated. It never panics, but on malformed input the offset it
  returns may not be a boundary.
- For human-readable line- and word-boundary previews, `strfence::preview`
  provides single-pass `O(max_bytes)` LF/CRLF whole-line clamping
  (`clamp_str_lines`, `clamp_str_lines_for_suffix`, `clamp_utf8_lines`,
  `clamp_utf8_lines_for_suffix`) that backs up before `\r` when a cap lands
  between `\r` and `\n` (preventing orphan bare `\r`), combined line-count and
  byte-count capping (`clamp_str_max_lines`, `clamp_utf8_max_lines`, and their
  `*_for_suffix` forms, which reserve the suffix when either cap truncates), and
  Unicode-whitespace word-boundary clamping (`clamp_str_words`,
  `clamp_str_words_for_suffix`, `clamp_utf8_words`,
  `clamp_utf8_words_for_suffix`) with clean `floor_char_boundary` fallback for
  oversized tokens. All `clamp_utf8_*` entrypoints validate the full slice via
  `clamp_utf8(input, max_bytes.saturating_add(4))` so the lookahead scalar
  after `max_bytes` is directly inspectable while reusing Strfence's SIMD tail
  validator and matching `core::str::from_utf8` errors verbatim.
- For Markdown, `strfence::markdown` clamps to one preview (`clamp_str_markdown`,
  `clamp_utf8_markdown`, and their `*_for_suffix` forms) or splits a document into
  chunks (`chunk_str_markdown`, `chunk_utf8_markdown`). One forward scanner tracks
  block quotes, lists, paragraphs, indented code, fences and HTML blocks under
  the CommonMark rules, in fixed storage for up to 32 nested containers. It
  prefers the last block boundary that fills at least half of the budget, then
  the last line end, then a word or scalar inside a long paragraph. A
  `MarkdownPiece` or `MarkdownChunk` borrows its `body()` from the input. Its
  `Display` and `write_into` output adds what the cut needs: a closing fence, and
  for a chunk the reopened fence with its info string and the list markers and
  `>` in front of it. A chunk that starts inside a list item compares how its text
  reads with and without the item, and repeats the marker only if they differ.
  `rendered_len()` includes those bytes and never exceeds the budget. Input that fits is returned unchanged, even with an open fence.
  Chunking checks the whole input when it is called, so every error comes before
  the first chunk. An eighth of each chunk is left for the document's own text, so a
  hostile fence cannot multiply the output. `clamp_str_markdown` reads only the
  bytes near the budget, and chunking takes time proportional to the input.
- The `json`, `url`, `xml` and `csv` modules and the writers of `stream_encode`
  share one private engine, `src/encode.rs`. A format is a table of what each of
  the 256 bytes turns into, and the same lengths as arithmetic without branches.
  The engine adds up these lengths for 32 bytes at once, which compilers turn into
  vector instructions, and for the last bytes in steps of 8, 4, 2 and 1 with the
  table. A clamp takes as many of these steps as fit, goes back over the bytes
  that the suffix needs, and never looks at input past the budget. Writing into a
  slice copies a block without escapes as it is. For any other block it stores
  eight bytes from the table for every byte of input, in a small buffer on the
  stack where the next byte overwrites what is too much, so no step depends on
  where the escapes are. CSV marks the bytes that need quotes around the field in
  its table, and the first one takes the room for both quotes.
- For RFC 8259 JSON-escaped budgets, `strfence::json` computes the exact
  tightest UTF-8 prefix fitting `max_escaped_bytes` in a single
  `O(max_escaped_bytes)` pass (with optional suffix reservation) and streams
  escaped output directly into `core::fmt::Write` or `&mut [u8]`.
- For RFC 4180 CSV field budgets, `strfence::csv` provides quoting detection
  (`needs_csv_quoting`), saturating encoded-length measurement
  (`csv_field_len`), single-pass `O(max_encoded_bytes)` clamping
  (`clamp_str_csv_field`, `clamp_str_csv_field_for_suffix`,
  `clamp_utf8_csv_field`, `clamp_utf8_csv_field_for_suffix`), and
  zero-allocation writers (`write_csv_field`, `write_csv_field_into`). Fields
  containing `,`, `"`, `\r`, or `\n` transition to surrounding `"..."` quotes
  (+2 bytes) and double each internal `"` to `""`; if a trigger character would
  push the field past `max_encoded_bytes`, clamping stops before the trigger
  and keeps the prefix unquoted. Because `encoded_len >= raw_len`, raw-byte
  entrypoints delegate to `clamp_utf8(input, max_encoded_bytes)` for SIMD tail
  validation and exact `Utf8Error` parity.
- For RFC 3986 percent-encoded URL budgets, `strfence::url` provides saturating
  measurement (`percent_encoded_len`), single-pass
  `O(max_encoded_bytes)` clamping (`clamp_str_percent_encoded`,
  `clamp_str_percent_encoded_for_suffix`, `clamp_utf8_percent_encoded`,
  `clamp_utf8_percent_encoded_for_suffix`), and zero-allocation encoders
  (`write_percent_encoded`, `write_percent_encoded_into`). Unreserved bytes
  (`A-Za-z0-9-._~`) pass through verbatim (1 byte) while all other bytes expand
  to uppercase `%XX` (3 bytes; 2/3/4-byte UTF-8 scalars expand to 6/9/12 bytes
  and are never split). Because `encoded_len >= raw_len`, raw-byte entrypoints
  delegate to `clamp_utf8(input, max_encoded_bytes)` to reuse Strfence's SIMD
  tail validator and preserve exact `core::str::from_utf8` error offsets.
- For XML 1.0 and HTML4/HTML5 escaped budgets, `strfence::xml` provides
  saturating length measurement (`xml_escaped_len`), single-pass
  `O(max_escaped_bytes)` clamping (`clamp_str_xml_escaped`,
  `clamp_str_xml_escaped_for_suffix`, `clamp_utf8_xml_escaped`,
  `clamp_utf8_xml_escaped_for_suffix`), and zero-allocation writers
  (`write_xml_escaped`, `write_xml_escaped_into`). It escapes `&` (`&amp;`),
  `<` (`&lt;`), `>` (`&gt;`), `"` (`&quot;`), and `'` (`&#39;`) without ever
  half-emitting an entity reference or splitting a UTF-8 scalar, and delegates
  raw-byte entrypoints to `clamp_utf8(input, max_escaped_bytes)` (since
  `escaped_len >= raw_len`) for SIMD tail validation and exact `Utf8Error`
  parity.
- For C-FFI diagnostic buffers, `strfence::cstr` provides both NUL-fenced
  truncation (`clamp_str_until_nul`, `clamp_utf8_until_nul`,
  `write_cstr_prefix`) and `\0`-to-U+FFFD sanitization within a strict byte cap
  (`clamp_str_nul_sanitized`, `clamp_utf8_nul_sanitized`, `write_nul_sanitized`,
  `write_nul_sanitized_fmt`). The NUL-fenced planners
  `clamp_str_until_nul_plan` and `clamp_utf8_until_nul_plan` return an
  `UntilNulPlan` that also says why the prefix ended: `stopped_at_nul()` is
  exactly the `write_cstr_prefix` rule `input.as_bytes().get(text().len()) ==
  Some(&0)`, so a `\0` sitting exactly at the cap counts as a NUL stop. The
  `*_for_suffix` planners, `write_cstr_prefix_for_suffix`, and
  `BoundedCStrWriter::*_with_suffix` reserve `suffix_bytes` of the budget only
  when the byte cap truncated the prefix; a prefix an interior `\0` stopped is
  the complete C string and is never shortened for a marker. `written_bytes()`
  counts an applied suffix while `retained_prefix_bytes()` and
  `dropped_bytes()` describe the input alone, and a suffix longer than the
  payload cap leaves an empty prefix and is omitted, exactly as
  `BoundedWriter::finish` does.
- For UTF-16 code-unit budgets (LSP, JavaScript, JVM, Win32, SQL),
  `strfence::utf16` provides zero-allocation measurement (`utf16_len`, using a
  64-byte chunked ASCII fast path and branchless lead-byte counting),
  single-pass `O(max_units)` clamping (`clamp_str_utf16`,
  `clamp_str_utf16_for_suffix`) that never splits a UTF-8 scalar or a UTF-16
  surrogate pair, and full-slice raw-byte entrypoints (`clamp_utf8_utf16`,
  `clamp_utf8_utf16_for_suffix`). The raw-byte functions delegate to
  `clamp_utf8(input, max_units.saturating_mul(3))` — exploiting the tight
  3 UTF-8 bytes per UTF-16 code unit upper bound (achieved by 3-byte BMP
  scalars) — so huge inputs reuse the SIMD tail validator while preserving exact
  `core::str::from_utf8` error offsets.
- For zero-allocation formatted previews into caller-owned buffers,
  `strfence::writer::BoundedWriter<'buf, 'suf>` implements infallible
  `core::fmt::Write` (`new` and `with_suffix`), writing only complete Unicode
  scalars into `&mut [u8]`, treating empty writes at exact capacity as no-ops,
  tracking saturating `original_len()` across all calls, backing off buffered
  UTF-8 on scalar boundaries when a truncation suffix is configured and output
  overflows, and finalizing a borrowed `BoundedWriteResult<'buf>` with
  metadata-only `Debug`.
- For zero-allocation streaming encoded and C-FFI formatting directly into
  caller-owned buffers, `strfence::stream_encode` provides four infallible
  `core::fmt::Write` adapters — `BoundedJsonWriter`, `BoundedUrlWriter`,
  `BoundedXmlWriter`, and `BoundedCStrWriter` (`until_nul` and
  `nul_sanitized` policies) — that enforce UTF-8 scalar boundaries and wire/FFI
  escape atomicity incrementally across arbitrary `write_str` calls, treat
  empty writes at exact capacity as no-ops, track saturating `original_len()`,
  guarantee trailing `\0` termination on non-empty C-FFI buffers, match
  single-shot `json`/`url`/`xml`/`cstr` writers byte-for-byte, and emit
  metadata-only `Debug`.
- All four writers take an optional truncation suffix (`with_suffix`, or
  `until_nul_with_suffix` and `nul_sanitized_with_suffix` on
  `BoundedCStrWriter`). They share one private cursor that reserves the suffix
  only once output overflows: it then restores a mark of the last scalar,
  escape, or U+FFFD boundary within the capacity minus `suffix.len()`.
  `finish()` appends the suffix, before the `\0` for C strings, when capacity
  truncated the input and the suffix fits; a longer suffix is omitted and leaves
  the retained output empty. The suffix is copied as it is, not encoded, so the
  caller passes text that is already valid in the target format.
  `written_bytes()` includes the suffix. `retained_raw_bytes()` and
  `dropped_bytes()` do not, and `suffix_applied()` reports the outcome. An
  interior `\0` that stops an `until_nul` writer never gains a suffix.

## Live streams

`stream::StreamChunker` uses a caller-supplied buffer of at least four
bytes and a fixed amount of state. It validates at most a chunk at a time.
Up to three bytes of a split scalar wait for the next push. The callback
borrows the output only during delivery, so a caller can reuse the same
buffer for an arbitrarily long sequence of chunks within the `u64` byte
counter. A push that would overflow the counter fails before processing.

A full chunk is delivered immediately. If the next complete character
would exceed the cap, the pending chunk is delivered first. A flush
delivers only complete text and retains any partial scalar. Successful
completion emits the last nonempty chunk and closes the stream.

Errors are permanent. After invalid input or an incomplete ending,
`recover()` can take the valid pending text once. For a four-byte cap
and `b"abcdefghij\xff"`, the callback receives `abcd` and `efgh` before
the error at offset 10. Recovery returns `ij`. A caller that needs to
reject the entire input before emitting anything should use `chunk_utf8`
on the complete byte slice instead.

### Validation, single previews, writers and readers

- **`Utf8StreamValidator`** maintains a 3-byte carry buffer and a `u64` byte
  offset, validates complete chunk interiors using Strfence's SIMD-accelerated
  tail validator, fails fast as soon as an ill-formed byte sequence becomes
  provable (including immediately-invalid prefixes such as `0xE0 0x80` or
  `0xED 0xA0` at chunk boundaries), latches errors fail-closed, and reports the
  exact `StreamUtf8Error` (`valid_up_to: u64`, `error_len: Option<u8>`) matching
  `core::str::from_utf8` on the concatenated stream.
- **`StreamClamper<'buf, 'suf>`** borrows a caller-supplied `&'buf mut [u8]` prefix
  buffer, copies only the leading bytes that fit plus a single `first_dropped_byte`
  sentinel, and backs off at most 3 bytes on `finish()` to guarantee a valid
  scalar boundary in `O(prefix_buf.len())` memory with zero heap allocation.
  `with_suffix` marks a truncated prefix under the same rule as the writers
  above. The boundary step is public as `stream::clamp_prefix_end`, which the
  Python binding uses for its own capture buffer.
- **`ChunkWriter<'buf, F>`** (behind the opt-in `std` Cargo feature, off by
  default) wraps `StreamChunker<'buf>` via internal `no_std` fallible push,
  flush, and finish helpers to implement `std::io::Write` (`write`,
  `write_all`, `flush`) with explicit `finish()` and one-time `recover()`,
  using only the caller-supplied `&mut [u8]` buffer (`>= 4` bytes). It maps
  `StreamUtf8Error` to `ErrorKind::InvalidData`, `OffsetOverflow` to
  `ErrorKind::InvalidInput`, and `Finished` to `ErrorKind::Other`; halts
  immediately on sink `io::Error` and latches failure fail-closed (overriding
  `write_all` and remapping `Interrupted` to `Other` on subsequent calls so
  `io::copy` and `write_all` never loop or duplicate chunks); and uses
  metadata-only `Debug`.
- **`clamp_reader` and `read_utf8_stream`** (behind the opt-in `std` Cargo
  feature, off by default) wrap `std::io::Read` in 8 KiB stack chunks with
  `Interrupted` retries, exact `max_input_bytes + 1` limit probing, fallible
  lazy `try_reserve_exact` (falling back to exact-chunk reservation if geometric
  doubling fails), and fail-fast per-chunk UTF-8 rejection. Callers that need
  chunk-independent `InputLimitExceeded`-before-UTF-8 precedence should enforce
  their raw byte ceiling before validating or drive `Utf8StreamValidator`
  directly.

## Language bindings (`bindings/c/` and `bindings/python/`)

The packaged core crate (`src/`) remains `#![no_std]`,
`#![forbid(unsafe_code)]`, and dependency-free. Language bindings live in
standalone wrapper crates under `bindings/` (`publish = false`):

- **`bindings/c/` (`strfence-ffi`):** Zero-dependency `cdylib`/`staticlib`/`rlib`
  wrapper exposing C99/C11 entrypoints in `bindings/c/include/strfence.h`. All
  `unsafe` pointer manipulation is isolated in `bindings/c/src/lib.rs`, which
  validates non-null pointers even for zero-length slices, rejects byte lengths
  above `PTRDIFF_MAX` (`isize::MAX`) or address-space wraparound, rejects
  overlapping ranges (`dst` and `input` on `*_write_*` calls, a pushed chunk or
  written input and the buffer that the handle still borrows, a `dst` and the
  `input` that a Markdown chunker borrows, and a suffix and its constructor's
  buffer) before it forms a reference to either, zeroes optional
  out-parameters (`out_error`, `out_status`) on entry, guards every
  `extern "C"` boundary against panics (`STRFENCE_STATUS_INTERNAL_ERROR`), and
  exposes stack-allocated `StrfenceChunkCursor` iteration alongside opaque
  stream handles (`StrfenceUtf8Validator`, `StrfenceStreamClamper`,
  `StrfenceStreamChunker`) and incremental encoded writers
  (`StrfenceJsonWriter`, `StrfenceUrlWriter`, `StrfenceXmlWriter`,
  `StrfenceCStrWriter`, `StrfenceBoundedWriter`) with safe `*_free(NULL)`
  no-ops. Every handle and writer also has a heap-free in-place constructor
  (`strfence_*_init`) that builds it directly inside storage declared with the
  `STRFENCE_*_STORAGE(name)` macros and borrows a caller-provided working
  buffer. Such a streaming handle is released with `*_deinit` instead of
  `*_free`; a writer needs no release, and every call on it after `*_finish`
  returns `STRFENCE_STATUS_STREAM_FINISHED`. The `*_with_suffix` constructors of
  the clamper and the encoded writers apply the core's truncation-suffix rule;
  `retained_len` and `written_bytes` then include the suffix, and
  `retained_prefix_bytes` and `retained_raw_bytes` do not. The
  `STRFENCE_*_SIZE`/`_ALIGN` constants are target-independent upper bounds with
  `strfence_*_sizeof()`/`alignof()` reporting exact values.
  `strfence_floor_char_boundary` and `strfence_clamp_chars*` mirror the
  core scalar-boundary helpers. `strfence_markdown_clamp*` plans a Markdown
  preview, `strfence_markdown_write_into*` writes it with its closing fence, and
  `StrfenceMarkdownChunker` writes one rendered chunk per call. This handle
  exists only in place, borrows `input`, never allocates, and needs no release.
  A `dst` too short for the next chunk returns
  `STRFENCE_STATUS_BUFFER_TOO_SMALL` and does not advance it.
  Every `(input, input_len)` entry point
  validates the whole buffer first (`O(input_len)`, the header's Validation
  contract), except that `strfence_chunk_utf8_init` and
  `strfence_markdown_chunker_init` reject a zero limit before validating, as the
  core does; the byte-level `*_trusted` variants
  (`strfence_truncate_utf8_trusted`,
  `strfence_clamp_utf8_for_suffix_trusted`,
  `strfence_floor_char_boundary_trusted`, `strfence_clamp_chars_trusted`,
  `strfence_clamp_chars_for_suffix_trusted`, and
  `strfence_cstr_clamp_until_nul_trusted`) skip that for runtimes that
  already guarantee UTF-8, never return `STRFENCE_STATUS_INVALID_UTF8`, and
  stay in bounds on arbitrary bytes because they never build a `&str`. The
  encoded, preview, `markdown`, `utf16`, `chunk`, and `nul_sanitized` entry points
  have no such form. The NUL-fenced family also exposes the stop reason and a
  truncation marker: `StrfenceUntilNulPlan` through
  `strfence_cstr_clamp_until_nul_plan` and
  `strfence_cstr_clamp_until_nul_for_suffix` (`stopped_at_nul` keeps the
  `write_cstr_prefix` rule, and the suffix is reserved only after a byte-cap
  stop), `strfence_cstr_write_prefix_for_suffix`, and
  `strfence_cstr_writer_init_with_suffix`; the suffix must be strict UTF-8,
  NUL-free, and disjoint from `dst`, and `written_bytes` includes an applied
  suffix while `retained_prefix_bytes`/`retained_raw_bytes` and `dropped_bytes`
  exclude it. `dev/install_c_bindings.py` installs the
  header and static library with pkg-config (`strfence.pc`) and CMake
  (`strfenceConfig.cmake`, imported target `strfence::strfence`) metadata,
  and `--verify` builds and runs the C smoke test as a consumer through each of
  the two tools that is on `PATH`. The library does no locking: the caller
  serialises all calls on one handle, including those taking a `const` pointer.
- **`bindings/python/` (`strfence-py`):** PyO3 (`0.29.3`, locked) `cdylib`/`rlib`
  wrapper exposing the `strfence` Python package (`strfence._strfence` plus
  submodules `markdown`, `preview`, `utf16`, `json`, `csv`, `url`, `xml`, `cstr`,
  `hygiene`, `writer`, and `io`, with `.pyi` stubs and `py.typed`). It
  accepts `str` (via PEP 393 ASCII/UTF-8 fast paths) and 1D C-contiguous
  byte buffers (`bytes`, `bytearray`, `memoryview`, `array.array('B')`);
  the byte-stream classes take byte buffers only. For inputs of 2 KiB and more it
  releases the GIL (`py.detach`) across validation, clamping, writing, and
  streaming pushes. CPython's ASCII flag saves scanning an ASCII `str`.
  `bindings/python/src/cut.rs` cuts any other long `str` by the characters that
  CPython stores and counts their UTF-8 length, so only the start that a clamp can
  use is encoded, and nothing for `truncate` and `truncate_chars`.
  `str`, `bytes`, and a `memoryview` of `bytes` are read in place; only `chunk()`
  and `chunk_markdown()`, whose iterators outlive the call, copy a `memoryview`.
  Every other exporter can be rewritten by another thread meanwhile, so
  `bindings/python/src/input.rs` copies it into private memory and validates only
  the copy; no unchecked `&str` is ever built over memory that Python code can
  still write. The binding retains large immutable `bytes` prefixes without copying
  (`BYTES_BORROW_THRESHOLD = 4096`), exposes zero-copy `.slice(buf)`
  `memoryview` slicing, rejects unpaired UTF-16 surrogates with a
  payload-free `UnicodeEncodeError` (empty `.object`) and invalid UTF-8 with
  `StrfenceUtf8Error`, emits metadata-only `__repr__` strings across all
  wrapper types, and provides pull-based streaming (`Utf8StreamValidator`,
  `StreamClamper`, `StreamChunker`) to avoid per-chunk Python callback GIL
  roundtrips. `StreamChunker` and `chunk()` take a per-call `output="bytes"`
  to emit undecoded `bytes`; `StreamChunker(max_bytes, buffer=bytearray(...))`
  and the matching `ChunkWriter` parameter borrow the first `max_bytes` bytes
  of a caller's `bytearray` as the chunker's scratch buffer under a held
  buffer export (the export keeps the storage alive and forbids resizing, so
  the `'static` borrow stays valid until the chunker is dropped). A
  process-wide registry in `bindings/python/src/scratch.rs` records the lent
  ranges, so lending them twice, writing a `write_*` result into them, or passing
  them back as input raises `BufferError`, and a chunker whose scratch was
  overwritten with invalid UTF-8 fails with `BufferError` instead of emitting it;
  `floor_char_boundary` and `truncate_chars*`
  mirror the core scalar helpers; `strfence.markdown.chunk_markdown` returns
  an iterator that borrows the `str` or `bytes` it keeps alive, or its own copy
  of any other exporter; `strfence.writer` and the per-encoding
  submodules expose incremental writers (`JsonWriter`, `UrlWriter`,
  `XmlWriter`, `CStrWriter`, `BoundedWriter`), each with an optional `suffix`,
  whose `finish()` returns the encoded bytes plus
  `EncodedWriteResult`/`BoundedWriteResult`/`BoundedCStrResult` byte accounting;
  and `strfence.cstr` mirrors the NUL-fenced
  planners (`clamp_until_nul_plan`, `clamp_until_nul_for_suffix` returning
  `UntilNulPlan` with `stopped_at_nul`), `write_cstr_prefix_for_suffix`, and
  `CStrWriter(capacity, nul_sanitized=False, suffix="")`, where `end`,
  `dropped_bytes`, and `was_truncated` exclude an applied suffix while
  `written_bytes`, `text`, and `slice()` include it. `strfence.io` adapts any
  `read(n)`/`write(b)` object (`clamp_reader`, `read_utf8_stream`, and the
  file-like `ChunkWriter`) with bounded reads and an `InputLimitExceededError`
  guard. `read_utf8_stream` is the only lossy path and only by opt-in: its
  `errors` parameter defaults to the fail-fast strict validation, and any
  other stdlib handler decodes the bounded bytes through CPython's decoder.
  `dev/verify_wheel.py` installs a built wheel into a temporary directory and runs
  the suite against the installed package; the wheel carries `py.typed`, the stub,
  and both license files. Building from `bindings/python` needs the full checkout;
  the sdist bundles the core crate, so it builds on its own.

### Status and exception vocabulary

One vocabulary names every outcome across the three surfaces. The `status`
column of the shared test-vector file (`tests/support/strfence-vectors.tsv`)
uses the `strfence_status_name` strings, which `bindings/c/tests/ffi_tests.rs`
pins to the `StrfenceStatus` discriminants.

| Value | C enum | `strfence_status_name` | Origin | Python exception |
| --- | --- | --- | --- | --- |
| 0 | `STRFENCE_STATUS_OK` | `OK` | Core: every operation on success | none |
| 1 | `STRFENCE_STATUS_NULL_POINTER` | `NULL_POINTER` | C boundary only: the non-null pointer checks in `bindings/c/src/lib.rs` | no strfence class; the builtin `TypeError` or `BufferError` for the equivalent argument error |
| 2 | `STRFENCE_STATUS_LENGTH_OVERFLOW` | `LENGTH_OVERFLOW` | C boundary only: a length above `PTRDIFF_MAX` or wrapping the address space | no strfence class; the builtin `OverflowError` for the equivalent argument error |
| 3 | `STRFENCE_STATUS_INVALID_ARGUMENT` | `INVALID_ARGUMENT` | C boundary only: overlapping ranges (`dst` and `input`, input and a borrowed buffer, `dst` and a borrowed `input`, suffix and a constructor's buffer), misaligned out-pointers, invalid handle state | no strfence class; the builtin `ValueError` for the equivalent argument error |
| 4 | `STRFENCE_STATUS_INVALID_UTF8` | `INVALID_UTF8` | Core: `core::str::Utf8Error` and `StreamUtf8Error` through `ChunkError::InvalidUtf8`, `MarkdownChunkError::InvalidUtf8` and `StreamChunkError::InvalidUtf8` | `StrfenceUtf8Error(valid_up_to, error_len, chunks)`; `error_len` is `None` for an incomplete sequence |
| 5 | `STRFENCE_STATUS_ZERO_LIMIT` | `ZERO_LIMIT` | Core: `ChunkError::ZeroLimit` and `MarkdownChunkError::ZeroLimit` | `ZeroLimitError` |
| 6 | `STRFENCE_STATUS_CHARACTER_TOO_WIDE` | `CHARACTER_TOO_WIDE` | Core: `ChunkError::CharacterTooWide` | `CharacterTooWideError(offset, required, limit)` |
| 7 | `STRFENCE_STATUS_BUFFER_TOO_SMALL` | `BUFFER_TOO_SMALL` | Core: `StreamChunkError::BufferTooSmall { provided }` (a chunker buffer under 4 bytes); also `strfence_stream_clamper_copy` with `dst_len < retained_len`, which carries no payload, and `strfence_markdown_chunker_next` with `dst_len < rendered_len`, which fills `out_chunk` | `BufferTooSmallError(provided)` |
| 8 | `STRFENCE_STATUS_OFFSET_OVERFLOW` | `OFFSET_OVERFLOW` | Core-typed: `StreamChunkError::OffsetOverflow`, not realizable through any public API | the builtin `OverflowError` (no strfence class) |
| 9 | `STRFENCE_STATUS_STREAM_FINISHED` | `STREAM_FINISHED` | Core: `StreamChunkError::Finished`; the C finish-state checks on streaming handles and in-place writers | `StreamFinishedError` |
| 10 | `STRFENCE_STATUS_INTERNAL_ERROR` | `INTERNAL_ERROR` | C boundary only: the `ffi_guard` panic catch and unreachable handle states | no strfence class (the binding has no panic guard) |
| 11 | `STRFENCE_STATUS_LIMIT_TOO_SMALL` | `LIMIT_TOO_SMALL` | Core: `MarkdownChunkError::LimitTooSmall` | `LimitTooSmallError(offset, required, limit)` |
| — | — | — | Core: `StreamReadError::InputLimitExceeded` in the `std` readers; the C binding exposes no reader API, so it has no status | `InputLimitExceededError(max_input_bytes)` |

Values 1, 2, 3 and 10 exist only at the C boundary and can never be derived
from a core result; values 0, 4, 5, 6, 7, 8, 9 and 11 are core-derivable, and of
those 8 cannot be produced by any realizable input (only in-crate tests
reach it). The generator behind the shared test-vector file therefore emits
exactly seven statuses: `OK`, `INVALID_UTF8`, `ZERO_LIMIT`,
`CHARACTER_TOO_WIDE`, `BUFFER_TOO_SMALL`, `STREAM_FINISHED` and
`LIMIT_TOO_SMALL`. The exception
direction is not one-to-one in Python: `OverflowError` also reports argument
errors unrelated to value 8.

## Byte budgets in applications

The output cap limits the returned text before escaping or serialization.
Worst-case validation time is linear in the input length, even with a small or
zero cap. Callers choose the input size limit and handle invalid or truncated text. They own escaping for the
display and serialization for the destination.

The cap is a value supplied on each call. An editor, CI step, or separate
policy tool can choose it from file type, encoded input length, and destination
constraints. The clamp applies that byte budget to the borrowed text. A hard
budget in bits converts to whole bytes by rounding down before calling.
Operational budgets such as peak RSS and edit-response p95 belong to the
consumer's benchmark configuration.

## Example application

See the [compiler diagnostic guide](diagnostics.md) for runnable commands.
The Rust example ships with the crate. The Python helpers require a checkout.

The grouped Cargo preview command accepts a default cap and optional
`--capture-max-bytes CAPTURE BYTES` bindings. An editor or policy program can
supply the byte counts in its argument list. Each binding applies to every
occurrence of that input path. The caller owns the policy, including which
source locations must remain visible. The command saves each complete
selected diagnostic before applying its display cap.

On Windows the grouped command checks the identity of differently cased
spellings when binding a cap or fallback. Two distinct enrolled files can
receive different settings. Two spellings of the same file share the
setting. An option that matches no enrolled file, or a second option for
the same file within that spelling group, fails before the output directory
is created. Callers own the stability of the inputs from enrollment through
the final read. Ordinary exact spellings need no additional identity query.

The number on a saved field identifies its position within one group's output
directory. An editor that opens the field must carry that directory and capture
occurrence through the interaction. If the association is lost, select again
from the original capture. A successful source jump alone cannot identify the
failure that produced the field.

## Cargo diagnostic workflow and preview protocol

The Python 3 helpers under `dev/` select a complete compiler diagnostic from
Cargo's JSON messages and run from a repository checkout. The reference
`diagnostic_preview` example (`examples/diagnostic_preview.rs`) is packaged in
the crate, forbids unsafe code, reads one complete field on standard input (up
to `1 MiB`, default cap `4 KiB`), and emits a 3-line report:

```text
preview="<Rust Debug-escaped clamped prefix>"
original_bytes=<decimal original byte count>
truncated=<true|false>
```

The `--help` / `-h` flags print usage to stdout and exit `0` without consuming
stdin. Invalid arguments, inputs larger than `1 MiB`, invalid UTF-8, or I/O
errors write a message to stderr and exit `1`.

For repeated rendering across many short fields, `--batch` and
`--batch-size-bound` accept big-endian length-prefixed binary requests on stdin
and flush length-prefixed reports on stdout:

- Request: `[u32 BE payload_len][u32 BE max_bytes][payload_bytes]`
- Response: `[u32 BE report_len][report_bytes]`

`--batch-size-bound` uses the same wire format and additionally guarantees that
when `max_bytes >= payload_len`, the unframed report is at least `payload_len`
bytes long because Rust `Debug` escaping never shortens a UTF-8 scalar.

The sealed archive verifier (`dev/verify_benchmark_archive.py`) supports two
read operations. A ledger lookup authenticates the first member against the
separately supplied SHA-256 and returns its receipt map. Full verification walks
the members in archive order. It retains the outstanding digest map and releases
earlier tar headers as it takes each regular file for hashing. It checks every
listed file, its digest, the final member's alignment and zero-only tail, and
reads through the gzip checksum and length. The success count is published only
after those checks finish. Valid concatenated gzip members can carry a single
tar stream. The verifier accepts a fully aligned final receipt ending at EOF.

The opt-in package compatibility reader (`dev/cargo_compatibility.py`, tested
by `dev/test_cargo_compatibility.py`) takes bytes supplied by the caller and
returns a status and optional text. A package can declare its minimum Rust
version directly or inherit the workspace value. A README can supply a minimum
when the reader recognizes an explicit, unconditional declaration. Its output
identifies the source of the claim. Cargo documents the meaning of the manifest
field and workspace inheritance:
[Cargo Rust version](https://doc.rust-lang.org/cargo/reference/rust-version.html)
and
[Workspace package metadata](https://doc.rust-lang.org/cargo/reference/workspaces.html#the-package-table).

| Evidence available | Reader result |
| --- | --- |
| Valid package declaration or resolved workspace inheritance | Return the attributed manifest value after checking the supplied README for recognized conflicts. |
| An explicit supported README declaration and no manifest version | Return the attributed README version and line. |
| A conflict, unresolved recognized README policy, invalid manifest, missing inherited value, or unavailable TOML parser | Return a status with no panel text. |
| No recognized declaration | Return a missing status with no panel text. |

The caller authenticates the package, primary source, build outputs and
applicable documentation before presenting a panel. It keeps every ordinary
page available on fallback. The reader owns no files or cache. It bounds
each parsed document to 256 KiB and uses Python 3.11 or later for TOML.
Project documentation can express support conditions outside its narrow
grammar. A declaration alone cannot prove a proposed edit works on that
compiler.

## System boundaries and state transitions

The caller owns the complete input buffer. `clamp_utf8` borrows a slice for
validation and returns either the standard `core::str::Utf8Error` or a
`ClampResult` tied to that slice's lifetime. Every returned text reference
stays within the input slice. The caller can reuse or drop the backing buffer
after the last use of the result and of any text reference taken from it. The
core owns no input storage, worker, file, or retained state between calls. The
library and shipped example forbid unsafe Rust.

| Stage | Event | Next state or outcome |
| --- | --- | --- |
| Clamp validates the complete slice | Validation fails anywhere in the input | Return `Utf8Error` with the original offset and error length |
| Clamp validates the complete slice | Validation succeeds | Bound the candidate end by the cap and byte length, retreat to a scalar boundary, then return the borrowed prefix and original length |
| Group helper starts Cargo | Build is running | Load the selector and read Cargo's artifact messages. Capture and output paths remain unopened |
| Group helper receives Cargo output | One executable matches the checkout's example source, kind and name, followed by a successful terminal message | Wait for Cargo to exit |
| Group helper waits for Cargo | Nonzero exit, malformed or ambiguous receipt, or executable unavailable at successful exit | Report the failure before starting selection. Cargo's nonzero exit takes precedence |
| Group helper waits for Cargo | Successful exit and usable reported executable | Hand the path to the ordinary grouped selector, which owns the saved fields and renderer session |
| Clippy capture receives a binary line | The native writer accepts a positive prefix of the line | Write the remaining bytes to the same sink before selecting ordinary output |
| Clippy capture selects visible output | The ordinary writer accepts a positive prefix | Finish the same record, flush it, then read the next native line |
| Checked Clippy capture reads one invocation | A decoded compiler message has level `error`, or a second `build-finished` record arrives | Remember the contradiction through EOF and finish delivering both streams |
| Clippy capture runs with `--deny-warnings` | A decoded `compiler-message` has level `warning` | Remember the warning through EOF. Return 4 only after confirming an otherwise successful build. Plain stderr and quoted text have no authority over this decision |
| Clippy capture runs with `--deny-warnings` | A diagnostic repeats its reason, message or direct level, lacks a message object or nonblank string level, or breaks JSON after enough direct fields identify it | Remember the ambiguity through EOF and finish writing both streams. Return 3 even if another warning or a successful terminal arrives |
| Clippy capture writes, flushes or closes a sink | The operation raises, a nonempty write makes no progress, or the sink reports an invalid count | Fail capture. Either destination may already contain bytes |
| CI runs Clippy | Cargo emits diagnostics or includes source excerpts | Discard stderr and use `--check-only` to validate the JSON stream without retaining or printing it |
| CI checks the result | Cargo fails or the strict collector rejects the stream | Preserve Cargo failure first, otherwise return the collector status. Print a fixed summary and reproduce locally |
| Cargo selector scans saved stdout | Line starts with a byte other than `{`, or a Cargo JSON object lacks a usable rendered compiler error | Read the next line |
| Cargo selector scans saved stdout | First usable rendered compiler error | Emit the complete selected field |
| Cargo selector scans saved stdout | No usable error at EOF and a triage stderr capture was provided | Scan saved stderr for supported dependency-resolution errors |
| Cargo selector scans saved stderr | One reported `Cargo.lock` path in known locked-resolution wording | Emit the reported path and conditional recovery guidance |
| Cargo selector scans saved stderr | Cargo identifies an unresolved local package and a local search path, or a missing dependency manifest | Show the package and path evidence with a corrective action |
| Cargo selector reads a capture | Invalid Cargo JSON, unreadable input, or no recognized result | Report selection failure and point to the saved captures |
| Cargo selector emits the field | The sink accepts a positive short write | Advance by the acknowledged byte count and write the remaining suffix before reporting success |
| Cargo selector emits the field | Output write fails | Exit unsuccessfully. The sink can contain a partial field |
| Grouped selector checks cap bindings | A capture is unknown or has more than one override | Reject the arguments before creating the numbered output directory |
| Grouped selector finishes writing a numbered field | The write and close succeed | Open the numbered path for reading. Its current bytes supply the renderer, including in batch mode |
| Grouped selector opens the numbered path | The field is missing or unreadable | Report the file error, retain failure status, and continue to the next capture |
| Grouped batch reader probes the saved field | The field exceeds the 4,096-byte batch threshold | Close the batch worker, rewind the stream and its underlying descriptor, then pass that descriptor to the dedicated renderer starting at byte zero |
| Grouped batch reader chooses the next field's cap | The selected override or group default fits the frame and the field fits the threshold | Send that cap in this field's frame. Check the response length against the same cap before emitting the report |
| Grouped batch reader chooses the next field's cap | The cap cannot be encoded as a 32-bit unsigned integer | Close the worker and pass the original argument to the single-field renderer. Retain any failure and continue with the next input |
| Preview example parses arguments | `--help` or `-h` | Print usage and exit `0` without reading stdin |
| Preview example parses arguments | No option or a valid `--max-bytes` value | Read stdin with the default or explicit byte cap |
| Preview example parses arguments | Invalid arguments or byte count | Report failure before reading stdin |
| Preview example reads stdin | More bytes arrive within the 1 MiB limit | Grow the owned field buffer on demand. Choose a fallible reservation within the limit. A reservation failure returns an I/O error before rendering |
| Preview example reads stdin | Clean EOF at or below 1 MiB | Borrow a slice from the owned buffer and pass it to the clamp |
| Preview example reads stdin | Read failure or detection of byte 1,048,577 | Return failure before rendering |
| Batch renderer waits for a header | Clean EOF between frames | Finish the session |
| Batch renderer reads a header or payload | Input returns `Interrupted` | Retry at the current byte offset. Keep any earlier flushed reports |
| Batch renderer reads a header | EOF within the header, another read error or declared field over 1 MiB | End the session with an error before rendering that field |
| Batch renderer assembles the field | More payload arrives | Grow the owned buffer on demand using fallible reservation. If doubling would exceed 1 MiB, request only the remaining capacity up to that ceiling. A reservation failure returns an I/O error before rendering |
| Batch renderer assembles the field | EOF within the declared payload | End with an incomplete-field error. Earlier flushed reports remain committed |
| Batch renderer assembles the field | Payload read fails with another error | Return that error before emitting any part of the current report |
| Batch renderer receives the complete field | Validation and rendering succeed | Write the length and report, flush, then accept the next frame. Reuse the field and report buffers. `--batch-size-bound` uses the same wire format and additionally advertises that full-cap unframed reports are at least as long as the validated field |
| Preview example clamps the field | Invalid UTF-8 | Report the input-relative offset and return failure before rendering |
| Preview example clamps the field | Valid UTF-8 | Escape and write the report while the input buffer is alive |
| Preview example writes the report | Output write fails | Return failure. The sink can contain a partial report |

Keep the original Cargo stdout and stderr with the caller. The selector reads
one capture line at a time and trusts the caller to bound capture size.
For an ordinary saved stderr file, the workspace fallback reads at most 16,385
bytes at a time while deciding whether a physical line can still fit the 16 KiB
block budget. After rejecting a long line, it consumes the remainder through
the newline or EOF before looking for the next error header. A recognized
legacy format can require an entire line. Callers supplying an iterable of
lines retain control of its read behavior.

The optional triage mode reads saved captures. Lockfile changes remain actions
for the reviewer. The preview example separately limits input to one field
and caps its text before escaping. A destination with a hard encoded-size
limit needs its own check on the final report.

The batch allocation rule applies to the reusable input buffer. Its logical
length follows the bytes received, including when the header announces a
larger field. The report has its own allocation because escaping can expand
the text. The allocator and operating system determine heap block size and
resident memory.

The one-shot reader consumes at most one byte past the admission limit from
its buffered input to detect an oversized field. Standard input can prefetch
more bytes from an underlying file or pipe. Its owned vector requests at
most 1 MiB for the field.

## Verification

Cross-platform CI runs on Linux (`stable` and MSRV `1.85.0`), macOS (`stable`),
and Windows (`stable`) with pinned Python `3.14`:

- **Dual `#![no_std]` checks:** runs both `cargo check --lib --offline` (debug
  non-test) and `cargo check --lib --release --offline` (release non-test SIMD
  path) across every matrix entry. Both Linux jobs also build for
  `riscv64gc-unknown-none-elf` and `wasm32-unknown-unknown` without default
  features.
- **Core, property, and example tests:** runs debug and `--release` unit,
  integration (including the zero-dependency deterministic cross-module
  property and adversarial invariant suite in `tests/property_invariants.rs`
  covering tightness, monotonicity, `Utf8Error` parity, streaming split
  equivalence, and universal `Debug` secret redaction), doctest,
  `diagnostic_preview`, `strfence_bench`, and `dev/path-consumer`
  zero-allocation suites across every matrix entry.
- **Shared test-vector corpus:** `tests/vectors.rs` renders
  `tests/support/corpus.rs` through the public core API and requires the
  result to equal the checked-in golden file
  `tests/support/strfence-vectors.tsv` byte for byte (`golden_matches_core`),
  renders it twice to prove determinism, and parses it back
  (`parse_round_trips_render`). An oracle in `corpus.rs`, which never calls
  `strfence`, works out every output a second time, and the generator stops when
  the two disagree, so a core defect cannot become the expected value. The file
  states its record count, and parsing fails when a record is missing. A normal
  `cargo test` never writes the file, and
  `STRFENCE_UPDATE_VECTORS=1 cargo test --test vectors -- --ignored` regenerates
  it after a deliberate core behaviour change. The same file has two more
  consumers. `bindings/c/tests/vectors_ffi.rs` drives every record through
  `strfence_ffi` (in-place handles and writers on aligned stack storage, the
  chunker in callback mode, every op that has a `*_trusted` twin through both
  entry points, status compared through `strfence_status_name`).
  `bindings/python/tests/test_vectors.py` maps every op to the Python call, runs
  it with `bytes` and with `str` where the op accepts both, and compares every
  result and error attribute. Both compare against the parsed golden only, never
  against freshly computed core output, and fail on an unknown op, parameter, or
  field and on any record they skipped, so the three surfaces agree on one set of
  known outputs under the status vocabulary above.
- **`diagnostic_preview` smoke check:** builds the example in a temporary
  directory and verifies `-h`/`--help`, single-shot UTF-8 boundary truncation
  (`original_bytes=4097`), `--batch`, `--batch-size-bound`, and `--release`
  piped execution on all three operating systems.
- **Python tooling suite:** runs `python3 -W error::ResourceWarning -W error::DeprecationWarning -EB dev/run_tests.py --ci-jobs 2`
  (zero-skip) on Linux and `--ci-jobs 2 --ci-platform-strict` on macOS and
  Windows (allowing only an explicit allowlist of OS-impossible skips while
  failing closed on unexpected skips, warnings, or unraisable exceptions).
- **Formatting, Clippy, and API docs:** checks `cargo fmt` on root,
  `dev/path-consumer`, `bindings/c`, and `bindings/python`, runs strict Clippy
  validation (`dev/capture_clippy.py --check-only`) plus a separate pedantic
  Clippy pass (`-D warnings -D clippy::pedantic`) on both root and
  `dev/path-consumer`, runs offline Clippy (`-D warnings`) on `bindings/c`,
  verifies the working tree stays clean (`git status --porcelain`), and builds
  `cargo doc` with `RUSTDOCFLAGS="-D warnings"`.
- **C99/C11 FFI verification (`bindings/c`):** runs offline debug and
  `--release` `bindings/c` tests across all four core `Test` matrix entries,
  then on every operating system builds the `--release --offline` static
  library through `dev/c_smoke.py` and compiles, links, and runs
  `bindings/c/tests/c_smoke.c` in a temporary directory once as C11
  (`cc -std=c11 -Wall -Wextra -Wpedantic -Werror` on Linux/macOS,
  `cl /std:c11 /W4 /WX /MD` on Windows) and then in every mode of the
  driver's `STANDARDS` matrix: strict C99, C17, C++17, and C++20 are linked
  and run on Linux/macOS with `cc -std=c17` / `c++ -std=c++17` (the same
  warning flags, `-x c++` before the source and `-x none` before the static
  library), and MSVC runs `/std:c17`, `/EHsc /std:c++17`, and
  `/EHsc /std:c++20` (`/W4 /WX /MD`, with `/Tp` on the source for the C++
  modes) inside the Visual Studio developer
  environment located through `vswhere` on Windows, where C99 is skipped
  because MSVC has no C99 mode. Each mode is linked rather than only
  compiled, so dropping the header's `extern "C"` guards fails there; the
  MSVC modes cannot be built on a macOS or Linux host and are confirmed only
  by the Windows CI leg.
  `dev/install_c_bindings.py --verify` then installs the header
  and static library with pkg-config and CMake metadata into a temporary
  prefix and builds and runs the same smoke test through
  `pkg-config --cflags/--static --libs` and
  `find_package(strfence CONFIG REQUIRED)` (`dev/c-consumer`).
- **Python bindings (`bindings-python` job):** runs separately from the 6
  offline core jobs on Rust `stable` across `ubuntu-latest` with CPython
  `3.10`–`3.14` and free-threaded `3.14t`, end-of-life 3.9 on `ubuntu-24.04`
  (the newest Ubuntu image ships no 3.9 build) with the last
  `actions/setup-python` v6 release because v7 no longer serves it, plus
  `macos-latest` and `windows-latest` on `3.14` and free-threaded `3.14t`
  (eleven entries). Each entry fetches the locked PyO3 dependency
  set (`cargo +stable fetch --locked`), configures `PYO3_PYTHON`, runs
  `cargo +stable test --locked --offline --no-default-features` and Clippy
  (`-D warnings`), builds a real wheel from the checkout with
  `pip wheel ./bindings/python`, and hands it to `dev/verify_wheel.py`, which
  inspects the archive (single extension module, empty `py.typed`, stub,
  `RECORD`, both license files, `Requires-Python: >=3.9`), installs it with
  `pip --target` into a temporary directory, and runs
  `unittest discover -s bindings/python/tests` with `-X dev` against the
  installed package. The `ubuntu-latest`/`3.14` entry additionally tests the
  crate on its declared minimum supported Rust version
  (`cargo +1.85.0 test --locked --offline --no-default-features`, the
  `rust-version = "1.85"` in `bindings/python/Cargo.toml`), builds an
  sdist with `maturin sdist`, builds a wheel from that sdist alone, and
  verifies it the same way, proving the sdist is standalone.
- **Sanitizers (advisory `sanitizers` job):** on `ubuntu-latest` with a pinned
  nightly toolchain, runs Miri over the `bindings/c` FFI test suite and
  AddressSanitizer over the same tests, and runs the C smoke test with
  UndefinedBehaviorSanitizer, with `--compiler clang --cxx clang++` so the
  C++ modes of the standards matrix link the clang UBSan runtime. The job is
  deliberately not a required check.
- **PyPy refusal (advisory `bindings-python-pypy` job):** on `ubuntu-latest`
  with PyPy 3.11, runs `cargo +stable build --locked --offline` and checks
  that it fails printing exactly the sentence `bindings/python/build.rs`
  declares, with no rustc diagnostics behind it. The job is deliberately not
  a required check.
- **2-run showcase repeatability:** runs `dev/run_showcase.py` twice into fresh
  output directories across Linux, macOS, and Windows and asserts byte-for-byte
  equality of the complete output trees.
- **Packaged `.crate` verification (on MSRV `1.85.0`):** runs
  `cargo +1.85.0 package --offline`, checks all 47 packaged files (the loop
  names 43 of them explicitly, including `CHANGELOG.md`,
  `tests/property_invariants.rs`, `tests/support/strfence-vectors.tsv` and
  `examples/diagnostic_preview.rs`; the rest are the Cargo-generated manifests
  and lockfile), confirms repo-only paths (`dev/`,
  `docs/showcase.md`, `examples/strfence_bench.rs`) are excluded, verifies zero
  broken relative links in packaged Markdown, confirms
  `dev/cargo_compatibility.py` reports `status="manifest"`, and runs both debug
  and `--release` tests on the extracted crate.

Run the path-consumer zero-allocation fixture directly from a repository
checkout with:

```sh
cargo test --release --offline --locked --manifest-path dev/path-consumer/Cargo.toml --target-dir target/path-consumer
```

When running Python tests with multiple workers (`--ci-jobs > 1`),
`dev/run_tests.py` splits fixture-free heavy modules into individual test work
units scheduled in longest-processing-time-first (LPT) priority order, while
preserving complete discovery groups for any module or class defining
`setUpModule`, `tearDownModule`, `setUpClass`, or `tearDownClass` hooks. With
`--ci-jobs 1`, groups execute directly in the supervised child process. Every
unit preserves its discovery index and pass requirements; any duplicate ID,
unexpected skip, expected failure, missing pass, worker loss, or fixture error
fails the step. For local development, `python3 -EB dev/run_tests.py` remains
serial and permits platform skips when at least one test passes and none fail.

### Performance and privacy

`cargo run --offline --release --example chunk_bench` measures truncation,
complete chunk iteration, first live output, the full stream and error
paths. A first-output sample feeds just enough bytes to trigger the first
callback. Each reported latency is a percentile of 31 batch means. Throughput
for borrowed slices counts input bytes covered by iteration. It does not
measure copying, downstream processing or network transfer. Timing varies by
machine. Allocation checks fail on any heap request during measurement.

The package manifest disables registry publishing. Before distribution,
`dev/privacy.py` checks local paths, the Git index, full reachable history
and members of release archives. A local pre-push hook examines destination
refs before transfer. CI checks full history before building. Known leaks
block verification. Review warnings without copying sensitive text into logs.

Debug output in `V0.0.002` and newer reports metadata for stored text,
suffixes, and buffers. Explicit text access, display formatting and application
error sources can contain sensitive information. Keep these out of shared logs.
For a failed stream read use `valid_up_to()` for the absolute error offset.
`total_bytes()` measures accepted input and can depend on read boundaries.

The offline in-repo benchmark harness (`examples/strfence_bench.rs` and
`dev/benchmark_strfence.py`, covered by `dev/test_benchmark_strfence.py`)
measures `clamp_utf8` latency and throughput across 57 cases (39 valid + 18
invalid) with live zero-allocation checks covering ASCII, multi-byte UTF-8,
realistic `rustc` box-drawing/CJK/emoji diagnostics, and invalid-UTF-8 error
paths (early/mid/late `0xFF`, overlong `0xC0 0xAF`, surrogate `0xED 0xA0 0x80`,
and split-boundary incomplete sequences triggering `clamp_fallback`, with
exact `Utf8Error` parity and `null` throughput on error paths), alongside
`diagnostic_preview` single-shot, `--batch`, and `--batch-size-bound`
throughput and per-process peak RSS across 6 base workloads (plus 3 optional
`--stress-fields` workloads). It also supports counterbalanced `ABBABAAB` A/B
comparisons (`--compare-bench-a`/`--compare-bench-b` and
`--compare-preview-a`/`--compare-preview-b`) with optional compile-time and
binary/rlib size telemetry (`--rlib-a`/`--rlib-b`,
`--compile-telemetry-a`/`--compile-telemetry-b`, and
`--measure-compile-repo-a`/`--measure-compile-repo-b`), writing structured JSON
and Markdown summaries to a caller-specified `--output` directory outside the
checkout.

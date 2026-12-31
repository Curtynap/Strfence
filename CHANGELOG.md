# Changelog

## Unreleased

### Language bindings (`bindings/c/` and `bindings/python/`)

- **`bindings/c/` (`strfence-ffi`):** Add standalone zero-dependency C99/C11
  FFI bindings (`bindings/c/include/strfence.h`, `staticlib`/`cdylib`/`rlib`)
  exposing UTF-8 truncation, suffix reservation, stack-allocated
  `StrfenceChunkCursor` iteration, opaque streaming handles
  (`StrfenceUtf8Validator`, `StrfenceStreamClamper`, `StrfenceStreamChunker`),
  `preview`, `utf16`, `json`, `csv`, `url`, `xml`, `cstr`, and `hygiene`, with
  strict non-null/overflow/aliasing contracts, `extern "C"` panic guards,
  Rust FFI tests (`bindings/c/tests/ffi_tests.rs`), and a C11 smoke test
  (`bindings/c/tests/c_smoke.c`).
- **`bindings/python/` (`strfence-py`):** Add standalone PyO3 (`0.29.3`)
  Python bindings (`strfence` package targeting Python 3.9–3.14, PEP 561
  `py.typed` and `.pyi` stubs) supporting `str` and 1D C-contiguous buffer
  protocol inputs (`bytes`, `bytearray`, `memoryview`, `array.array('B')`),
  GIL release (`py.detach`), zero-copy `.slice(buf)` `memoryview` slicing,
  fail-closed lone-surrogate and `StrfenceUtf8Error` handling, metadata-only
  `__repr__`, pull-based streaming (`Utf8StreamValidator`, `StreamClamper`,
  `StreamChunker`), and submodules `preview`, `utf16`, `json`, `csv`, `url`,
  `xml`, `cstr`, and `hygiene`.

### CI and documentation

- Run offline `bindings/c` debug/release tests, C11 smoke tests (on Linux and
  macOS), and Clippy/rustfmt checks plus `bindings/python` rustfmt checks in
  the offline CI jobs, add a separate cross-platform `bindings-python` job
  (`ubuntu-latest`, `macos-latest`, `windows-latest`, Python 3.14), and document
  both bindings across `README.md`, `CONTRIBUTING.md`, `CHANGELOG.md`, and
  `docs/architecture.md`.

## V0.0.004 · 2026-12-31

Fourth official private GitHub release. The Cargo package version is `0.0.4`.
Registry publishing remains disabled.

### New modules (`no_std`, zero-allocation, `#![forbid(unsafe_code)]`)

- **`preview`:** Single-pass line- and word-boundary UTF-8 preview clamping
  returning `ClampResult`. Provides LF/CRLF whole-line clamping
  (`clamp_str_lines`, `clamp_str_lines_for_suffix`, `clamp_utf8_lines`,
  `clamp_utf8_lines_for_suffix`) that backs up before `\r` when a cap lands
  between `\r` and `\n` (eliminating orphan bare `\r`), combined line- and
  byte-count capping (`clamp_str_max_lines`, `clamp_utf8_max_lines`), and
  Unicode-whitespace word-boundary clamping (`clamp_str_words`,
  `clamp_str_words_for_suffix`, `clamp_utf8_words`,
  `clamp_utf8_words_for_suffix`) with clean `floor_char_boundary` fallback for
  oversized tokens and full-slice SIMD `Utf8Error` parity.
- **`csv`:** Single-pass RFC 4180 CSV field quoting detection
  (`needs_csv_quoting`), saturating length measurement (`csv_field_len`),
  byte-budget clamping (`clamp_str_csv_field`, `clamp_str_csv_field_for_suffix`,
  `clamp_utf8_csv_field`, `clamp_utf8_csv_field_for_suffix`, `CsvClampResult`),
  and zero-allocation writers (`write_csv_field`, `write_csv_field_into`,
  `CsvWriteResult`). Tracks surrounding `"..."` quoting transitions (+2 bytes)
  and doubled internal `""` quotes without ever leaving unclosed quotes,
  unpaired internal quotes, or split UTF-8 scalars, reserves plain suffix room
  only on truncation, and reuses the SIMD tail validator for exact `Utf8Error`
  parity.
- **`stream_encode`:** Infallible streaming encoded and C-FFI
  `core::fmt::Write` writers targeting caller-owned `&mut [u8]` buffers:
  `BoundedJsonWriter`, `BoundedUrlWriter`, `BoundedXmlWriter` (finalizing to
  `EncodedWriteResult`), and `BoundedCStrWriter` (`until_nul` and
  `nul_sanitized` policies finalizing to `BoundedCStrResult`). Preserves UTF-8
  scalar boundaries, escape/entity atomicity, and trailing `\0` termination
  across arbitrary `write!` / `writeln!` calls, matches single-shot
  `json`/`url`/`xml`/`cstr` writers byte-for-byte, treats empty writes at exact
  capacity as no-ops, and emits metadata-only `Debug`.

### Verification and documentation

- Add zero-dependency deterministic cross-module property and adversarial
  invariant test suite (`tests/property_invariants.rs`) verifying tightness,
  monotonicity, suffix reservation, writer parity, exact `core::str::from_utf8`
  `Utf8Error` parity across all 20 `*_utf8*` clamping entrypoints +
  `chunk_utf8`, arbitrary-split streaming equivalence & recovery (including
  `std` `ChunkWriter`, `clamp_reader`, `read_utf8_stream`), and universal
  metadata-only `Debug` secret redaction across every public `Debug` type.
- Add zero-allocation `GlobalAlloc` tests for `preview`, `csv`, and all four
  `stream_encode` writers (including valid and malformed 1 MiB tails) in
  `dev/path-consumer/tests/clamp_allocations.rs`, expand `.crate` archive
  verification to all 39 expected files, and update `README.md`, crate docs,
  `docs/pitch.md`, `docs/architecture.md`, `CONTRIBUTING.md`, `SECURITY.md`,
  and `dev/README.md`.

## V0.0.003 · 2026-12-31

Third official private GitHub release. The Cargo package version is `0.0.3`.
Registry publishing remains disabled.

### New modules (`no_std`, zero-allocation, `#![forbid(unsafe_code)]`)

- **`url`:** Single-pass RFC 3986 §2.3 percent-encoding measurement
  (`percent_encoded_len`), byte-budget clamping (`clamp_str_percent_encoded`,
  `clamp_str_percent_encoded_for_suffix`, `clamp_utf8_percent_encoded`,
  `clamp_utf8_percent_encoded_for_suffix`, `UrlClampResult`), and
  zero-allocation encoders (`write_percent_encoded`,
  `write_percent_encoded_into`, `UrlWriteResult`). Preserves unreserved ASCII
  (`A-Za-z0-9-._~`) verbatim and emits uppercase `%XX` for all other bytes
  without splitting `%XX` triplets or multi-byte UTF-8 scalars (6/9/12 encoded
  bytes), reserves suffix bytes only on truncation, and reuses the SIMD tail
  validator for full-slice `&[u8]` validation with exact `core::str::from_utf8`
  error parity.
- **`xml`:** Single-pass XML 1.0 and HTML4/HTML5 5-entity escaping measurement
  (`xml_escaped_len`), byte-budget clamping (`clamp_str_xml_escaped`,
  `clamp_str_xml_escaped_for_suffix`, `clamp_utf8_xml_escaped`,
  `clamp_utf8_xml_escaped_for_suffix`, `XmlClampResult`), and zero-allocation
  writers (`write_xml_escaped`, `write_xml_escaped_into`, `XmlWriteResult`).
  Escapes `&` (`&amp;`), `<` (`&lt;`), `>` (`&gt;`), `"` (`&quot;`), and `'`
  (`&#39;`) without ever half-emitting an entity reference or splitting a
  Unicode scalar, reserves suffix bytes only on truncation, and reuses the SIMD
  tail validator for full-slice `&[u8]` validation with exact `Utf8Error`
  parity.

### Streaming `std::io::Write` adapter (`features = ["std"]`)

- **`stream::ChunkWriter`:** Caller-buffered `std::io::Write` adapter over
  `StreamChunker` (`new`, `max_bytes`, `sink`, `sink_mut`, `into_inner`,
  `finish`, `recover`) backed by internal `no_std` fallible push/flush/finish
  helpers. Preserves split multi-byte scalars across arbitrary writes and
  `flush()`, rejects incomplete trailing scalars on `finish()` with one-time
  `recover()`, halts immediately and latches sink `io::Error` fail-closed
  (overriding `write_all` and remapping `Interrupted` to `Other` so `io::copy`
  and `write_all` never loop or duplicate chunks), and uses metadata-only
  `Debug`.

### Verification and documentation

- Add `wasm32-unknown-unknown` `--no-default-features --release` target
  checks alongside `riscv64gc-unknown-none-elf` on Linux CI (Rust 1.85.0 and
  stable).
- Add zero-allocation `GlobalAlloc` tests for `url` and `xml` (valid and
  malformed inputs including 1 MiB tails) in
  `dev/path-consumer/tests/clamp_allocations.rs`, expand `.crate` archive
  verification to all 32 expected files, and update `README.md`, crate docs,
  `docs/pitch.md`, `docs/architecture.md`, `CONTRIBUTING.md`, `SECURITY.md`,
  and `dev/README.md`.

## V0.0.002 · 2026-12-31

Second official private GitHub release. The Cargo package version is `0.0.2`.
Registry publishing remains disabled.

### New modules (`no_std`, zero-allocation, `#![forbid(unsafe_code)]`)

- **`utf16`:** Zero-allocation UTF-16 code-unit measurement (`utf16_len`) and
  clamping (`clamp_str_utf16`, `clamp_str_utf16_for_suffix`,
  `clamp_utf8_utf16`, `clamp_utf8_utf16_for_suffix`, `Utf16ClampResult`).
  Never splits UTF-8 scalars or UTF-16 surrogate pairs, reserves suffix code
  units only on actual truncation, and reuses the SIMD tail validator for
  full-slice `&[u8]` validation with exact `core::str::from_utf8` error parity.
- **`writer`:** Infallible bounded `core::fmt::Write` formatting into
  caller-owned byte buffers (`BoundedWriter::new`, `BoundedWriter::with_suffix`,
  `BoundedWriteResult`). Backs off on Unicode scalar boundaries across
  multiple `write!` calls, tracks saturating `original_len()`, treats empty
  writes at exact capacity as no-ops, and appends the configured suffix only
  when formatted output overflows.

### Privacy, reliability, and documentation

- Omit text, suffixes, unused buffer bytes, and reader messages from `Debug`
  output across all public types. Explicit text access and `Display` retain
  their documented behavior.
- Explain how read boundaries affect stream counters after a failed read.
- Check new commits, Git identities, ref names, history, staged files, and
  archives for private content. Keep raw Clippy diagnostics out of CI.
- Verify bare-metal `riscv64gc-unknown-none-elf`, update CI to Python 3.14,
  enforce clean checkouts, add zero-allocation tests for `utf16` and `writer`,
  and prove chunk reassembly, split reads, and one-time recovery in the
  offline showcase.
- Rewrite the developer pitch, `str::floor_char_boundary` differentiation, and
  contributor roadmap across `README.md`, crate docs, `CONTRIBUTING.md`, and
  `docs/pitch.md`.

## Version ordering

`v0.1.0` marks an older development snapshot. It was never an official
GitHub release. Git version sorting puts it ahead of `V0.0.001`, `V0.0.002`,
`V0.0.003`, and `V0.0.004`, so pin the exact release tag. Future public
versions should sort above all existing tags. None of these tags will move.

## V0.0.001 · 2026-12-19

First official private GitHub release. The Cargo package version is `0.0.1`.
Registry publishing is disabled.

### UTF-8 byte limits

- `truncate_str` and `truncate_utf8` borrow the longest prefix that fits and
  report omitted bytes. The original `clamp_str` and `clamp_utf8` names are aliases.
- `chunk_str` and `chunk_utf8` return lossless borrowed slices. They reject
  zero limits and report an oversized character before returning any chunks.
- `stream::StreamChunker` accepts fragmented input in a caller-provided
  buffer of four bytes or more. It supports explicit flushing, byte offsets
  for errors and one-time recovery of valid pending text.

### Additional tools

- The stream module also supports incremental validation, bounded previews
  and optional allocating `std` readers.
- Helpers cover suffix reservations, scalar counts, JSON escaping, C string
  buffers and display-control inspection.
- The [compiler diagnostic example](docs/diagnostics.md) demonstrates
  truncation in a command-line tool.

### Verification

- Test the dependency-free `no_std` core with Rust 1.85 and latest stable.
- Check heap allocations and measure throughput and latency, including
  time to the first live chunk. Verify benchmark inputs and compiler selection.
- Scan source, filenames and release packages for sensitive references.

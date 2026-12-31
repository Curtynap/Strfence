# Changelog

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
GitHub release. Git version sorting puts it ahead of `V0.0.001` and
`V0.0.002`, so pin the exact release tag. Future public versions should sort
above all existing tags. None of these tags will move.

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

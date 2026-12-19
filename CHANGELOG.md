# Changelog

## Unreleased

- Omit text, unused buffer bytes and reader messages from debug output.
  Explicit text access and display formatting retain their documented behavior.
- Explain how read boundaries affect stream counters after a failed read.
- Check new commits, Git identities, ref names, history, staged files and
  archives for private content. Keep raw Clippy diagnostics out of CI.
- Test a bare-metal target, keep generated files out of the checkout and
  demonstrate chunk reassembly, split reads and one-time recovery.

## Version ordering

`v0.1.0` marks an older development snapshot. It was never an official
GitHub release. Git version sorting puts it ahead of `V0.0.001`, so pin
the exact release tag. Future public versions should sort above both
existing versions. Neither tag will move.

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

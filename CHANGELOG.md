# Changelog

All notable changes to Strfence are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and Strfence adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-05

### Added

- Core `#![no_std]`, `#![forbid(unsafe_code)]`, zero-dependency, zero-allocation
  UTF-8 clamping library (`strfence::clamp_utf8` and `strfence::ClampResult`)
  supporting Rust 1.85+ (edition 2024).
- Full-slice strict UTF-8 validation with exact `core::str::Utf8Error` parity,
  scalar-boundary prefix truncation, `const fn` accessors (`text()`,
  `original_len()`, `was_truncated()`), and `Clone`/`Copy`/`Debug`/`PartialEq`/`Eq`/`Hash`
  derives on `ClampResult`.
- Safe, zero-panic-pad auto-vectorizable tail UTF-8 validation with 2 KiB
  early-error checkpoints and prefix-first early exit for large truncating
  slices (`>= 64 KiB` with retained prefix `<= 4 KiB`).
- Packaged `examples/diagnostic_preview.rs` CLI example supporting single-field
  rendering (`--max-bytes`), `-h`/`--help`, and binary framed `--batch` /
  `--batch-size-bound` modes with a 1 MiB admission ceiling.
- Offline microbenchmark and CLI benchmark harness (`examples/strfence_bench.rs`
  and `dev/benchmark_strfence.py`), Cargo/Clippy/MSRV/archive developer tooling
  (`dev/`), deterministic 4-stage offline showcase (`dev/run_showcase.py`), and
  cross-platform CI across Linux (`stable` and MSRV `1.85.0`), macOS, and
  Windows.

[0.1.0]: https://github.com/Curtynap/Strfence/releases/tag/v0.1.0

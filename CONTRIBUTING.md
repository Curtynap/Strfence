# Contributing to Strfence

Thank you for your interest in contributing to Strfence.

## Core Design Principles

- **Minimal core crate:** `src/lib.rs` must remain `#![no_std]`,
  `#![forbid(unsafe_code)]`, zero-dependency, zero-allocation, and compatible
  with MSRV `1.85` (Rust edition 2024).
- **Exact UTF-8 error parity:** `clamp_utf8` must always validate the entire
  input slice and return the exact `core::str::Utf8Error` produced by
  `core::str::from_utf8`.
- **Zero panic landing pads in release hot paths:** Optimized release builds of
  `src/lib.rs` and `examples/diagnostic_preview.rs` should avoid bounds/panic
  landing pads and preserve SIMD auto-vectorization in tail validation.
- **No external network access in tests:** All Rust and Python test suites,
  benchmarks, and showcase checks must run cleanly offline.

## Local Verification Workflow

Before opening a pull request, run the full local verification suite from the
repository root:

### 1. Rust Core, MSRV (`1.85.0`), `#![no_std]`, Pedantic Clippy, and Docs

```sh
# Dual #![no_std] check (debug and release non-test paths)
cargo +stable check --lib --offline
cargo +stable check --lib --release --offline
cargo +1.85.0 check --lib --offline
cargo +1.85.0 check --lib --release --offline

# Debug and release test suites
cargo +stable test --offline --all-features
cargo +stable test --release --offline --all-features
cargo +stable test --offline --example diagnostic_preview
cargo +stable test --release --offline --example diagnostic_preview
cargo +stable test --offline --example strfence_bench
cargo +stable test --release --offline --example strfence_bench
cargo +1.85.0 test --offline --all-features
cargo +1.85.0 test --release --offline --all-features

# Separate path-consumer zero-allocation suite
cargo +stable test --release --offline --locked --manifest-path dev/path-consumer/Cargo.toml
cargo +1.85.0 test --release --offline --locked --manifest-path dev/path-consumer/Cargo.toml

# Formatting, pedantic Clippy, rustdoc, and offline packaging
cargo +stable fmt --all --check
cargo +stable fmt --manifest-path dev/path-consumer/Cargo.toml --check
cargo +stable clippy --offline --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo +stable clippy --offline --manifest-path dev/path-consumer/Cargo.toml --all-targets -- -D warnings -D clippy::pedantic
RUSTDOCFLAGS="-D warnings" cargo +stable doc --offline --no-deps --all-features
cargo +1.85.0 package --offline
```

### 2. Python Tooling Suite and Deterministic Showcase (Python 3.11+)

```sh
# Full Python test suite (use --ci-platform-strict on macOS/Windows)
python3 -W error::ResourceWarning -W error::DeprecationWarning -EB dev/run_tests.py --ci-jobs 4

# 2-run deterministic showcase repeatability check
python3 -W error::ResourceWarning -W error::DeprecationWarning -EB dev/run_showcase.py --output /tmp/strfence-sc1
python3 -W error::ResourceWarning -W error::DeprecationWarning -EB dev/run_showcase.py --output /tmp/strfence-sc2
diff -ru /tmp/strfence-sc1 /tmp/strfence-sc2
```

## Pull Request Guidelines

- Target `develop` for feature and maintenance pull requests (releases merge
  from `develop` to `main`).
- Keep pull requests focused and include regression tests covering edge cases
  (empty inputs, multi-byte boundaries, invalid UTF-8 at/beyond caps, and
  platform-specific behavior where relevant).
- Update `README.md`, `docs/architecture.md`, and `CHANGELOG.md` whenever
  public contracts, CLI flags, or verification workflows change.

## Licensing

By contributing to Strfence, you agree that your contributions will be dual
licensed under both the MIT License (`LICENSE-MIT`) and the Apache License,
Version 2.0 (`LICENSE-APACHE`).

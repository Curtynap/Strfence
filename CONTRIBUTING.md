# Contributing to Strfence

Strfence helps Rust developers enforce hard UTF-8 and UTF-16 text budgets —
truncating to a byte, line, or word preview, splitting into lossless chunks, or
formatting directly via `core::fmt::Write` across strings, raw bytes, live
streams, JSON, CSV, URL, XML/HTML, and C FFI — in one dependency-free,
`#![no_std]`, `#![forbid(unsafe_code)]`, zero-allocation crate. The current
release tag is `V0.0.004`.

New to the project? Read [the developer pitch and roadmap](docs/pitch.md) for
the problem statement, comparison against `std::str::floor_char_boundary`, and
planned milestones. Use [the security policy](SECURITY.md) for confidential
bug reports and [the conduct policy](CODE_OF_CONDUCT.md) for other sensitive
concerns.

## Where contributors can help

The entire Rust core is ~8,500 lines across thirteen focused `no_std` modules,
so you can read it quickly and own a self-contained track:

- **Additional encoding and wire-format budgets:** POSIX shell, YAML, or SQL
  quoting planners matching `src/json.rs`, `src/csv.rs`, `src/url.rs`,
  `src/xml.rs`, and `src/utf16.rs`.
- **Ecosystem integrations:** Reference integrations for logging (`tracing`),
  editor/LSP diagnostic previews, or CI step summaries.
- **Safe SIMD and cross-arch performance:** Benchmarking and tuning safe
  auto-vectorized UTF-8 validation and streaming across x86_64, ARM64, WASM,
  and RISC-V without `unsafe`.
- **Fuzzing and formal verification:** `cargo-fuzz`, Miri, or Kani harnesses
  complementing the deterministic `tests/property_invariants.rs` suite.
- **Public launch polish:** API ergonomics review, documentation, and closing
  the pre-launch items in [the launch checklist](docs/launch.md).

## Codebase map

| Path | Responsibility |
| --- | --- |
| `src/lib.rs` | `truncate_str` / `truncate_utf8` (`clamp_*` aliases), safe SIMD tail validator, `floor_char_boundary`, suffix & scalar-count clamping |
| `src/chunk.rs` | Lossless complete-input chunking (`chunk_str`, `chunk_utf8`, `Chunks`, `ChunkError`) |
| `src/stream.rs` | `StreamChunker`, `StreamClamper`, `Utf8StreamValidator`, plus optional `std` `ChunkWriter` and reader adapters |
| `src/preview.rs` | Line-boundary (LF/CRLF, no orphan `\r`), combined line/byte cap, and Unicode-whitespace word-boundary previews |
| `src/utf16.rs` | Zero-allocation UTF-16 code-unit counting (`utf16_len`) and clamping (`clamp_str_utf16`, `clamp_utf8_utf16`, `*_for_suffix`) |
| `src/writer.rs` | Infallible zero-allocation bounded `core::fmt::Write` (`BoundedWriter`, `BoundedWriteResult`) with optional truncation suffix |
| `src/stream_encode.rs` | Infallible zero-allocation streaming encoded & C-FFI `core::fmt::Write` writers (`BoundedJsonWriter`, `BoundedUrlWriter`, `BoundedXmlWriter`, `BoundedCStrWriter`) |
| `src/json.rs` | Single-pass RFC 8259 JSON-escaped byte-budget clamping and zero-allocation writers |
| `src/csv.rs` | Single-pass RFC 4180 CSV field quoting, byte-budget clamping, and zero-allocation writers |
| `src/url.rs` | Single-pass RFC 3986 percent-encoded byte-budget clamping and zero-allocation encoders |
| `src/xml.rs` | Single-pass XML/HTML 5-entity escaped byte-budget clamping and zero-allocation writers |
| `src/cstr.rs` | NUL-fenced (`write_cstr_prefix`) and `\0`-to-U+FFFD (`write_nul_sanitized`) C-FFI buffers |
| `src/hygiene.rs` | Opt-in Trojan Source bidi (`CVE-2021-42574`), terminal control, `U+2028`/`U+2029`, and bare-`\r` inspection |
| `tests/property_invariants.rs` | Zero-dependency deterministic cross-module property, tightness, `Utf8Error` parity, streaming, and `Debug` secret-redaction suite |
| `examples/` | Packaged `diagnostic_preview` CLI (`--batch`), `chunk_bench`, and `strfence_bench` |
| [`bindings/c/`](bindings/c/README.md) | Standalone zero-dependency C99/C11 FFI crate (`strfence-ffi`), header [`bindings/c/include/strfence.h`](bindings/c/include/strfence.h), Rust FFI tests, and C smoke suite |
| [`bindings/python/`](bindings/python/README.md) | Standalone PyO3 Python bindings (`strfence-py` / `strfence`), `.pyi` type stubs, and `unittest` suite |
| `dev/` | Offline showcase, Cargo/Clippy capture helpers, `path-consumer` zero-alloc fixture, and privacy scanner |

## Design constraints

- Support Rust 1.85 (edition 2024) and the latest stable compiler. Keep the
  core dependency-free, `#![no_std]`, `#![forbid(unsafe_code)]` and free of
  heap allocations. Document allocation in optional `std` readers. Keep any
  `unsafe` FFI glue confined to [`bindings/c/`](bindings/c/README.md)
  (`strfence-ffi`, zero external crates, offline testable) and
  [`bindings/python/`](bindings/python/README.md) (`strfence-py`, `pyo3`
  with GIL release and payload-free diagnostics).
- Preserve the `clamp_*` aliases. Both `truncate_utf8` and `clamp_utf8` must
  report the same errors as `core::str::from_utf8` on the entire input,
  including invalid bytes after a truncation point.
- Return borrowed chunks on scalar boundaries. Test reassembly, impossible
  limits, split reads, early flushes and recovery after malformed input.
  Keep stream memory bounded by the caller's buffer and fixed bookkeeping.
- Measure speed changes on comparable inputs and keep the allocation tests
  passing. Avoid adding panic paths to hot loops or inhibiting vectorization
  of UTF-8 validation. The test suites and benchmarks must run offline.

## Before your first push

Use a full clone and configure your [GitHub no-reply commit address](https://docs.github.com/en/account-and-profile/how-tos/email-preferences/setting-your-commit-email-address).
Check the author and committer locally before pushing. The project checks
both fields, taggers, ref names, file paths and content throughout history.
Clone history again if a shallow clone is missing ancestors.

Review the versioned [pre-push hook](.githooks/pre-push). If there is no
existing hook configuration, enable it in this clone with the command below.
If you use a hook manager, call this hook from your existing pre-push hook
and pass through Git's update records on standard input.

```sh
git config --local core.hooksPath .githooks
```

Run the checks from the repository root before committing and pushing.
Keep owner-specific terms outside the repository. See the [privacy guide](dev/README.md#privacy-checks).
The hook checks each proposed destination and its full ancestry. CI starts
after a push, so address any local findings first.

```sh
python3 -EB dev/privacy.py --worktree --staged --history
```

## Verify a change

Run these commands from the repository root with Rust 1.85.0, stable Rust
with Clippy and rustfmt, Git and Python 3.11 or newer installed. CI runs
stable on Linux, macOS and Windows, plus Rust 1.85.0 on Linux.

### Rust

The following commands work in POSIX shells and PowerShell 7. Use both
debug and release builds because the UTF-8 validation paths differ.

```sh
cargo +stable check --lib --offline --no-default-features
cargo +stable check --lib --release --offline --no-default-features
cargo +1.85.0 check --lib --offline --no-default-features
cargo +1.85.0 check --lib --release --offline --no-default-features

cargo +stable test --offline --no-default-features
cargo +stable test --release --offline --no-default-features
cargo +stable test --offline --all-features
cargo +stable test --release --offline --all-features
cargo +stable test --offline --examples
cargo +stable test --release --offline --examples
cargo +1.85.0 test --offline --no-default-features
cargo +1.85.0 test --release --offline --no-default-features
cargo +1.85.0 test --offline --all-features
cargo +1.85.0 test --release --offline --all-features
cargo +1.85.0 test --offline --examples
cargo +1.85.0 test --release --offline --examples

cargo +stable test --release --offline --locked --manifest-path dev/path-consumer/Cargo.toml --target-dir target/path-consumer
cargo +1.85.0 test --release --offline --locked --manifest-path dev/path-consumer/Cargo.toml --target-dir target/path-consumer

cargo +stable fmt --all --check
cargo +stable fmt --manifest-path dev/path-consumer/Cargo.toml --check
cargo +stable clippy --offline --all-targets --no-default-features -- -D warnings -D clippy::pedantic
cargo +stable clippy --offline --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo +stable clippy --offline --locked --manifest-path dev/path-consumer/Cargo.toml --target-dir target/path-consumer --all-targets -- -D warnings -D clippy::pedantic
```

### C99/C11 FFI bindings (`bindings/c`)

Run the offline FFI Rust tests, formatter, Clippy, and (on POSIX hosts) the
C11 smoke binary in a temporary directory:

```sh
cargo +stable test --offline --manifest-path bindings/c/Cargo.toml
cargo +stable test --release --offline --manifest-path bindings/c/Cargo.toml
cargo +1.85.0 test --offline --manifest-path bindings/c/Cargo.toml
cargo +1.85.0 test --release --offline --manifest-path bindings/c/Cargo.toml
cargo +stable fmt --manifest-path bindings/c/Cargo.toml --check
cargo +stable clippy --offline --manifest-path bindings/c/Cargo.toml --all-targets -- -D warnings

cargo +stable build --release --offline --manifest-path bindings/c/Cargo.toml
scratch=$(mktemp -d)
cc -std=c11 -Wall -Wextra -Wpedantic -Werror \
  -I bindings/c/include \
  bindings/c/tests/c_smoke.c \
  bindings/c/target/release/libstrfence_ffi.a \
  -lpthread -ldl -lm \
  -o "$scratch/c_smoke"
"$scratch/c_smoke"
rm -rf -- "$scratch"
```

### Python bindings (`bindings/python`)

Keep compiled extension artifacts out of the checkout by staging the package
and built shared library in a temporary directory (see
[bindings/python/README.md](bindings/python/README.md) for platform library
filenames):

```sh
cargo +stable fmt --manifest-path bindings/python/Cargo.toml --check
PYO3_PYTHON=$(command -v python3) cargo +stable test --no-default-features --manifest-path bindings/python/Cargo.toml
PYO3_PYTHON=$(command -v python3) cargo +stable clippy --manifest-path bindings/python/Cargo.toml --all-targets -- -D warnings
PYO3_PYTHON=$(command -v python3) cargo +stable build --release --manifest-path bindings/python/Cargo.toml
```

On Windows, use `python` in place of `python3` and stage `_strfence.dll` as
`"_strfence" + sysconfig.get_config_var("EXT_SUFFIX")` (`lib_strfence.so` on
Linux, `lib_strfence.dylib` on macOS) before running
`python -EB -m unittest discover -s bindings/python/tests -v`. Note that
`bindings/python/Cargo.toml` references `strfence = { path = "../.." }`, so
`maturin` / `pip install ./bindings/python` requires access to the repository
root.

### Documentation, Python tests and repeatability

Run the showcase in two fresh directories. The results should match byte
for byte. Use the [developer guide](dev/README.md) for platform benchmarks.

In a POSIX shell, run the following commands.

```sh
RUSTDOCFLAGS="-D warnings" cargo +stable doc --offline --no-deps --all-features
python3 -W error::ResourceWarning -W error::DeprecationWarning -EB dev/run_tests.py --ci-jobs 4 --ci-platform-strict
scratch=$(mktemp -d)
python3 -EB dev/run_showcase.py --output "$scratch/one"
python3 -EB dev/run_showcase.py --output "$scratch/two"
diff -ru "$scratch/one" "$scratch/two"
```

On Windows, open PowerShell 7 with Python 3.11+ on `PATH`. If using the
Python launcher, replace `python` with `py -3`. A successful comparison is
silent.

```powershell
$previousFlags = $env:RUSTDOCFLAGS
try {
    $env:RUSTDOCFLAGS = '-D warnings'
    cargo +stable doc --offline --no-deps --all-features
    if ($LASTEXITCODE) { throw 'Documentation failed' }
} finally {
    $env:RUSTDOCFLAGS = $previousFlags
}
python -W error::ResourceWarning -W error::DeprecationWarning -EB dev/run_tests.py --ci-jobs 4 --ci-platform-strict
if ($LASTEXITCODE) { throw 'Python tests failed' }
$scratch = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
foreach ($run in 'one', 'two') {
    python -EB dev/run_showcase.py --output "$scratch/$run"
    if ($LASTEXITCODE) { throw "Showcase run $run failed" }
}
function Get-ShowcaseHashes($directory) {
    Get-ChildItem -LiteralPath $directory -Recurse -File -Force | ForEach-Object {
        $relative = [IO.Path]::GetRelativePath($directory, $_.FullName)
        $hash = Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256
        "$relative $($hash.Hash)"
    }
}
if (Compare-Object (Get-ShowcaseHashes "$scratch/one") (Get-ShowcaseHashes "$scratch/two") -CaseSensitive) {
    throw 'Showcase outputs differ'
}
```

### Release checks

Resolve confirmed leaks and review warnings. Keep local settings, machine
paths and raw benchmark output out of commits. Check release notes with
`python3 -EB dev/privacy.py --stdin < "$notes"` in a POSIX shell, keeping
the notes file outside the checkout.

From a clean candidate commit, check the Git tree, Cargo package and source
archive. Use `python` in place of `python3` on Windows.

```sh
cargo +1.85.0 package --offline
git archive --format=zip -o target/strfence-source.zip HEAD
python3 -EB dev/privacy.py --history --archive target/package/strfence-0.0.4.crate --archive target/strfence-source.zip
```

Target `develop` with focused changes and regression tests. Update the
[README](README.md), [architecture guide](docs/architecture.md) and
[changelog](CHANGELOG.md) when behavior or verification changes. Integrate
verified changes through `develop` into `main`. Run checks on a pull request
or a `review/` branch before advancing a protected branch. Preserve
`V0.0.004`, `V0.0.003`, `V0.0.002`, `V0.0.001`, and the historical `v0.1.0`
tag. Keep registry publication disabled unless a separate release decision
changes it. See the [launch checklist](docs/launch.md).

## Licensing

Contributions are dual licensed under the [MIT License](LICENSE-MIT) and
the [Apache License, Version 2.0](LICENSE-APACHE).

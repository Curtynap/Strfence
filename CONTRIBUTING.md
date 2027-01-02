# Contributing to Strfence

Strfence helps Rust developers enforce hard UTF-8 and UTF-16 text budgets —
truncating to a byte, line, or word preview, splitting into lossless chunks, or
formatting directly via `core::fmt::Write` across strings, raw bytes, live
streams, JSON, CSV, URL, XML/HTML, and C FFI — in one dependency-free,
`#![no_std]`, `#![forbid(unsafe_code)]`, zero-allocation crate. The current
release tag is `V0.0.00402`.

Strfence is open source under the [MIT](LICENSE-MIT) and
[Apache 2.0](LICENSE-APACHE) licenses, and outside contributions are welcome.
Open an issue before starting a large change. Small fixes can go straight to a
pull request against `develop`.

New to the project? Read [the developer pitch and roadmap](docs/pitch.md) for
the problem statement, comparison against `std::str::floor_char_boundary`, and
planned milestones. Use [the security policy](SECURITY.md) for confidential
bug reports and [the conduct policy](CODE_OF_CONDUCT.md) for other sensitive
concerns.

## Where contributors can help

The entire Rust core is under 13,000 lines across fourteen focused `no_std`
modules, so you can read it quickly and own a self-contained track:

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
- **Release polish:** API ergonomics review, documentation, and closing the
  open items in [the launch checklist](docs/launch.md).

## Contributions made with AI tools

AI-generated and AI-assisted changes are welcome, and they meet the same bar as
any other change. Fill in the "AI disclosure" section of the pull request
template, and add an `Assisted-by: <tool>` trailer to the commits involved. You
are responsible for every line you submit. Read
[the AI contribution policy](docs/AI_CONTRIBUTIONS.md) before your first one.

## Codebase map

| Path | Responsibility |
| --- | --- |
| `src/lib.rs` | `truncate_str` / `truncate_utf8` (`clamp_*` aliases), safe SIMD tail validator, `floor_char_boundary` and `floor_char_boundary_utf8`, suffix & scalar-count clamping |
| `src/chunk.rs` | Lossless complete-input chunking (`chunk_str`, `chunk_utf8`, `Chunks`, `ChunkError`) |
| `src/stream.rs` | `StreamChunker`, `StreamClamper` with optional truncation suffix, `Utf8StreamValidator`, `clamp_prefix_end`, plus optional `std` `ChunkWriter` and reader adapters |
| `src/preview.rs` | Line-boundary (LF/CRLF, no orphan `\r`), combined line/byte cap, and Unicode-whitespace word-boundary previews, each with a suffix form |
| `src/markdown.rs`, `src/markdown/chunk.rs` | CommonMark block scanner with previews that close an open code fence (`clamp_str_markdown`), and lossless chunks that close and reopen one (`chunk_str_markdown`) |
| `src/utf16.rs` | Zero-allocation UTF-16 code-unit counting (`utf16_len`) and clamping (`clamp_str_utf16`, `clamp_utf8_utf16`, `*_for_suffix`) |
| `src/writer.rs` | Infallible zero-allocation bounded `core::fmt::Write` (`BoundedWriter`, `BoundedWriteResult`) with optional truncation suffix |
| `src/stream_encode.rs` | Infallible zero-allocation streaming encoded & C-FFI `core::fmt::Write` writers (`BoundedJsonWriter`, `BoundedUrlWriter`, `BoundedXmlWriter`, `BoundedCStrWriter`), all with an optional truncation suffix |
| `src/json.rs` | Single-pass RFC 8259 JSON-escaped byte-budget clamping and zero-allocation writers |
| `src/csv.rs` | Single-pass RFC 4180 CSV field quoting, byte-budget clamping, and zero-allocation writers |
| `src/url.rs` | Single-pass RFC 3986 percent-encoded byte-budget clamping and zero-allocation encoders |
| `src/xml.rs` | Single-pass XML/HTML 5-entity escaped byte-budget clamping and zero-allocation writers |
| `src/cstr.rs` | NUL-fenced (`write_cstr_prefix`, `UntilNulPlan` planners, `*_for_suffix`) and `\0`-to-U+FFFD (`write_nul_sanitized`) C-FFI buffers |
| `src/hygiene.rs` | Opt-in Trojan Source bidi (`CVE-2021-42574`), terminal control, `U+2028`/`U+2029`, and bare-`\r` inspection |
| `tests/property_invariants.rs` | Zero-dependency deterministic cross-module property, tightness, `Utf8Error` parity, streaming, and `Debug` secret-redaction suite |
| `tests/vectors.rs`, `tests/support/` | Shared cross-language test vectors: `support/corpus.rs` derives every expected output from the public core and requires an oracle in the same file, which does not use the crate, to agree, `support/vectors.rs` is the std-only schema shared with `bindings/c/tests/vectors_ffi.rs`, and `support/strfence-vectors.tsv` is the checked-in golden (regenerate with `STRFENCE_UPDATE_VECTORS=1 cargo test --test vectors -- --ignored`). A new op needs a case list and an oracle rule in `corpus.rs` and a mapping in each binding's vector test |
| `examples/` | Packaged `diagnostic_preview` CLI (`--batch`), `chunk_bench`, and `strfence_bench` |
| [`bindings/c/`](bindings/c/README.md) | Standalone zero-dependency C99/C11 FFI crate (`strfence-ffi`), header [`bindings/c/include/strfence.h`](bindings/c/include/strfence.h), Rust FFI tests, and C smoke suite |
| [`bindings/python/`](bindings/python/README.md) | Standalone PyO3 Python bindings (`strfence-py` / `strfence`), `.pyi` type stubs, and `unittest` suite |
| `dev/` | Offline showcase, Cargo/Clippy capture helpers, `path-consumer` zero-alloc fixture, speed cases, and privacy scanner |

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
- Look for slowdowns before a pull request, on macOS or on Linux with Valgrind:
  `python3 -EB dev/speed.py --base "$(git merge-base HEAD origin/develop)"`.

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
cargo +stable fmt --manifest-path dev/speed/Cargo.toml --check
cargo +stable clippy --offline --all-targets --no-default-features -- -D warnings -D clippy::pedantic
cargo +stable clippy --offline --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo +stable clippy --offline --locked --manifest-path dev/path-consumer/Cargo.toml --target-dir target/path-consumer --all-targets -- -D warnings -D clippy::pedantic
cargo +stable clippy --offline --locked --manifest-path dev/speed/Cargo.toml --target-dir target/speed --all-targets --all-features -- -D warnings -D clippy::pedantic
```

### C99/C11 FFI bindings (`bindings/c`)

Run the offline FFI Rust tests, formatter, and Clippy, then build the release
static library and run the smoke test through the driver, which uses `cc`
and `c++` on POSIX hosts and MSVC through `vswhere` on Windows. The driver
links and runs the smoke test as strict C11 and then as strict C99, C17,
C++17, and C++20 (MSVC has no C99 mode, so the Windows matrix is C11, C17,
C++17, and C++20), enforcing the compatibility promise of the header:

```sh
cargo +stable test --offline --manifest-path bindings/c/Cargo.toml
cargo +stable test --release --offline --manifest-path bindings/c/Cargo.toml
cargo +1.85.0 test --offline --manifest-path bindings/c/Cargo.toml
cargo +1.85.0 test --release --offline --manifest-path bindings/c/Cargo.toml
cargo +stable fmt --manifest-path bindings/c/Cargo.toml --check
cargo +stable clippy --offline --manifest-path bindings/c/Cargo.toml --all-targets -- -D warnings

python3 -EB dev/c_smoke.py --toolchain stable
```

Install the header and static library into a prefix together with pkg-config
and CMake package metadata. With `--verify`, the same command then builds and
runs the smoke test through `pkg-config` and `find_package(strfence CONFIG)` as
a consumer would (using whichever of the two tools is installed):

```sh
prefix=$(mktemp -d)
python3 -EB dev/install_c_bindings.py --prefix "$prefix" --toolchain stable --skip-build --verify
rm -rf -- "$prefix"
```

The sanitizer job is advisory and needs the pinned nightly from
`.github/workflows/ci.yml`. It covers the `unsafe` C FFI glue in `bindings/c`
only. No sanitizer runs on the `unsafe` code in `bindings/python/src`
(lifetime-extended buffers, unchecked UTF-8 views, lent scratch, and
`Send`/`Sync` impls), so review changes there by hand and cover them in
`bindings/python/tests`. Never build an unchecked `&str` over memory that Python
code can still write:

```sh
rustup toolchain install nightly-2026-12-30 --profile minimal --component miri --component rust-src
cargo +nightly-2026-12-30 miri test --offline --manifest-path bindings/c/Cargo.toml --target-dir target/miri
RUSTFLAGS="-Zsanitizer=address" cargo +nightly-2026-12-30 test --offline --manifest-path bindings/c/Cargo.toml --target aarch64-apple-darwin --target-dir target/asan
python3 -EB dev/c_smoke.py --compiler clang --cxx clang++ --extra-flags "-fsanitize=undefined,float-divide-by-zero -fno-sanitize-recover=all"
```

Use `--target x86_64-unknown-linux-gnu` for the AddressSanitizer run on Linux.
Pass `--cxx clang++` whenever the library is built with `clang`, so the C++
modes of the smoke matrix link the matching sanitizer runtime.

### Python bindings (`bindings/python`)

Build a wheel from the checkout with the PEP 517 backend (`maturin` is fetched
into the build isolation environment; nothing is installed globally), then let
the verifier install it into a throwaway directory and run the `unittest` suite
against the installed package. The sdist is standalone, so the same check works
from a built sdist instead of the checkout:

```sh
cargo +stable fmt --manifest-path bindings/python/Cargo.toml --check
cargo +stable fetch --locked --manifest-path bindings/python/Cargo.toml
PYO3_PYTHON=$(command -v python3) cargo +stable test --locked --offline --no-default-features --manifest-path bindings/python/Cargo.toml
PYO3_PYTHON=$(command -v python3) cargo +stable clippy --locked --offline --manifest-path bindings/python/Cargo.toml --all-targets -- -D warnings

scratch=$(mktemp -d)
python3 -m pip wheel --no-deps --wheel-dir "$scratch/wheel" ./bindings/python
python3 -EB dev/verify_wheel.py --wheel "$scratch"/wheel/*.whl --tests bindings/python/tests
python3 -m pip install 'maturin>=1.7,<2.0'
maturin sdist --out "$scratch/sdist" -m bindings/python/Cargo.toml
python3 -m pip wheel --no-deps --wheel-dir "$scratch/from-sdist" "$scratch"/sdist/strfence-*.tar.gz
python3 -EB dev/verify_wheel.py --wheel "$scratch"/from-sdist/*.whl --tests bindings/python/tests
rm -rf -- "$scratch"
```

On Windows, use `python` in place of `python3`. Keep compiled extension
artifacts out of the checkout; `dev/verify_wheel.py` installs only into
temporary directories and never stages files into `bindings/python/python`.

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
python3 -EB dev/privacy.py --history --archive target/package/strfence-0.0.402.crate --archive target/strfence-source.zip
```

Target `develop` with focused changes and regression tests. Update the
[README](README.md), [architecture guide](docs/architecture.md) and
[changelog](CHANGELOG.md) when behavior or verification changes. Integrate
verified changes through `develop` into `main`. Run checks on a pull request
or a `review/` branch before advancing a protected branch. Preserve the
released `V0.0` tags and the historical `v0.1.0` tag. Keep registry publication
disabled unless a separate release decision changes it. See the
[launch checklist](docs/launch.md).

## Licensing

Contributions are dual licensed under the [MIT License](LICENSE-MIT) and
the [Apache License, Version 2.0](LICENSE-APACHE).

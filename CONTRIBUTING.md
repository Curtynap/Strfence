# Contributing to Strfence

Strfence helps Rust developers truncate UTF-8 text or split it into lossless
chunks under a byte limit. Keep both operations easy to use on a complete
input and on streams. The repository and its first official release,
`V0.0.001`, are private until the owner opens the project to the public.

## Design constraints

- Support Rust 1.85 (edition 2024) and the latest stable compiler. Keep the
  core dependency-free, `#![no_std]`, `#![forbid(unsafe_code)]` and free of
  heap allocations. Document allocation in optional `std` readers.
- Preserve the `clamp_*` aliases. Both `truncate_utf8` and `clamp_utf8` must
  report the same errors as `core::str::from_utf8` on the entire input,
  including invalid bytes after a truncation point.
- Return borrowed chunks on scalar boundaries. Test reassembly, impossible
  limits, split reads, early flushes and recovery after malformed input.
  Keep stream memory bounded by the caller's buffer and fixed bookkeeping.
- Measure speed changes on comparable inputs and keep the allocation tests
  passing. Avoid adding panic paths to hot loops or inhibiting vectorization
  of UTF-8 validation. The test suites and benchmarks must run offline.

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
cargo +stable clippy --offline --locked --manifest-path dev/path-consumer/Cargo.toml --all-targets -- -D warnings -D clippy::pedantic
```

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

### Private release checks

Run `python3 -EB dev/privacy.py` before pushing. Resolve confirmed leaks and
review warnings. Keep local settings, machine paths and raw benchmark output
out of commits. Report sensitive concerns privately to the repository owner
as described in [SECURITY.md](SECURITY.md).

From a clean candidate commit, check the Git tree, Cargo package and source
archive. Use `python` in place of `python3` on Windows.

```sh
cargo +1.85.0 package --offline
git archive --format=zip -o target/strfence-source.zip HEAD
python3 -EB dev/privacy.py --rev HEAD --archive target/package/strfence-0.0.1.crate --archive target/strfence-source.zip
```

Target `develop` with focused changes and regression tests. Update the
[README](README.md), [architecture guide](docs/architecture.md) and
[changelog](CHANGELOG.md) when behavior or verification changes. Integrate
verified releases through `develop` into `main`. For the private release,
use GitHub tag `V0.0.001` and Cargo version `0.0.1` with `publish = false`.
Preserve the historical `v0.1.0` tag. Registry publication and public
documentation hosting remain disabled.

## Licensing

Contributions are dual licensed under the [MIT License](LICENSE-MIT) and
the [Apache License, Version 2.0](LICENSE-APACHE).

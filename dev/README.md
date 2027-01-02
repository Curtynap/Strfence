# Strfence developer tools

Use these tools to check UTF-8 truncation, lossless chunking and optional
diagnostic workflows. Run commands from the repository root. The
`V0.0.00402` release uses Cargo version `0.0.402`. The Cargo package excludes
`dev/`. The Git source archive includes this directory.

See [contributing](../CONTRIBUTING.md) for the Rust 1.85 and stable test
matrix, PowerShell commands, repeatability checks and release checks.
See [SECURITY.md](../SECURITY.md) and [CODE_OF_CONDUCT.md](../CODE_OF_CONDUCT.md).

## Privacy checks

Run `python3 -EB dev/privacy.py --worktree --staged --history` before
pushing. Use `python` on Windows if that is your Python 3 command. The
[pre-push hook](../.githooks/pre-push) checks proposed Git updates.
See [setup instructions](../CONTRIBUTING.md#before-your-first-push).

| Option | What it checks |
| --- | --- |
| `--worktree` | Tracked files and untracked sources, including local IDE settings |
| `--staged` | Index contents, even if the working copy has changed again |
| `--history` | All reachable commits, branches, tags, identities, paths and blobs in a full clone |
| `--repository PATH --history` | Another clone or a separate bare publication repository |
| `--rev HEAD` | One committed tree |
| `--archive PATH` | A Cargo package, zip or tar file, including member names |
| `--stdin` | Text such as release notes piped in on standard input |

For additional private terms, set `STRFENCE_PRIVACY_TERMS` locally to the
absolute path of a UTF-8 file outside the checkout, one term per line.
Keep it owner-only. Use synthetic markers in regression tests. Do not pass
private terms to pull requests or commit real names. A new clone needs
its own local setup. Review warnings and resolve errors before sharing.
The checks cannot certify deleted server objects, other clones, or unknown
references. Keep raw diagnostics and machine information outside the tree.

## Benchmarks

Measure truncation, complete chunking and time to first live output on
stable Rust. Record the compiler version, inputs, median and 95th percentile
latency, throughput and allocation counts. The locked consumer tests enforce
zero allocations in the core.

```sh
rustc +stable -vV
cargo +stable run --release --offline --example chunk_bench
cargo +stable test --release --offline --locked --manifest-path dev/path-consumer/Cargo.toml --target-dir target/path-consumer
```

For comparisons against the existing 57 `clamp_utf8` cases, use the original
harness with a fresh output directory. Its `--help` describes the separate
CLI and paired comparison modes.

```sh
scratch=$(mktemp -d)
RUSTUP_TOOLCHAIN=stable python3 -EB dev/benchmark_strfence.py --only clamp --output "$scratch/clamp"
```

### Speed of every function

The cases in `dev/speed/` call every kind of function in the crate, and the
main C functions, with 30 bytes and with 4 KB of text. Each case checks its
result first. A name with `/std` does the same with the standard library.

`dev/speed.py` counts the instructions of one call, which other work on the
machine hardly changes. With `--base`, it builds the same cases with the
library of another revision too, and fails if a case needs over 10 % and over
20 instructions more than there. A case is new if that library lacks the
function or gives another result. On Linux, install Valgrind, whose count is
exact. On macOS, two runs differ by less than 1 %.

```sh
python3 -EB dev/speed.py --base "$(git merge-base HEAD origin/develop)"
cargo +stable run --release --offline --locked --manifest-path dev/speed/Cargo.toml --target-dir target/speed -- time
python3 -EB dev/speed_python.py --site "$site"
```

The second command prints nanoseconds. Look at both when you tune a function,
because fewer instructions can still take more time. A few times double from
one run to the next, so repeat them. Only the times include the full cost of
allocating memory, which most `/std` cases do. The third command compares the
Python package with plain Python, where `pip install --target "$site"` has put
a wheel.

The [speed workflow](../.github/workflows/speed.yml) runs the first command
for every pull request, and the second on five kinds of machines for every
release tag and whenever someone starts it by hand.

### Platform benchmark and Windows instructions

`benchmark_platform.py` times a compiler error and its repair in a scratch
copy of the path consumer. Before timing, it checks that Cargo and rustc in
the build directory match the recorded versions. Pin the same installed
toolchain for the entire run. Compare timings using the same platform,
compiler, worker count and source hashes.

The platform benchmark requires LF endings for its inputs only. These are
the root manifest, README, Rust files under `src/`, and the path consumer's
manifest, lockfile and `src/main.rs`. Other files retain normal Git settings.
On macOS or Linux with LF inputs, use a temporary output directory.

```sh
scratch=$(mktemp -d)
RUSTUP_TOOLCHAIN=stable python3 -EB dev/benchmark_platform.py --jobs 2 --output "$scratch/results"
```

For Windows, use a native Python interpreter and Rust toolchain with
PowerShell 7. This example benchmarks the committed revision in a temporary
directory with LF inputs, even when the working tree uses CRLF. To test
local edits with LF, pass `--repo .` instead of `--repo $scratch`.

```powershell
$scratch = New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString()))
git -c core.autocrlf=false -c core.eol=lf archive --format=tar -o "$scratch/source.tar" HEAD
if ($LASTEXITCODE) { throw 'Source archive failed' }
tar -xf "$scratch/source.tar" -C $scratch
if ($LASTEXITCODE) { throw 'Source extraction failed' }
$previousToolchain = $env:RUSTUP_TOOLCHAIN
try {
    $env:RUSTUP_TOOLCHAIN = 'stable'
    python -EB dev/benchmark_platform.py --mode windows --repo $scratch --jobs 2 --output "$scratch/results"
    if ($LASTEXITCODE) { throw 'Platform benchmark failed' }
} finally {
    $env:RUSTUP_TOOLCHAIN = $previousToolchain
}
```

Read `results/summary.json` in that temporary directory. A successful pair
reports two verified repairs, one for a cold build and one for a warm build.

## Python Version Policy

- **Python 3.9+** supports the privacy check and standalone CLIs (`cargo_diagnostic.py`,
  `preview_captures.py`, `build_preview_captures.py`, `capture_clippy.py`,
  `clippy_json.py`, `verify_benchmark_archive.py`,
  `diagnostic-preview-trial.py`, `step-summary-trial.py`) and offline
  benchmark/qualification harnesses (`benchmark_strfence.py`,
  `benchmark_platform.py`, `qualify_grouped_previews.py`, `speed.py`,
  `speed_python.py`).
- **Python 3.11+** with the standard library's `tomllib` supports manifest compatibility parsing
  (`cargo_compatibility.py`), deterministic showcase (`run_showcase.py`), and
  CI test runs (`run_tests.py --ci-jobs`).

## Importing Helpers with `PYTHONPATH=dev`

To import modules from this directory in Python scripts or interactive
sessions without installing a wheel, run with `PYTHONPATH=dev` from the
repository root.

```sh
PYTHONPATH=dev python3 -c "from cargo_diagnostic import select_diagnostic; print(select_diagnostic)"
```

PowerShell 7 users can load the same module for a single command without
changing the session's environment.

```powershell
python -c "import sys; sys.path.insert(0, 'dev'); from cargo_diagnostic import select_diagnostic; print(select_diagnostic)"
```

## File inventory

### Supported CLIs and libraries

| File | Purpose |
| --- | --- |
| `dev/privacy.py` | Check staged changes, source trees, full history and release archives for internal references and personal details. |
| `dev/cargo_diagnostic.py` | Select the first usable rendered compiler error from Cargo JSON stdout, with optional `--triage-stderr` fallback for lockfile and local-dependency errors. |
| `dev/preview_captures.py` | Group selector and preview runner for multiple saved captures (`--max-bytes`, `--capture-max-bytes`, `--triage-stderr`, `--batch-preview`). |
| `dev/build_preview_captures.py` | Build `examples/diagnostic_preview.rs` via Cargo JSON artifact receipts and delegate directly to `preview_captures.py`. |
| `dev/capture_clippy.py` | Split `cargo clippy --message-format=json` into native JSONL and ordinary human-readable output locally. Use `--check-only` in CI to discard both streams while enforcing the warning policy. |
| `dev/clippy_json.py` | Strict JSON record decoder that rejects duplicate keys at any nesting depth. |
| `dev/cargo_compatibility.py` | Pure in-memory reader attributing a crate's MSRV from `Cargo.toml`, workspace inheritance, or explicit `README.md` declarations (Python 3.11+). |
| `dev/diagnostic-preview-trial.py` | Offline Cargo diagnostic trial measuring real compiler diagnostics and lockfile fallback behavior. |
| `dev/step-summary-trial.py` | Compare fixed-cap and destination-aware Markdown step-summary policies using `diagnostic_preview` (`--batch` / `--batch-size-bound`). |
| `dev/c_smoke.py` | Build the `bindings/c` release static library and compile, link, and run the smoke test on any host as strict C11 and then as every `STANDARDS` mode (strict C99, C17, C++17, and C++20; `cc`/`c++` on POSIX through `--compiler`/`--cxx`, MSVC through `vswhere` on Windows, which has no C99 mode so it runs C11, C17, C++17, and C++20). |
| `dev/install_c_bindings.py` | Install the `bindings/c` header and static library into a prefix with pkg-config and CMake package metadata; `--verify` builds and runs the smoke test as a consumer of the fresh prefix. |
| `dev/verify_wheel.py` | Inspect a built `strfence` wheel (extension module, `py.typed`, stub, `RECORD`, licenses, metadata), install it into a temporary directory, and run the `unittest` suite against the installed package. |

### Benchmarks, qualification, showcase and archive verification

| File | Purpose |
| --- | --- |
| `dev/benchmark_strfence.py` | Offline benchmark harness for `examples/strfence_bench.rs` and `examples/diagnostic_preview.rs` (single-shot, `--batch`, `--batch-size-bound`, `--stress-fields`, and counterbalanced `ABBABAAB` A/B comparisons). |
| `dev/benchmark_platform.py` | Native platform Cargo workflow benchmark measuring first-error and verified-recovery timing on isolated path-consumer fixtures. |
| `dev/speed.py` | Count the instructions of every case in `dev/speed/` with Valgrind or macOS's `time`, and fail on slowdowns against `--base REVISION`. |
| `dev/speed_python.py` | Compare the Python package in `--site DIR` with plain Python on strings that were never used before. |
| `dev/qualify_grouped_previews.py` | Qualify grouped preview delivery against real offline Cargo failures (`--rehearse` dry run supported). |
| `dev/run_showcase.py` | Four-stage offline showcase covering truncation, reassembly, fragmented input and recovery. Produces byte-for-byte repeatable artifacts, checksums, and a sealed `.tar.gz` archive. |
| `dev/verify_benchmark_archive.py` | Stream-oriented verifier for `ledger.json`-first `.tar.gz` archives pinned by an external SHA-256 digest. |

### Test runner, unit and integration tests

| File | Purpose |
| --- | --- |
| `dev/run_tests.py` | Supervised unittest runner supporting serial local mode, parallel LPT `--ci-jobs` zero-skip mode, and `--ci-platform-strict` OS-skip allowlisting. |
| `dev/test_benchmark_platform.py` | Tests for `benchmark_platform.py`. |
| `dev/test_benchmark_strfence.py` | Tests for `benchmark_strfence.py`, `strfence_bench` schema validation, `--stress-fields`, and A/B comparisons. |
| `dev/test_build_preview_captures.py` | Tests for `build_preview_captures.py` Cargo receipt parsing and forwarding. |
| `dev/test_capture_clippy.py` | Tests for `capture_clippy.py` exit codes (`0`/`3`/`4`), streaming writes, and Bash CI pipelines. |
| `dev/test_cargo_compatibility.py` | Tests for `cargo_compatibility.py` manifest, workspace, README, and conflict handling. |
| `dev/test_cargo_diagnostic.py` | Tests for `cargo_diagnostic.py` selection and stderr dependency-resolution triage. |
| `dev/test_clippy_json.py` | Tests for `clippy_json.py` strict duplicate-key rejection. |
| `dev/test_docs.py` | Checks relative links and heading anchors in every Markdown file, keeps the AI contribution policy and pull request template in step, and pins the core-size, install, and `unsafe`-coverage claims. |
| `dev/test_preview_captures.py` | Tests for `preview_captures.py` grouped preview, per-capture caps, and batch fallback. |
| `dev/test_privacy.py` | Synthetic checks for private content, filenames, archive members and sanitized reports. |
| `dev/test_qualify_grouped_previews.py` | Tests for `qualify_grouped_previews.py` qualification and `--rehearse`. |
| `dev/test_showcase.py` | Tests for `run_showcase.py` fail-closed guards, 2-run byte-for-byte repeatability, and `--renderer`. |
| `dev/test_speed.py` | Tests for `speed.py` counting, comparison rule, table and older libraries, for `speed_python.py`, and for the safety of the speed workflow. |
| `dev/test_step_summary_trial.py` | Tests for `step-summary-trial.py` budget reservation and export modes. |
| `dev/test_verification_entrypoints.py` | Verification commands, CI workflow, package link integrity and repository privacy checks. |
| `dev/test_verify_benchmark_archive.py` | Tests for `verify_benchmark_archive.py` receipt validation, header memory release, and tamper rejection. |
| `dev/test_c_abi.py` | Compares every struct field, status code, and prototype in `strfence.h` with the Rust definitions in `bindings/c/src/lib.rs`, in both directions. |
| `dev/test_c_smoke.py` | Tests for `c_smoke.py` platform commands, the C99/C11/C17/C++17/C++20 standards matrix (builders, MSVC batch generation, and a mocked `main()` that pins the five build-and-run invocations), `native-static-libs` parsing, the header contract that every `strfence_*` declaration and every struct field carries its own `/** */` doc comment and that the doc of every `*_len` / `max_*` parameter states its unit, and the CI C-FFI, installer, and sanitizer wiring. |
| `dev/test_install_c_bindings.py` | Tests for `install_c_bindings.py` metadata rendering, consumer verification, CI wiring, and a real install into a temporary prefix (requires Cargo). |
| `dev/test_verify_wheel.py` | Tests for `verify_wheel.py` archive inspection plus the `bindings/python` packaging contract (license copies, `license-files`, committed lockfile, wheel-verifying CI job). |

### C FFI consumer fixture

| File | Purpose |
| --- | --- |
| `dev/c-consumer/CMakeLists.txt` | Reference CMake consumer doing `find_package(strfence CONFIG REQUIRED)` and linking `strfence::strfence` into the C smoke test; used by `dev/install_c_bindings.py --verify`. |

### Separate path-consumer Cargo fixture

| File | Purpose |
| --- | --- |
| `dev/path-consumer/Cargo.toml` | Separate Cargo package consuming `strfence = { path = "../.." }`. |
| `dev/path-consumer/Cargo.lock` | Locked dependency graph for offline `--locked` verification. |
| `dev/path-consumer/src/main.rs` | Minimal `#![forbid(unsafe_code)]` binary using `strfence::clamp_utf8`. |
| `dev/path-consumer/tests/clamp_allocations.rs` | Counts allocation requests during core operations on valid and malformed inputs, including 1 MiB cases. |

### Separate Cargo crate with the speed cases

| File | Purpose |
| --- | --- |
| `dev/speed/Cargo.toml` | Separate Cargo package with the crate and `strfence-ffi` as path dependencies. |
| `dev/speed/Cargo.lock` | Locked dependency graph for offline `--locked` builds. |
| `dev/speed/src/main.rs` | The `speed` program: `list`, `run CASE COUNT` and `time`. |
| `dev/speed/src/cases.rs` | The table of functions and texts. Functions in one group have to give the same result. |
| `dev/speed/src/reuse.rs` | The allocator for `dev/speed.py`, which makes counts repeat on macOS. |

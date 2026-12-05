# Strfence `dev/` Tooling Inventory

This directory holds repository-only developer tools, benchmarks, verification
harnesses, Python test suites, and the separate `path-consumer` Cargo fixture.
None of `dev/` is included in the published `strfence` crate package.

## Python Version Policy

- **Python 3.9+:** Core standalone CLIs (`cargo_diagnostic.py`,
  `preview_captures.py`, `build_preview_captures.py`, `capture_clippy.py`,
  `clippy_json.py`, `verify_benchmark_archive.py`,
  `diagnostic-preview-trial.py`, `step-summary-trial.py`) and offline
  benchmark/qualification harnesses (`benchmark_strfence.py`,
  `benchmark_platform.py`, `qualify_grouped_previews.py`).
- **Python 3.11+ (stdlib `tomllib`):** Manifest compatibility parsing
  (`cargo_compatibility.py`), deterministic showcase (`run_showcase.py`), and
  zero-skip CI test runs (`run_tests.py --ci-jobs`).

## Importing Helpers with `PYTHONPATH=dev`

To import modules from this directory in Python scripts or interactive
sessions without installing a wheel, run with `PYTHONPATH=dev` from the
repository root:

```sh
PYTHONPATH=dev python3 -c "from cargo_diagnostic import select_diagnostic; print(select_diagnostic)"
```

## File Inventory (31 Tooling, Test, and Fixture Files)

Excluding this `dev/README.md` index, `dev/` contains 31 files:

### Supported CLIs and Libraries (8)

| File | Purpose |
| --- | --- |
| `dev/cargo_diagnostic.py` | Select the first usable rendered compiler error from Cargo JSON stdout, with optional `--triage-stderr` fallback for lockfile and local-dependency errors. |
| `dev/preview_captures.py` | Group selector and preview runner for multiple saved captures (`--max-bytes`, `--capture-max-bytes`, `--triage-stderr`, `--batch-preview`). |
| `dev/build_preview_captures.py` | Build `examples/diagnostic_preview.rs` via Cargo JSON artifact receipts and delegate directly to `preview_captures.py`. |
| `dev/capture_clippy.py` | Split `cargo clippy --message-format=json` into native JSONL and ordinary human-readable output with `--deny-warnings` and `--check-build-finished` exit policies. |
| `dev/clippy_json.py` | Strict JSON record decoder that rejects duplicate keys at any nesting depth. |
| `dev/cargo_compatibility.py` | Pure in-memory reader attributing a crate's MSRV from `Cargo.toml`, workspace inheritance, or explicit `README.md` declarations (Python 3.11+). |
| `dev/diagnostic-preview-trial.py` | Offline Cargo diagnostic trial measuring real compiler diagnostics and lockfile fallback behavior. |
| `dev/step-summary-trial.py` | Compare fixed-cap and destination-aware Markdown step-summary policies using `diagnostic_preview` (`--batch` / `--batch-size-bound`). |

### Benchmark, Qualification, Showcase, and Archive Verifier (5)

| File | Purpose |
| --- | --- |
| `dev/benchmark_strfence.py` | Offline benchmark harness for `examples/strfence_bench.rs` and `examples/diagnostic_preview.rs` (single-shot, `--batch`, `--batch-size-bound`, `--stress-fields`, and counterbalanced `ABBABAAB` A/B comparisons). |
| `dev/benchmark_platform.py` | Native platform Cargo workflow benchmark measuring first-error and verified-recovery timing on isolated path-consumer fixtures. |
| `dev/qualify_grouped_previews.py` | Qualify grouped preview delivery against real offline Cargo failures (`--rehearse` dry run supported). |
| `dev/run_showcase.py` | Deterministic 4-stage offline capability showcase producing byte-for-byte repeatable artifacts, checksums, and a sealed `.tar.gz` archive. |
| `dev/verify_benchmark_archive.py` | Stream-oriented verifier for `ledger.json`-first `.tar.gz` archives pinned by an external SHA-256 digest. |

### Test Runner and Unit / Integration Tests (14)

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
| `dev/test_preview_captures.py` | Tests for `preview_captures.py` grouped preview, per-capture caps, and batch fallback. |
| `dev/test_qualify_grouped_previews.py` | Tests for `qualify_grouped_previews.py` qualification and `--rehearse`. |
| `dev/test_showcase.py` | Tests for `run_showcase.py` fail-closed guards, 2-run byte-for-byte repeatability, and `--renderer`. |
| `dev/test_step_summary_trial.py` | Tests for `step-summary-trial.py` budget reservation and export modes. |
| `dev/test_verification_entrypoints.py` | Verification entrypoint, CI workflow, `.crate` link-integrity, and OSS hygiene leak-guard tests. |
| `dev/test_verify_benchmark_archive.py` | Tests for `verify_benchmark_archive.py` receipt validation, header memory release, and tamper rejection. |

### Separate Path-Consumer Cargo Fixture (4)

| File | Purpose |
| --- | --- |
| `dev/path-consumer/Cargo.toml` | Separate Cargo package consuming `strfence = { path = "../.." }`. |
| `dev/path-consumer/Cargo.lock` | Locked dependency graph for offline `--locked` verification. |
| `dev/path-consumer/src/main.rs` | Minimal `#![forbid(unsafe_code)]` binary using `strfence::clamp_utf8`. |
| `dev/path-consumer/tests/clamp_allocations.rs` | Live global-allocator test proving zero heap allocations across valid and malformed inputs up to 1 MiB. |

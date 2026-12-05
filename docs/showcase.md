# Strfence Offline Capability Showcase

`dev/run_showcase.py` runs a single-command, offline, byte-for-byte repeatable verification of Strfence's core UTF-8 clamping library, Cargo diagnostic/preview tooling, Clippy JSON capture and strict duplicate-field decoding pipeline, and sealed archive integrity verifier.

All build intermediates stay inside an isolated temporary directory, and all retained evidence is written exclusively to a fresh `--output <dir>` without modifying the repository working tree. Pass `--renderer <path>` to reuse a prebuilt `diagnostic_preview` executable instead of compiling one in scratch. The command fails closed (exit `1`) if `--output` already exists or is a symlink, if `--renderer` does not exist, or if run on Python `<3.11`, and removes any partial `--output` directory on mid-run failure.

## Prerequisites

- **Python 3.11+** (stdlib `tomllib` is required for `dev/cargo_compatibility.py` and zero-skip CI test runs; running under Python `<3.11` fails fast with an actionable diagnostic).
- **Rust 1.85+** (`cargo` and `rustc`) discovered via `CARGO`/`RUSTC`, `PATH`, or `CARGO_HOME/bin` (preserving `RUSTUP_HOME` and `RUSTUP_TOOLCHAIN`). All Cargo steps execute with `CARGO_NET_OFFLINE=true`.

## Quick Start

```bash
python3 -EB dev/run_showcase.py --output /tmp/strfence-showcase-run1
```

When using an isolated Rust installation (for example, without modifying global `~/.cargo`):

```bash
RUSTUP_HOME="$RUST_DIR/rustup" \
CARGO_HOME="$RUST_DIR/cargo" \
PATH="$RUST_DIR/cargo/bin:$PATH" \
CARGO_NET_OFFLINE=true \
python3 -EB dev/run_showcase.py --output /tmp/strfence-showcase-run1
```

## Stages Exercised

| Stage | Components Exercised | What Is Verified |
| --- | --- | --- |
| **1. Core UTF-8 clamping** | `strfence::clamp_utf8`, `examples/diagnostic_preview.rs`, `dev/step-summary-trial.py` | Single-shot ASCII fit, 2/3/4-byte UTF-8 boundary backoff (`é`, `雪`, `🦀`), `--max-bytes 0`, late invalid UTF-8 rejection past cap, oversized (`1 MiB + 1`) rejection, `--batch` framed parity with single-shot, `--batch-size-bound` length bound, and multi-slot destination-aware summary export. |
| **2. Cargo diagnostic & grouped preview** | `dev/cargo_diagnostic.py`, `dev/preview_captures.py`, `dev/qualify_grouped_previews.py`, `dev/cargo_compatibility.py` | Real offline `cargo check --message-format=json` failures spanning `<4096` and `>4096` byte rendered diagnostics, real `--locked` mismatch triage plus canonical lockfile and workspace-dependency fallback views, single vs `--batch-preview` grouped output parity cross-checked against `expected_report`, and manifest/workspace/README/conflict MSRV attribution. |
| **3. Clippy JSON capture & strict decoding** | `dev/capture_clippy.py`, `dev/clippy_json.py` | `--deny-warnings` exit-code separation (`0` clean, `4` denied warnings, `3` compiler error / ambiguous duplicate keys) and strict top-level and nested duplicate-field rejection in `clippy_json`. |
| **4. Sealed archive integrity** | `dev/verify_benchmark_archive.py` | Packing all stage 1–3 raw artifacts into a deterministic `ledger.json`-first `.tar.gz` archive (`mtime=0`, sorted members), verifying valid receipt verification (`exit 0`), and verifying tamper rejection (`exit 1`) for mutated receipt bytes, extra unlisted members, trailing non-NUL bytes, and mismatched `ledger_sha256` pins. |

## Output Layout

```text
<output>/
  manifest.json            # Structured per-stage results, toolchain versions, and SHA-256 index
  checksums.sha256         # Standard `sha256  relative/path` manifest for every file in artifacts/
  artifacts/
    stage1_clamp_utf8/     # Single-shot, --batch, --batch-size-bound, and step-summary outputs
    stage2_cargo_preview/  # Selected diagnostics, triage views, grouped single/batch captures, grouped_fields/, MSRV JSON
    stage3_clippy_pipeline/# Native JSONL + ordinary stdout/stderr captures and clippy_json_validation.json
    stage4_archive/        # ledger.json, ledger.sha256, showcase-sealed.tar.gz, valid + tamper verifier logs
```

## Verifying Deterministic Repeatability

Run the showcase twice into separate directories and compare the complete directory trees and checksums:

```bash
python3 -EB dev/run_showcase.py --output /tmp/strfence-showcase-run1
python3 -EB dev/run_showcase.py --output /tmp/strfence-showcase-run2
diff -ru /tmp/strfence-showcase-run1 /tmp/strfence-showcase-run2
```

An empty diff with exit status `0` confirms identical raw artifacts, sealed `.tar.gz` bytes, `checksums.sha256`, and `manifest.json`.

You can also verify the sealed showcase archive independently at any time:

```bash
python3 -EB dev/verify_benchmark_archive.py \
  /tmp/strfence-showcase-run1/artifacts/stage4_archive/showcase-sealed.tar.gz \
  "$(cat /tmp/strfence-showcase-run1/artifacts/stage4_archive/ledger.sha256)"
```

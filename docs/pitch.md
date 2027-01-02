# Pitching Strfence to Developers

This brief explains what Strfence solves, why it goes well beyond Rust's
standard library, what is already built and verified, and where collaborators
can make high-impact contributions.

## The 30-second pitch

Every production system has hard text size limits: structured log fields,
telemetry attributes, database columns, LSP/JS/Win32 UTF-16 limits,
webhook/RPC frames, C-FFI buffers, and CI diagnostic summaries. Getting them
right is surprisingly sharp-edged:

- Naive byte slicing (`&s[..cap]`) panics on multi-byte UTF-8 characters, and
  `format!` allocates on the heap just to truncate a log or diagnostic line.
- Raw UTF-8 truncation still overflows wire limits when JSON escaping expands
  `\0` by 6x (`\u0000`) or `"` by 2x (`\"`), when RFC 4180 CSV quoting wraps
  fields in `"..."` (+2 bytes) and doubles internal `"` to `""`, when RFC 3986
  percent-encoding expands non-unreserved bytes 3x (`%XX`, up to 12 bytes per
  scalar), when XML/HTML escaping expands `"` 6x (`&quot;`) or `&` 5x
  (`&amp;`), when UTF-16 code-unit limits count emoji as 2-unit surrogate
  pairs, or when C FFI needs a trailing `\0` and rejects interior NUL bytes.
- Live network/pipe reads split multi-byte characters across arbitrary chunks
  and require bounded memory, deterministic error offsets, and clean recovery.
- Untrusted diagnostics can smuggle Trojan Source bidi overrides, terminal
  escape sequences, or bare `\r` overwrites — and ordinary `{:?}` logging can
  accidentally dump user payloads into shared logs.

**Strfence** solves that entire boundary surface in a single, dependency-free,
`#![no_std]`, `#![forbid(unsafe_code)]`, zero-allocation Rust crate (MSRV
1.85, edition 2024).

## "Doesn't Rust already have `str::floor_char_boundary`?"

Yes — Rust 1.91 stabilized `str::floor_char_boundary`, and Strfence ships a
compatible `const fn` for Rust 1.85+. Finding an index in an already-valid
`&str` is only the smallest piece of the problem:

| Capability | `std` (`floor_char_boundary`) | Ad-hoc wrapper | Strfence |
| --- | --- | --- | --- |
| Borrowed `&str` prefix on scalar boundary | Yes (`const`/O(1), Rust 1.91+) | Often allocates or panics on edge cases | Yes (`const`/O(1), Rust 1.85+) |
| Whole-slice `&[u8]` validation + truncation matching `from_utf8` errors | Manual | Often skips tail validation or allocates | Safe auto-vectorized SIMD tail validator, 0 allocs |
| Lossless chunking with upfront rejection (`ZeroLimit`, `CharacterTooWide`) | No | Easy to emit partial output before failing | Yes (`chunk_str`, `chunk_utf8`) |
| Live fragmented streams (`&[u8]` over time) with fixed caller buffer | No | Hard to get split scalars, `flush`, and recovery right | `StreamChunker`, `StreamClamper`, `Utf8StreamValidator`, `ChunkWriter` (`std::io::Write`, `O(buffer)` memory, `u64` offsets, one-time `recover()`) |
| Suffix reservation only on actual truncation (`"..."`) | No | Classic off-by-suffix bug truncates strings that fit | `clamp_str_for_suffix`, `clamp_str_chars_for_suffix`, `preview`/`utf16`/`json`/`csv`/`url`/`xml`/`cstr` `*_for_suffix`, and `with_suffix` on every writer and `StreamClamper` |
| Line- & word-boundary previews (LF/CRLF, Unicode ws) | No | Leaves orphan bare `\r` or cuts mid-word/mid-scalar | `clamp_str_lines`, `clamp_str_max_lines`, `clamp_str_words` (`preview`, 0 allocs) |
| Markdown previews and chunks that keep code blocks intact | No | Leaves a fence open, so everything after the cut renders as code | `clamp_str_markdown`, `chunk_str_markdown` (`markdown`, 0 allocs) |
| UTF-16 code-unit budgets (LSP, JS, JVM, Win32, SQL) | No | Splits surrogate pairs or converts to `Vec<u16>` | Single-pass `utf16_len`, `clamp_str_utf16`, `clamp_utf8_utf16` (`utf16`, 0 allocs) |
| Zero-allocation bounded `core::fmt::Write` (`write!` into `&mut [u8]`) | No | Allocates `String` via `format!` or aborts mid-format | `BoundedWriter::new` / `with_suffix` (`writer`, infallible, scalar-safe backoff) |
| Streaming encoded `core::fmt::Write` (JSON/URL/XML/C-FFI) | No | Requires intermediate `String` then re-escaping | `BoundedJsonWriter`, `BoundedUrlWriter`, `BoundedXmlWriter`, `BoundedCStrWriter` (`stream_encode`, 0 allocs) |
| RFC 8259 JSON-escaped byte caps (`\0` -> `\u0000`, `"` -> `\"`) | No | Double-pass, allocates, or overflows wire limit | Single-pass `O(max_escaped_bytes)` planner & zero-alloc writers (`json`) |
| RFC 4180 CSV field byte caps (`"..."` transitions & `""` doubling) | No | Leaves unclosed quotes or splits `""` pairs | Single-pass `O(max_encoded_bytes)` planner & zero-alloc writers (`csv`) |
| RFC 3986 percent-encoded URL byte caps (`%XX`, 6/9/12 B scalars) | No | Splits `%XX` triplets or multi-byte UTF-8 scalars | Single-pass `O(max_encoded_bytes)` planner & zero-alloc encoders (`url`) |
| XML/HTML-escaped byte caps (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&#39;`) | No | Half-emits entities or double-passes/allocates | Single-pass `O(max_escaped_bytes)` planner & zero-alloc writers (`xml`) |
| C-FFI fixed buffers (`\0`-fenced or `\0` -> `U+FFFD`) | No | Easy off-by-one or split UTF-8 before `\0` | `write_cstr_prefix`, `write_nul_sanitized` (`cstr`) |
| Display-control hygiene (Trojan Source bidi, ANSI escapes, bare `\r`) | No | Usually forgotten until an incident | Opt-in zero-alloc detectors (`hygiene`) |
| Payload-safe `Debug` formatting | Prints full text | Usually leaks payloads via `{:?}` | Metadata-only `Debug` by default, proven across all public types |

## What is already built and proven

Strfence is not a slide deck — the core is compact (under 13,000 lines of safe Rust
across fourteen `no_std` modules, shipping UTF-8 truncation, line- and
word-boundary previews, Markdown previews and chunks, lossless chunking, live
streaming with optional `std::io::Write` chunking, UTF-16 code-unit budgets,
bounded and streaming encoded `core::fmt::Write`, JSON/CSV/URL/XML escaping and
quoting, C FFI, and display hygiene in `V0.0.00402` / Cargo `0.0.402`) and already backed by strict
engineering discipline:

- **Zero dependencies, zero `unsafe`, zero heap allocations in core:**
  Enforced by `#![no_std]`, `#![forbid(unsafe_code)]`, a custom `GlobalAlloc`
  test suite (`dev/path-consumer/tests/clamp_allocations.rs`) covering valid
  and malformed inputs up to 1 MiB, and a zero-dependency deterministic
  cross-module property & adversarial invariant suite
  (`tests/property_invariants.rs`) verifying tightness, monotonicity, `Utf8Error`
  parity, streaming split equivalence, and universal `Debug` secret redaction.
- **Verified across platforms, bare metal, and WebAssembly:** Cross-platform
  CI runs on Linux (Rust 1.85.0 and latest stable), macOS, and Windows, plus
  bare-metal `riscv64gc-unknown-none-elf` and `wasm32-unknown-unknown` checks,
  pedantic Clippy (`-D warnings -D clippy::pedantic`), strict `rustdoc`, and
  `.crate` packaging checks.
- **End-to-end reference application:** `examples/diagnostic_preview.rs` is a
  packaged CLI that enforces a 1 MiB input ceiling and supports both
  single-shot and length-prefixed binary `--batch` / `--batch-size-bound`
  streaming previews.
- **Deterministic offline proof:** `dev/run_showcase.py` runs a four-stage
  showcase (UTF-8 truncation/streaming, real offline Cargo diagnostics,
  Clippy JSON checking, and a sealed SHA-256 archive) that reproduces
  byte-for-byte across fresh runs.

## Why collaborate on Strfence?

Because the codebase is compact, dependency-free, and strictly specified, a
contributor can read the entire core in an afternoon and ship meaningful
systems code without fighting framework bloat.

### High-impact contributor tracks

Pick a track that matches what you like building:

1. **Additional encoding and wire-format budgets** *(great first feature PRs)*
   - *(Shipped in `V0.0.002`: UTF-16 code-unit limits in `src/utf16.rs` and
     `no_std` `core::fmt::Write` bounded writer in `src/writer.rs`.)*
   - *(Shipped in `V0.0.003`: RFC 3986 percent-encoding budgets in `src/url.rs`
     and XML/HTML-escaped byte budgets in `src/xml.rs`.)*
   - *(Shipped in `V0.0.004`: line- and word-boundary previews in
     `src/preview.rs` and RFC 4180 CSV field byte budgets in `src/csv.rs`.)*
   - Additional quoting planners (e.g., POSIX shell, YAML, or SQL literals)
     matching the single-pass, zero-allocation design of `src/json.rs`,
     `src/csv.rs`, `src/url.rs`, and `src/xml.rs`.

2. **Streaming and ecosystem adapters** *(backend, CLI, and observability)*
   - *(Shipped in `V0.0.003`: `std::io::Write` chunking adapter
     `stream::ChunkWriter` behind the `std` feature.)*
   - *(Shipped in `V0.0.004`: streaming JSON/URL/XML/C-FFI `core::fmt::Write`
     writers in `src/stream_encode.rs` for `no_std` fixed buffers.)*
   - Lightweight integration examples or companion crates for `tracing`/logging
     fields, editor/LSP diagnostic previews, or CI step summaries.

3. **Safe SIMD and cross-architecture performance** *(systems & perf)*
   - Benchmarking and tuning the safe auto-vectorized UTF-8 tail validator
     (`src/lib.rs`) and streaming hot paths across x86_64 (AVX2/SSE), ARM64
     (NEON), `wasm32`, and `riscv64` — while strictly preserving
     `#![forbid(unsafe_code)]`.
   - Extending the counterbalanced `ABBABAAB` harness in
     `dev/benchmark_strfence.py` and `examples/chunk_bench.rs`.

4. **Fuzzing and formal verification** *(security & correctness)*
   - *(Shipped in `V0.0.004`: zero-dependency deterministic cross-module
     property and adversarial invariant test suite in
     `tests/property_invariants.rs`.)*
   - Adding `cargo-fuzz` / libFuzzer targets or Kani/Miri verification
     harnesses for the SIMD validator, `StreamChunker` / `StreamClamper` state
     machines, and wire-budget planners.

5. **v0.2 and registry readiness** *(API design, docs & release)*
   - Reviewing public API ergonomics, error types, and docs before the API is
     stabilized and published to crates.io (tracked in
     [launch.md](launch.md)).

## Try it in five minutes

```sh
# 1. Run the core test suite (zero dependencies, runs offline)
cargo test --offline --all-features

# 2. See zero-allocation latency and throughput on your machine
cargo run --release --offline --example chunk_bench

# 3. Run the deterministic 4-stage offline showcase (Python 3.11+)
scratch=$(mktemp -d)
python3 -EB dev/run_showcase.py --output "$scratch/run"
cat "$scratch/run/artifacts/stage1_clamp_utf8/chunking.txt"
```

See [CONTRIBUTING.md](../CONTRIBUTING.md) for the codebase layout, design
constraints, privacy checks, and full verification matrix, and
[architecture.md](architecture.md) for internal design details.

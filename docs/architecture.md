# Strfence Architecture

## Supported v0.1 contract

Strfence is a `#![no_std]`, `#![forbid(unsafe_code)]`, dependency-free Rust
library for developer tools that receive a complete text field as bytes and
need a preview within a downstream byte budget. It uses Rust edition 2024 and
requires Rust 1.85 or later.

```rust
pub fn clamp_utf8(
    input: &[u8],
    max_bytes: usize,
) -> Result<ClampResult<'_>, core::str::Utf8Error>;
```

- Validate the full slice as strict UTF-8, including bytes beyond the cap and
  input passed with a zero cap. Full-slice caps delegate directly to
  `core::str::from_utf8`; in optimized and test builds (`not(debug_assertions)`
  or `test`), truncating caps validate the retained prefix with
  `core::str::from_utf8` and validate the discarded tail with a safe,
  zero-panic-pad auto-vectorizable UTF-8 pass with 2 KiB early-error
  checkpoints. For large truncating slices (`>= 64 KiB` with a non-empty
  retained prefix up to `4 KiB`), the retained prefix is validated first so
  early malformed UTF-8 exits immediately without scanning the discarded tail.
  Conclusive prefix errors (`error_len().is_some()`) return directly, while
  incomplete sequences straddling the split boundary or malformed tails
  delegate to `core::str::from_utf8` on the full slice so the returned standard
  `core::str::Utf8Error` preserves the exact input-relative offset and error
  length. Non-test debug builds delegate directly to `core::str::from_utf8` to
  keep from-scratch debug compile latency minimal while preserving identical
  semantics.
- For valid input, return the longest prefix that fits the byte cap and ends
  at a Unicode scalar boundary. A zero cap returns empty text. A cap at least
  as large as the input length retains all of the text.
- The result borrows the original bytes, derives `Clone`, `Copy`, `Debug`,
  `PartialEq`, `Eq`, and `Hash`, and exposes `const fn` accessors `text()`,
  `original_len()`, and `was_truncated()`. The call uses safe Rust and requires
  no heap allocation, payload copying, or input padding.
- Preserve the bytes of all retained scalars, including control and
  bidirectional characters. The prefix may split a grapheme cluster.

The output cap limits the returned text before escaping or serialization.
Worst-case validation time is linear in the input length, even with a small or
zero cap. Callers select and retain the original diagnostic, enforce input
size limits, and handle invalid or truncated text. They own escaping for the
display and serialization for the destination.

The cap is a value supplied on each call. An editor, CI step, or separate
policy tool can choose it from file type, encoded input length, and destination
constraints. The clamp applies that byte budget to the borrowed text. A hard
budget in bits converts to whole bytes by rounding down before calling.
Operational budgets such as peak RSS and edit-response p95 belong to the
consumer's benchmark configuration.

The grouped Cargo preview command accepts a default cap and optional
`--capture-max-bytes CAPTURE BYTES` bindings. An editor or policy program can
supply the byte counts in its argument list. Each binding applies to every
occurrence of that input path. The caller owns the policy, including which
source locations must remain visible. The command saves each complete
selected diagnostic before applying its display cap.

On Windows the grouped command checks the identity of differently cased
spellings when binding a cap or fallback. Two distinct enrolled files can
receive different settings. Two spellings of the same file share the
setting. An option that matches no enrolled file, or a second option for
the same file within that spelling group, fails before the output directory
is created. Callers own the stability of the inputs from enrollment through
the final read. Ordinary exact spellings need no additional identity query.

The number on a saved field identifies its position within one group's output
directory. An editor that opens the field must carry that directory and capture
occurrence through the interaction. If the association is lost, select again
from the original capture. A successful source jump alone cannot identify the
failure that produced the field.

## Cargo diagnostic workflow and preview protocol

The Python 3 helpers under `dev/` select a complete compiler diagnostic from
Cargo's JSON messages and run from a repository checkout. The reference
`diagnostic_preview` example (`examples/diagnostic_preview.rs`) is packaged in
the crate, forbids unsafe code, reads one complete field on standard input (up
to `1 MiB`, default cap `4 KiB`), and emits a 3-line report:

```text
preview="<Rust Debug-escaped clamped prefix>"
original_bytes=<decimal original byte count>
truncated=<true|false>
```

The `--help` / `-h` flags print usage to stdout and exit `0` without consuming
stdin. Invalid arguments, inputs larger than `1 MiB`, invalid UTF-8, or I/O
errors write a message to stderr and exit `1`.

For repeated rendering across many short fields, `--batch` and
`--batch-size-bound` accept big-endian length-prefixed binary requests on stdin
and flush length-prefixed reports on stdout:

- Request: `[u32 BE payload_len][u32 BE max_bytes][payload_bytes]`
- Response: `[u32 BE report_len][report_bytes]`

`--batch-size-bound` uses the same wire format and additionally guarantees that
when `max_bytes >= payload_len`, the unframed report is at least `payload_len`
bytes long because Rust `Debug` escaping never shortens a UTF-8 scalar.

The sealed archive verifier (`dev/verify_benchmark_archive.py`) supports two
read operations. A ledger lookup authenticates the first member against the
separately supplied SHA-256 and returns its receipt map. Full verification walks
the members in archive order. It retains the outstanding digest map and releases
earlier tar headers as it takes each regular file for hashing. It checks every
listed file, its digest, the final member's alignment and zero-only tail, and
reads through the gzip checksum and length. The success count is published only
after those checks finish. Valid concatenated gzip members can carry a single
tar stream. The verifier accepts a fully aligned final receipt ending at EOF.

The opt-in package compatibility reader (`dev/cargo_compatibility.py`, tested
by `dev/test_cargo_compatibility.py`) takes bytes supplied by the caller and
returns a status and optional text. A package can declare its minimum Rust
version directly or inherit the workspace value. A README can supply a minimum
when the reader recognizes an explicit, unconditional declaration. Its output
identifies the source of the claim. Cargo documents the meaning of the manifest
field and workspace inheritance:
[Cargo Rust version](https://doc.rust-lang.org/cargo/reference/rust-version.html)
and
[Workspace package metadata](https://doc.rust-lang.org/cargo/reference/workspaces.html#the-package-table).

| Evidence available | Reader result |
| --- | --- |
| Valid package declaration or resolved workspace inheritance | Return the attributed manifest value after checking the supplied README for recognized conflicts. |
| An explicit supported README declaration and no manifest version | Return the attributed README version and line. |
| A conflict, unresolved recognized README policy, invalid manifest, missing inherited value, or unavailable TOML parser | Return a status with no panel text. |
| No recognized declaration | Return a missing status with no panel text. |

The caller authenticates the package, primary source, build outputs and
applicable documentation before presenting a panel. It keeps every ordinary
page available on fallback. The reader owns no files or cache. It bounds
each parsed document to 256 KiB and uses Python 3.11 or later for TOML.
Project documentation can express support conditions outside its narrow
grammar. A declaration alone cannot prove a proposed edit works on that
compiler.

## System boundaries and state transitions

The caller owns the complete input buffer. `clamp_utf8` borrows a slice for
validation and returns either the standard `core::str::Utf8Error` or a
`ClampResult` tied to that slice's lifetime. Every returned text reference
stays within the input slice. The caller can reuse or drop the backing buffer
after the last use of the result and of any text reference taken from it. The
core owns no input storage, worker, file, or retained state between calls. The
library and shipped example forbid unsafe Rust.

| Stage | Event | Next state or outcome |
| --- | --- | --- |
| Clamp validates the complete slice | Validation fails anywhere in the input | Return `Utf8Error` with the original offset and error length |
| Clamp validates the complete slice | Validation succeeds | Bound the candidate end by the cap and byte length, retreat to a scalar boundary, then return the borrowed prefix and original length |
| Group helper starts Cargo | Build is running | Load the selector and read Cargo's artifact messages. Capture and output paths remain unopened |
| Group helper receives Cargo output | One executable matches the checkout's example source, kind and name, followed by a successful terminal message | Wait for Cargo to exit |
| Group helper waits for Cargo | Nonzero exit, malformed or ambiguous receipt, or executable unavailable at successful exit | Report the failure before starting selection. Cargo's nonzero exit takes precedence |
| Group helper waits for Cargo | Successful exit and usable reported executable | Hand the path to the ordinary grouped selector, which owns the saved fields and renderer session |
| Clippy capture receives a binary line | The native writer accepts a positive prefix of the line | Write the remaining bytes to the same sink before selecting ordinary output |
| Clippy capture selects visible output | The ordinary writer accepts a positive prefix | Finish the same record, flush it, then read the next native line |
| Checked Clippy capture reads one invocation | A decoded compiler message has level `error`, or a second `build-finished` record arrives | Remember the contradiction through EOF and finish delivering both streams |
| Clippy capture runs with `--deny-warnings` | A decoded `compiler-message` has level `warning` | Remember the warning through EOF. Return 4 only after confirming an otherwise successful build. Plain stderr and quoted text have no authority over this decision |
| Clippy capture runs with `--deny-warnings` | A diagnostic repeats its reason, message or direct level, lacks a message object or nonblank string level, or breaks JSON after enough direct fields identify it | Remember the ambiguity through EOF and finish writing both streams. Return 3 even if another warning or a successful terminal arrives |
| Clippy capture writes, flushes or closes a sink | The operation raises, a nonempty write makes no progress, or the sink reports an invalid count | Fail capture. Either destination may already contain bytes |
| CI starts the Clippy pipeline | Cargo, the native collector and the stderr mirror have yet to finish | Record `capture_complete=false`. Mirror Cargo stderr to the ordinary log and a new file |
| CI waits for the stderr mirror | Setup, copying, or closing the mirror fails | Fail the step and keep the marker false |
| CI has received all three exit statuses | The stderr mirror succeeded but the native collector reports an I/O or invocation error | Fail with the collector status and keep the marker false |
| CI has received all three exit statuses | Both writers succeeded, Clippy exited zero, and the capture's sole terminal was a successful `build-finished` with no compiler warning, error or recognized ambiguity | Record `capture_complete=true` and succeed |
| CI has received all three exit statuses | Clippy exited zero, the stderr mirror succeeded and the collector returned 4 for a compiler warning | Record `capture_complete=true`, fail the step with status 4 and offer both files for upload |
| CI has received all three exit statuses | Clippy exited zero but the collector detected a missing or contradictory terminal, a compiler error or an ambiguous diagnostic | Fail the step with status 3 and keep the marker false |
| CI has received all three exit statuses | Clippy exited nonzero, the stderr mirror succeeded, and the native collector finished with status 0, 3 or 4 | Record `capture_complete=true`, preserve the Clippy exit and offer both files for upload. A setup failure can yield an empty JSONL file and an explanation in the stderr file |
| Cargo selector scans saved stdout | Line starts with a byte other than `{`, or a Cargo JSON object lacks a usable rendered compiler error | Read the next line |
| Cargo selector scans saved stdout | First usable rendered compiler error | Emit the complete selected field |
| Cargo selector scans saved stdout | No usable error at EOF and a triage stderr capture was provided | Scan saved stderr for supported dependency-resolution errors |
| Cargo selector scans saved stderr | One reported `Cargo.lock` path in known locked-resolution wording | Emit the reported path and conditional recovery guidance |
| Cargo selector scans saved stderr | Cargo identifies an unresolved local package and a local search path, or a missing dependency manifest | Show the package and path evidence with a corrective action |
| Cargo selector reads a capture | Invalid Cargo JSON, unreadable input, or no recognized result | Report selection failure and point to the saved captures |
| Cargo selector emits the field | The sink accepts a positive short write | Advance by the acknowledged byte count and write the remaining suffix before reporting success |
| Cargo selector emits the field | Output write fails | Exit unsuccessfully. The sink can contain a partial field |
| Grouped selector checks cap bindings | A capture is unknown or has more than one override | Reject the arguments before creating the numbered output directory |
| Grouped selector finishes writing a numbered field | The write and close succeed | Open the numbered path for reading. Its current bytes supply the renderer, including in batch mode |
| Grouped selector opens the numbered path | The field is missing or unreadable | Report the file error, retain failure status, and continue to the next capture |
| Grouped batch reader probes the saved field | The field exceeds the 4,096-byte batch threshold | Close the batch worker, rewind the stream and its underlying descriptor, then pass that descriptor to the dedicated renderer starting at byte zero |
| Grouped batch reader chooses the next field's cap | The selected override or group default fits the frame and the field fits the threshold | Send that cap in this field's frame. Check the response length against the same cap before emitting the report |
| Grouped batch reader chooses the next field's cap | The cap cannot be encoded as a 32-bit unsigned integer | Close the worker and pass the original argument to the single-field renderer. Retain any failure and continue with the next input |
| Preview example parses arguments | `--help` or `-h` | Print usage and exit `0` without reading stdin |
| Preview example parses arguments | No option or a valid `--max-bytes` value | Read stdin with the default or explicit byte cap |
| Preview example parses arguments | Invalid arguments or byte count | Report failure before reading stdin |
| Preview example reads stdin | More bytes arrive within the 1 MiB limit | Grow the owned field buffer on demand. Choose a fallible reservation within the limit. A reservation failure returns an I/O error before rendering |
| Preview example reads stdin | Clean EOF at or below 1 MiB | Borrow a slice from the owned buffer and pass it to the clamp |
| Preview example reads stdin | Read failure or detection of byte 1,048,577 | Return failure before rendering |
| Batch renderer waits for a header | Clean EOF between frames | Finish the session |
| Batch renderer reads a header or payload | Input returns `Interrupted` | Retry at the current byte offset. Keep any earlier flushed reports |
| Batch renderer reads a header | EOF within the header, another read error or declared field over 1 MiB | End the session with an error before rendering that field |
| Batch renderer assembles the field | More payload arrives | Grow the owned buffer on demand using fallible reservation. If doubling would exceed 1 MiB, request only the remaining capacity up to that ceiling. A reservation failure returns an I/O error before rendering |
| Batch renderer assembles the field | EOF within the declared payload | End with an incomplete-field error. Earlier flushed reports remain committed |
| Batch renderer assembles the field | Payload read fails with another error | Return that error before emitting any part of the current report |
| Batch renderer receives the complete field | Validation and rendering succeed | Write the length and report, flush, then accept the next frame. Reuse the field and report buffers. `--batch-size-bound` uses the same wire format and additionally advertises that full-cap unframed reports are at least as long as the validated field |
| Preview example clamps the field | Invalid UTF-8 | Report the input-relative offset and return failure before rendering |
| Preview example clamps the field | Valid UTF-8 | Escape and write the report while the input buffer is alive |
| Preview example writes the report | Output write fails | Return failure. The sink can contain a partial report |

Keep the original Cargo stdout and stderr with the caller. The selector reads
one capture line at a time and trusts the caller to bound capture size.
For an ordinary saved stderr file, the workspace fallback reads at most 16,385
bytes at a time while deciding whether a physical line can still fit the 16 KiB
block budget. After rejecting a long line, it consumes the remainder through
the newline or EOF before looking for the next error header. A recognized
legacy format can require an entire line. Callers supplying an iterable of
lines retain control of its read behavior.

The optional triage mode reads saved captures. Lockfile changes remain actions
for the reviewer. The preview example separately limits input to one field
and caps its text before escaping. A destination with a hard encoded-size
limit needs its own check on the final report.

The batch allocation rule applies to the reusable input buffer. Its logical
length follows the bytes received, including when the header announces a
larger field. The report has its own allocation because escaping can expand
the text. The allocator and operating system determine heap block size and
resident memory.

The one-shot reader consumes at most one byte past the admission limit from
its buffered input to detect an oversized field. Standard input can prefetch
more bytes from an underlying file or pipe. Its owned vector requests at
most 1 MiB for the field.

## Verification

Cross-platform CI runs on Linux (`stable` and MSRV `1.85.0`), macOS (`stable`),
and Windows (`stable`) with pinned Python `3.12`:

- **Dual `#![no_std]` checks:** runs both `cargo check --lib --offline` (debug
  non-test) and `cargo check --lib --release --offline` (release non-test SIMD
  path) across every matrix entry.
- **Core and example tests:** runs debug and `--release` unit, integration,
  doctest, `diagnostic_preview`, `strfence_bench`, and `dev/path-consumer`
  zero-allocation suites across every matrix entry.
- **`diagnostic_preview` smoke check:** builds the example in a temporary
  directory and verifies `-h`/`--help`, single-shot UTF-8 boundary truncation
  (`original_bytes=4097`), `--batch`, `--batch-size-bound`, and `--release`
  piped execution on all three operating systems.
- **Python tooling suite:** runs `python3 -W error::ResourceWarning -W error::DeprecationWarning -EB dev/run_tests.py --ci-jobs 2`
  (zero-skip) on Linux and `--ci-jobs 2 --ci-platform-strict` on macOS and
  Windows (allowing only an explicit allowlist of OS-impossible skips while
  failing closed on unexpected skips, warnings, or unraisable exceptions).
- **Formatting, Clippy, and API docs:** checks `cargo fmt` on root and
  `dev/path-consumer`, runs native Clippy capture (`dev/capture_clippy.py --deny-warnings`)
  plus a separate pedantic Clippy pass (`-D warnings -D clippy::pedantic`) on
  both root and `dev/path-consumer`, and builds `cargo doc` with
  `RUSTDOCFLAGS="-D warnings"`.
- **2-run showcase repeatability:** runs `dev/run_showcase.py` twice into fresh
  output directories across Linux, macOS, and Windows and asserts byte-for-byte
  equality of the complete output trees.
- **Packaged `.crate` verification (on MSRV `1.85.0`):** runs
  `cargo +1.85.0 package --offline`, checks required packaged files (including
  `CHANGELOG.md` and `examples/diagnostic_preview.rs`), confirms repo-only
  paths (`dev/`, `docs/showcase.md`, `examples/strfence_bench.rs`) are
  excluded, verifies zero broken relative links in packaged Markdown, confirms
  `dev/cargo_compatibility.py` reports `status="manifest"`, and runs both debug
  and `--release` tests on the extracted crate.

Run the path-consumer zero-allocation fixture directly from a repository
checkout with:

```sh
cargo test --release --offline --locked --manifest-path dev/path-consumer/Cargo.toml --target-dir target/path-consumer
```

When running Python tests with multiple workers (`--ci-jobs > 1`),
`dev/run_tests.py` splits fixture-free heavy modules into individual test work
units scheduled in longest-processing-time-first (LPT) priority order, while
preserving complete discovery groups for any module or class defining
`setUpModule`, `tearDownModule`, `setUpClass`, or `tearDownClass` hooks. With
`--ci-jobs 1`, groups execute directly in the supervised child process. Every
unit preserves its discovery index and pass requirements; any duplicate ID,
unexpected skip, expected failure, missing pass, worker loss, or fixture error
fails the step. For local development, `python3 -EB dev/run_tests.py` remains
serial and permits platform skips when at least one test passes and none fail.

The offline in-repo benchmark harness (`examples/strfence_bench.rs` and
`dev/benchmark_strfence.py`, covered by `dev/test_benchmark_strfence.py`)
measures `clamp_utf8` latency and throughput across 57 cases (39 valid + 18
invalid) with live zero-allocation checks covering ASCII, multi-byte UTF-8,
realistic `rustc` box-drawing/CJK/emoji diagnostics, and invalid-UTF-8 error
paths (early/mid/late `0xFF`, overlong `0xC0 0xAF`, surrogate `0xED 0xA0 0x80`,
and split-boundary incomplete sequences triggering `clamp_fallback`, with
exact `Utf8Error` parity and `null` throughput on error paths), alongside
`diagnostic_preview` single-shot, `--batch`, and `--batch-size-bound`
throughput and per-process peak RSS across 6 base workloads (plus 3 optional
`--stress-fields` workloads). It also supports counterbalanced `ABBABAAB` A/B
comparisons (`--compare-bench-a`/`--compare-bench-b` and
`--compare-preview-a`/`--compare-preview-b`) with optional compile-time and
binary/rlib size telemetry (`--rlib-a`/`--rlib-b`,
`--compile-telemetry-a`/`--compile-telemetry-b`, and
`--measure-compile-repo-a`/`--measure-compile-repo-b`), writing structured JSON
and Markdown summaries to a caller-specified `--output` directory outside the
checkout.

## Criteria for revisiting streaming

Start with a diagnostic workload that has a defined memory or latency budget.
Measure a representative mix of field sizes and encodings, using the same
validation, preview cap, and output formatting in each implementation. If the
workload exceeds its budget, profile the consumer to see whether the time or
memory goes to input buffering, UTF-8 validation, or the output path.

Consider bounded sequential streaming if retaining complete fields still
prevents the consumer from meeting its budget after simpler buffering changes.
Before prototyping, specify one record format, input and memory limits,
malformed-record behavior, and a measurable acceptance target.

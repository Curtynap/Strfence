# Preview compiler diagnostics

A long error message can exceed the byte limit on a log field. Keep the
complete diagnostic for debugging and use Strfence to produce a short preview.
Try it with just Rust from the repository or the unpacked crate.

```sh
printf 'café!' | cargo run --quiet --offline --example diagnostic_preview -- --max-bytes 4
```

```text
preview="caf"
original_bytes=6
truncated=true
```

## Work with Cargo captures

The following Python commands require a repository checkout. The example
binary can also read plain UTF-8 from standard input on its own.

The repository includes a reference CLI example (`examples/diagnostic_preview.rs`,
packaged in the crate) and optional Python 3 helpers under `dev/` (see
`dev/README.md` in a repository checkout). Core selector and preview scripts
support Python 3.9+, while manifest TOML parsing (`dev/cargo_compatibility.py`),
the deterministic showcase (`dev/run_showcase.py`), and zero-skip CI test runs
(`dev/run_tests.py --ci-jobs`) require Python 3.11+ with stdlib `tomllib`.

In a Rust project with a failing build, capture Cargo's JSON messages and
stderr in separate files (`cargo check` exits nonzero when compilation fails):

```sh
cargo check --color never --message-format=json > check.jsonl 2> check.stderr
```

From a Strfence checkout on macOS or Linux, select the first rendered compiler
error and preview it:

```sh
cd "/path/to/Strfence"
python3 dev/cargo_diagnostic.py "/path/to/project/check.jsonl" > check.diagnostic &&
  cargo run --quiet --example diagnostic_preview < check.diagnostic
```

In Windows Command Prompt, use `python` from your Python 3 installation:

```bat
cd /d "C:\path\to\Strfence"
python dev\cargo_diagnostic.py "C:\path\to\project\check.jsonl" > check.diagnostic && cargo run --quiet --example diagnostic_preview < check.diagnostic
```

The selector writes the first usable rendered compiler error to
`check.diagnostic`. Keep that file for the complete selected diagnostic, and
keep both original captures for the rest of the build output. If selection
fails, inspect `check.jsonl` and `check.stderr` directly.

## `diagnostic_preview` output schema, flags, and wire format

`diagnostic_preview` accepts one of the following forms:

```text
usage: diagnostic_preview [--max-bytes BYTES | --batch | --batch-size-bound | --help | -h]
```

- **Single-field mode** (default `--max-bytes 4096`): reads up to `1 MiB`
  (`1,048,576` bytes) from stdin, rejects invalid UTF-8 or inputs exceeding
  `1 MiB`, and writes a 3-line report to stdout:

  ```text
  preview="<Rust Debug-escaped clamped prefix>"
  original_bytes=<decimal byte length of original input>
  truncated=<true|false>
  ```

  Escaping and metadata can make the rendered report larger than the raw text
  cap.
- **Exit codes:** `0` on success (including `-h` / `--help`, which prints the
  usage line without reading stdin); `1` on invalid arguments, oversized input,
  invalid UTF-8, incomplete batch frames, or I/O errors (diagnostics are
  written to stderr).
- **Binary batch modes (`--batch` and `--batch-size-bound`):** reuse one
  process over stdin/stdout with length-prefixed frames:
  - Request frame: `[u32 BE payload_len][u32 BE max_bytes][payload_bytes]`
  - Response frame: `[u32 BE report_len][report_bytes]` (identical 3-line
    report as single-field mode, flushed per frame)
  - Clean EOF between frames ends the session with exit code `0`; an oversized
    frame (`> 1 MiB`), invalid UTF-8 payload, or truncated frame ends the
    session with exit code `1` without emitting a partial report for the failed
    frame.
  - `--batch-size-bound` uses the same framing and additionally promises that
    when `max_bytes >= payload_len`, the unframed report is at least
    `payload_len` bytes long (allowing budget-aware callers to skip full-field
    renders that cannot fit a destination limit).

## Prepare the renderer once for repeated previews

To avoid invoking Cargo on each replay, build `diagnostic_preview` once into a
temporary directory.

On macOS or Linux:

```sh
preview_dir=$(mktemp -d "${TMPDIR:-/tmp}/strfence-preview.XXXXXXXX") &&
  CARGO_BUILD_BUILD_DIR="$preview_dir" cargo build --quiet --example diagnostic_preview --target-dir "$preview_dir"

python3 dev/cargo_diagnostic.py "/path/to/project/check.jsonl" > check.diagnostic &&
  "${preview_dir:?build the renderer first}/debug/examples/diagnostic_preview" < check.diagnostic
```

In Windows Command Prompt:

```bat
set "PREVIEW_DIR=%TEMP%\strfence-preview"
cargo build --quiet --example diagnostic_preview --target-dir "%PREVIEW_DIR%"
python dev\cargo_diagnostic.py "C:\path\to\project\check.jsonl" > check.diagnostic && "%PREVIEW_DIR%\debug\examples\diagnostic_preview.exe" < check.diagnostic
```

The direct binary invocation cannot detect stale builds; rebuild after changing
Strfence source, toolchain, or build settings, and remove the temporary build
directory when finished.

## Preview a group of saved captures

For multiple saved captures, build the renderer once and process the group in
order.

On macOS or Linux:

```sh
cargo build --quiet --example diagnostic_preview --target-dir target &&
  python3 dev/preview_captures.py \
    --renderer target/debug/examples/diagnostic_preview \
    --output-dir selected-diagnostics -- \
    /path/to/project-a/check.jsonl /path/to/project-b/check.jsonl
```

In Windows Command Prompt:

```bat
cargo build --quiet --example diagnostic_preview --target-dir target && python dev\preview_captures.py --renderer target\debug\examples\diagnostic_preview.exe --output-dir selected-diagnostics -- "C:\path\to\project-a\check.jsonl" "C:\path\to\project-b\check.jsonl"
```

Or let Strfence build and locate the renderer automatically for the group:

```sh
python3 dev/build_preview_captures.py --output-dir selected-diagnostics -- \
  /path/to/project-a/check.jsonl /path/to/project-b/check.jsonl
```

Key grouped-preview options (placed before `--`):

- `--max-bytes BYTES` sets the default preview cap for the group.
- `--capture-max-bytes CAPTURE BYTES` overrides the cap for a specific input
  path (can be repeated for different captures; a zero cap prints original
  length and truncation status with an empty preview).
- `--triage-stderr CAPTURE STDERR` binds a saved Cargo stderr file for
  dependency-resolution fallback guidance.
- `--batch-preview` reuses a single `diagnostic_preview --batch` worker for
  complete fields up to 4 KiB (larger fields and caps outside 32-bit range fall
  back to single-field invocations).

Each complete selected diagnostic is saved as a numbered file such as
`selected-diagnostics/0001.diagnostic`. A failed selection leaves an empty
numbered file and reports the reason on stderr; a failed render preserves the
saved diagnostic. The command continues through the remaining captures and
returns nonzero if any input failed.

## Capture native Clippy diagnostics in one run

From a Rust project, `dev/capture_clippy.py` keeps ordinary Clippy output
visible while capturing the native Cargo JSON stream from the same invocation:

```bash
set -o pipefail
capture_dir=$(mktemp -d)
cargo clippy --all-targets --message-format=json -- -D warnings |
  python3 /path/to/Strfence/dev/capture_clippy.py --deny-warnings "$capture_dir/clippy.jsonl"
```

With `--deny-warnings`, a zero Clippy exit requires exactly one trailing
newline-terminated `build-finished` record with `success: true`, no compiler
errors, and no compiler warnings (returning exit code `4` on confirmed success
with warnings and exit code `3` on compiler errors, missing/contradictory
terminal records, or malformed/ambiguous diagnostics). For projects that allow
warnings, `--check-build-finished` checks completion and compiler errors while
accepting warnings.

## Show Cargo dependency-resolution guidance

Pass a saved stderr capture to obtain lockfile or local-dependency guidance
when Cargo emits no rendered compiler error:

```sh
python3 dev/cargo_diagnostic.py /path/to/project/check.jsonl \
  --triage-stderr /path/to/project/check.stderr
```

Python integrations can import the selector directly from a Strfence checkout
with `PYTHONPATH=dev`:

```python
# Run with: PYTHONPATH=/path/to/Strfence/dev python3 your_script.py
from pathlib import Path
from cargo_diagnostic import select_diagnostic

selected = select_diagnostic(Path("check.jsonl"), Path("check.stderr"))
view = ordinary_log_bytes if selected is None else selected
```

## Choose a preview cap or preview plain stderr

Override the default 4 KiB cap with `--max-bytes`:

```sh
cargo run --quiet --example diagnostic_preview -- --max-bytes 1024 < check.diagnostic
```

You can also pipe a plain stderr capture directly (`cargo check --color never 2> check.stderr`):

```sh
cargo run --quiet --example diagnostic_preview < "/path/to/project/check.stderr"
```

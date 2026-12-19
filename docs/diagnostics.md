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

The Rust example ships with the crate. The following Python helpers require
a repository checkout. Selectors and preview scripts support Python 3.9+.
The manifest parser, offline showcase and strict CI tests require Python
3.11+ with `tomllib`. See `dev/README.md` in the checkout for details.

**Keep captures outside both repositories.** Cargo messages can include
source lines, local paths and sensitive identifiers. Preview limits do not
redact these details. Use a fresh temporary directory, inspect output
locally and remove the directory when finished. Keep the same shell open
for the following commands.

### macOS or Linux

Start in a Rust project with a failing build. A nonzero Cargo exit is
expected. Check that the temporary directory was created successfully
before proceeding.

```sh
STRFENCE_CAPTURE=$(mktemp -d "${TMPDIR:-/tmp}/strfence-capture.XXXXXXXX") &&
  export STRFENCE_CAPTURE &&
  cargo check --color never --message-format=json > "$STRFENCE_CAPTURE/check.jsonl" 2> "$STRFENCE_CAPTURE/check.stderr"
```

Switch to Strfence to select and preview the first rendered compiler error.

```sh
cd "/path/to/Strfence"
python3 dev/cargo_diagnostic.py "$STRFENCE_CAPTURE/check.jsonl" > "$STRFENCE_CAPTURE/check.diagnostic" &&
  cargo run --quiet --offline --example diagnostic_preview < "$STRFENCE_CAPTURE/check.diagnostic"
```

### Windows Command Prompt

Use an interactive Command Prompt with Python on `PATH`. Start in the
failing project. Python creates a unique temporary directory. Check that
`echo` shows its path before continuing. In a batch file, use `%%D` for
the loop variable.

```bat
for /f "delims=" %D in ('python -c "import tempfile; print(tempfile.mkdtemp())"') do set "STRFENCE_CAPTURE=%D"
echo %STRFENCE_CAPTURE%
cargo check --color never --message-format=json > "%STRFENCE_CAPTURE%\check.jsonl" 2> "%STRFENCE_CAPTURE%\check.stderr"
cd /d "C:\path\to\Strfence"
python dev\cargo_diagnostic.py "%STRFENCE_CAPTURE%\check.jsonl" > "%STRFENCE_CAPTURE%\check.diagnostic" && cargo run --quiet --offline --example diagnostic_preview < "%STRFENCE_CAPTURE%\check.diagnostic"
```

The full selected diagnostic is in `check.diagnostic` in the temporary
directory. If selection fails, inspect the original `check.jsonl` and
`check.stderr` there.

## `diagnostic_preview` output schema, flags, and wire format

Choose one mode per invocation.

```text
usage: diagnostic_preview [--max-bytes BYTES | --batch | --batch-size-bound | --help | -h]
```

**Single field.** The renderer reads up to 1 MiB (1,048,576 bytes) of UTF-8
from standard input. The preview limit defaults to 4,096 bytes and applies
before escaping. Metadata and escaping can increase the report size.

```text
preview="<Rust Debug-escaped prefix>"
original_bytes=<original length in bytes>
truncated=<true|false>
```

**Exit codes.** Success returns 0, including `-h` or `--help`, which prints
usage without reading stdin. Invalid arguments, oversized input, invalid
UTF-8, incomplete frames and I/O errors return 1 with a message on stderr.

**Batch mode.** Both `--batch` and `--batch-size-bound` reuse one process.
Lengths are unsigned 32-bit big-endian integers. For each request, write
the payload length, the preview limit and the payload bytes. Each response
contains the report length followed by the same three-line report, flushed
per frame.

Clean EOF between requests ends the session successfully. An oversized
frame, invalid UTF-8 or a truncated request ends the session with exit
code 1. No partial report is emitted for that request.

With `--batch-size-bound`, when the preview limit covers the entire payload,
the unframed report is at least as long as the payload. A caller can use
that lower bound to skip a render that cannot fit the destination.

## Prepare the renderer once for repeated previews

Build the example once in the temporary directory created above.
Rebuild after changing the source, toolchain or build settings.

On macOS or Linux, run the following from the Strfence checkout.

```sh
preview_dir="$STRFENCE_CAPTURE/renderer"
CARGO_BUILD_BUILD_DIR="$preview_dir" cargo build --quiet --offline --example diagnostic_preview --target-dir "$preview_dir" &&
  "$preview_dir/debug/examples/diagnostic_preview" < "$STRFENCE_CAPTURE/check.diagnostic"
```

In Windows Command Prompt, run the equivalent commands.

```bat
set "PREVIEW_DIR=%STRFENCE_CAPTURE%\renderer"
cargo build --quiet --offline --example diagnostic_preview --target-dir "%PREVIEW_DIR%" && "%PREVIEW_DIR%\debug\examples\diagnostic_preview.exe" < "%STRFENCE_CAPTURE%\check.diagnostic"
```

## Preview a group of saved captures

From a second failing project, save a second capture to the same temporary
directory. Return to Strfence and pass both captures to the renderer.

On macOS or Linux, use the following commands.

```sh
cd "/path/to/second-project"
cargo check --color never --message-format=json > "$STRFENCE_CAPTURE/second.jsonl" 2> "$STRFENCE_CAPTURE/second.stderr"
cd "/path/to/Strfence"
python3 dev/preview_captures.py \
  --renderer "$preview_dir/debug/examples/diagnostic_preview" \
  --output-dir "$STRFENCE_CAPTURE/selected-diagnostics" -- \
  "$STRFENCE_CAPTURE/check.jsonl" "$STRFENCE_CAPTURE/second.jsonl"
```

In Windows Command Prompt, use the equivalent commands.

```bat
cd /d "C:\path\to\second-project"
cargo check --color never --message-format=json > "%STRFENCE_CAPTURE%\second.jsonl" 2> "%STRFENCE_CAPTURE%\second.stderr"
cd /d "C:\path\to\Strfence"
python dev\preview_captures.py --renderer "%PREVIEW_DIR%\debug\examples\diagnostic_preview.exe" --output-dir "%STRFENCE_CAPTURE%\selected-diagnostics" -- "%STRFENCE_CAPTURE%\check.jsonl" "%STRFENCE_CAPTURE%\second.jsonl"
```

To let Strfence build and locate the renderer automatically, use a fresh
output directory for that run.

```sh
python3 dev/build_preview_captures.py --output-dir "$STRFENCE_CAPTURE/automatic" -- \
  "$STRFENCE_CAPTURE/check.jsonl" "$STRFENCE_CAPTURE/second.jsonl"
```

Place group options before `--`.

- `--max-bytes BYTES` sets the default preview cap for the group.
- `--capture-max-bytes CAPTURE BYTES` overrides the cap for a specific input
  path (can be repeated for different captures; a zero cap prints original
  length and truncation status with an empty preview).
- `--triage-stderr CAPTURE STDERR` binds a saved Cargo stderr file for
  dependency-resolution fallback guidance.
- `--batch-preview` reuses a single `diagnostic_preview --batch` worker for
  complete fields up to 4 KiB (larger fields and caps outside 32-bit range fall
  back to single-field invocations).

Each complete selection goes to a numbered file in the temporary output
folder, such as `0001.diagnostic`. A failed selection leaves an empty
numbered file and reports the reason on stderr. A failed render preserves
the saved diagnostic. The command continues through the remaining captures and
returns nonzero if any input failed.

## Capture native Clippy diagnostics in one run

From a Rust project, run the following in a local Bash shell. The helper
keeps ordinary Clippy output visible while saving native Cargo JSON in
the temporary directory. Review the logs before sharing them.

```bash
set -o pipefail
cargo clippy --all-targets --message-format=json -- -D warnings |
  python3 "/path/to/Strfence/dev/capture_clippy.py" --deny-warnings "${STRFENCE_CAPTURE:?create the temporary directory first}/clippy.jsonl"
```

With `--deny-warnings`, a zero Clippy exit requires exactly one trailing
newline-terminated `build-finished` record with `success: true`, no compiler
errors, and no compiler warnings (returning exit code `4` on confirmed success
with warnings and exit code `3` on compiler errors, missing/contradictory
terminal records, or malformed/ambiguous diagnostics). For projects that allow
warnings, `--check-build-finished` checks completion and compiler errors while
accepting warnings.

In CI, use `--check-only` without a file argument to enforce the same
checks without saving or printing the JSON diagnostics. Redirect Cargo's
own stderr too. Keep `pipefail` enabled so either failure stops the step.

```bash
set -o pipefail
cargo clippy --all-targets --message-format=json -- -D warnings 2>/dev/null |
  python3 "/path/to/Strfence/dev/capture_clippy.py" --check-only
```

## Show Cargo dependency-resolution guidance

From the Strfence checkout, pass the saved stderr capture to obtain lockfile
or local-dependency guidance when Cargo emits no rendered compiler error.

```sh
python3 dev/cargo_diagnostic.py "$STRFENCE_CAPTURE/check.jsonl" \
  --triage-stderr "$STRFENCE_CAPTURE/check.stderr"
```

For a Python integration, run this snippet with `dev` on `PYTHONPATH` and
the same `STRFENCE_CAPTURE` environment variable. If there is no selected
error or recognized fallback, use the original stderr bytes.

```python
import os
from pathlib import Path
from cargo_diagnostic import select_diagnostic

capture = Path(os.environ["STRFENCE_CAPTURE"])
stderr = capture / "check.stderr"
selected = select_diagnostic(capture / "check.jsonl", stderr)
view = stderr.read_bytes() if selected is None else selected
```

## Choose a preview cap or preview plain stderr

Override the default 4 KiB cap with `--max-bytes`.

```sh
cargo run --quiet --offline --example diagnostic_preview -- --max-bytes 1024 < "$STRFENCE_CAPTURE/check.diagnostic"
```

You can also preview a plain stderr capture directly.

```sh
cargo run --quiet --offline --example diagnostic_preview < "$STRFENCE_CAPTURE/check.stderr"
```

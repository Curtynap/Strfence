# Strfence Python Bindings

Strict, zero-copy-friendly Python bindings over the Rust [`strfence`](../../README.md) library via PyO3 (`0.29.3`, locked in `Cargo.lock`), supporting CPython 3.9–3.14 including free-threaded 3.14t on Linux, macOS, and Windows.

## Highlights

- **Dual API (`str` + Buffer Protocol):** Every clamping, inspection, chunking, and encoding entrypoint accepts `str` (using PEP 393 ASCII / cached UTF-8 fast paths) and 1D C-contiguous byte buffers (`bytes`, `bytearray`, `memoryview`, `array.array('B')`) without copying the full payload. Non-contiguous, strided, multi-dimensional, or non-byte buffers are rejected cleanly with `BufferError`.
- **GIL release:** Native UTF-8 validation, single-pass budget clamping, streaming pushes, and buffer writes release the GIL (`py.detach`).
- **Fail-closed strict UTF-8 & privacy:**
  - Unpaired UTF-16 surrogates in `str` raise a payload-free `UnicodeEncodeError`.
  - Invalid UTF-8 in byte buffers raises `StrfenceUtf8Error` (a `ValueError` subclass) exposing `.valid_up_to: int` and `.error_len: int | None` without leaking input bytes in exception messages.
  - All result, iterator, writer, and stream `__repr__()` implementations emit metadata only.
- **PEP 561 typing:** Ships `py.typed` and `__init__.pyi` type stubs for static type checkers; a unit test keeps the stub in parity with the compiled module (member names in both directions, plus the parameter shape of every function and method, so `output=` is keyword-only in the stub exactly as at runtime).
- **Zero-copy byte slicing:** Result objects expose `.end` (UTF-8 byte boundary offset), `.text`, `.original_len`, `.was_truncated`, `.dropped_bytes`, and `.slice(buf)` returning a zero-copy `memoryview`. They are frozen, compare by value, and hash consistently with `__eq__`, so they work in sets and as dictionary keys.
- **Pull-based streaming:** `Utf8StreamValidator`, `StreamClamper`, and `StreamChunker` (`push`, `flush`, `finish`, `recover`, `total_bytes`) avoid per-chunk Python callback GIL roundtrips. `StreamChunker` and `chunk()` emit `str` by default or `bytes` with `output="bytes"`, so pipelines that write to sockets or files never pay a decode. `StreamChunker(max_bytes, buffer=bytearray(...))` and `ChunkWriter(sink, max_bytes, buffer=...)` borrow caller-managed scratch space instead of allocating it.
- **Incremental writers:** `strfence.writer.BoundedWriter`, and `strfence.json.JsonWriter`, `strfence.url.UrlWriter`, `strfence.xml.XmlWriter`, `strfence.cstr.CStrWriter` mirror the Rust `core::fmt::Write` adapters: feed text in pieces, then `finish()` returns the encoded bytes and byte-accounting metadata (`EncodedWriteResult`, `BoundedWriteResult`, `BoundedCStrResult`). `BoundedWriter(capacity, suffix="...")` and `CStrWriter(capacity, nul_sanitized=False, suffix="...")` append a truncation marker only once output overflows the capacity (for `CStrWriter`, before the `\0`, and only when the payload capacity rather than an interior `\0` truncated the output); the result's `written_bytes`, `text`, and `bytes` include the marker while `retained_prefix_bytes`/`retained_raw_bytes`, `end`, `dropped_bytes`, and `was_truncated` describe the input alone, and `suffix_applied` reports whether it was appended.
- **`io` adapters:** `strfence.io.clamp_reader(reader, max_prefix_bytes, max_input_bytes=None)` and `strfence.io.read_utf8_stream(reader, max_input_bytes, errors="strict")` read any `read()`-style object in bounded chunks, and `strfence.io.ChunkWriter` is a file-like object (`.write` returns the number of bytes accepted, never a chunk count; `.flush`, `.finish`, `.recover`, `.close`, context manager) that pushes lossless UTF-8 chunks of at most `max_bytes` to any binary sink. `read_utf8_stream` is the one opt-in lossy path: pass `errors="replace"`, `"ignore"`, `"surrogateescape"`, or any handler `bytes.decode` accepts to decode the bounded input through CPython's own decoder.
- **Fail-closed sink and reader contracts:** a `ChunkWriter` sink's `write(data)` returns an `int` count of bytes accepted (the remainder is written again), `None` for a complete write, `0` (raises `OSError`, "made no progress"), more than `len(data)` (raises `OSError`, "reported more bytes than provided"), or anything else (raises `TypeError`); any exception latches, so later `write`, `flush`, and `finish` re-raise it without calling the sink again. A reader's `read(n)` must return a bytes-like object: `None` (a non-blocking raw stream) raises `BlockingIOError` instead of ending the input early, and `InterruptedError` is retried.

## Known limitations

- **Non-ASCII `str` inputs convert through CPython's UTF-8 cache.** PEP 393
  does not store non-ASCII strings as UTF-8, so the first use of such a string
  encodes it once and CPython caches the UTF-8 form on the object. ASCII `str`
  and byte buffers (`bytes`, `bytearray`, `memoryview`) are read in place.
- **`StreamChunker` working memory is `O(max_bytes)` from construction.** The
  default constructor allocates a zeroed `max_bytes` buffer up front. To
  avoid that allocation, lend a `bytearray` instead:
  `StreamChunker(max_bytes, buffer=bytearray(...))` (and
  `ChunkWriter(sink, max_bytes, buffer=...)`) borrow its first `max_bytes`
  bytes as scratch without copying or allocating. While borrowed the
  `bytearray` stays alive, is zeroed initially, has unspecified contents
  afterwards, and raises `BufferError` on any resize until the chunker is
  garbage-collected; give each chunker its own buffer, and do not write to it
  from other threads while the chunker is alive. Passing that `bytearray`, or
  a view overlapping its first `max_bytes` bytes, back as input to `push` or
  `write` also raises `BufferError`, before any byte is consumed: the chunker
  holds those bytes as live scratch, so reading them back as input would alias
  it. A view of bytes beyond the lent prefix is ordinary input.
- **One object, one thread at a time.** `StreamChunker`, `ChunkWriter`, and
  the `JsonWriter`/`UrlWriter`/`XmlWriter`/`BoundedWriter`/`CStrWriter`
  classes release the GIL while working, and PyO3 admits one call per
  object at a time: a call that arrives while another thread is inside a
  call on the same object fails immediately with
  `RuntimeError('Already borrowed')` for mutating methods and
  `RuntimeError('Already mutably borrowed')` for read-only properties and
  `repr()`. The rejected call changes nothing, so guard shared objects with
  a lock or retry.
- **CPython only.** Wheels target CPython 3.9–3.14 including free-threaded
  3.14t. PyPy is unsupported: the bindings read CPython's PEP 393 string
  representation and use the buffer protocol, which PyO3 does not provide on
  PyPy, so `build.rs` refuses a PyPy build with a single `cargo::error`
  before the crate compiles. An advisory CI job builds under PyPy to check
  that this message is the only error.
- **Fail-closed by design; lossy decoding is opt-in.** Invalid UTF-8 raises
  `StrfenceUtf8Error` and lone surrogates raise `UnicodeEncodeError`; the
  clampers, chunkers, and writers have no `errors=` policy flags. The single
  exception is `strfence.io.read_utf8_stream(reader, max_input_bytes,
  errors=...)`: it defaults to `"strict"` (fail-fast, nothing further is
  read), and any other handler `bytes.decode` accepts (`"replace"`,
  `"ignore"`, `"surrogateescape"`, a name registered with
  `codecs.register_error`, ...) decodes the bounded input with CPython's
  decoder, so the result equals `data.decode("utf-8", errors)`; an unknown
  handler raises `LookupError` before anything is read. The input ceiling
  counts raw bytes in every mode. To lossily bound a prefix, read with
  `errors=` and then clamp the result with `truncate` or `truncate_chars`.
  The wire budgets follow their RFCs rather than the stdlib
  defaults: `json` never escapes non-ASCII (`ensure_ascii=False`), `url`
  percent-encodes `/` (there is no `safe=`), and `xml` escapes `'` as `&#39;`
  (not `&#x27;`).

## Modules

- Top-level: `truncate`, `truncate_for_suffix`, `truncate_chars`, `truncate_chars_for_suffix`, `floor_char_boundary`, `chunk` (`ChunkIterator` / `BytesChunkIterator`), `Utf8StreamValidator`, `StreamClamper`, `StreamChunker`, `ChunkWriter`, and the result types `ClampResult`, `EncodedWriteResult`, `BoundedWriteResult`, `BoundedCStrResult`, `CStrWriteResult`, `NulSanitizedClampResult`, `NulSanitizedWriteResult`, `UntilNulPlan`, `OwnedStreamClamp`
- `strfence.preview`: `clamp_lines`, `clamp_lines_for_suffix`, `clamp_max_lines`, `clamp_words`, `clamp_words_for_suffix`
- `strfence.utf16`: `utf16_len`, `clamp_utf16`, `clamp_utf16_for_suffix`
- `strfence.json`: `json_escaped_len`, `clamp_json`, `clamp_json_for_suffix`, `write_json_into`, `JsonWriter`
- `strfence.csv`: `needs_csv_quoting`, `csv_field_len`, `clamp_csv`, `clamp_csv_for_suffix`, `write_csv_into`
- `strfence.url`: `percent_encoded_len`, `clamp_url`, `clamp_url_for_suffix`, `write_url_into`, `UrlWriter`
- `strfence.xml`: `xml_escaped_len`, `clamp_xml`, `clamp_xml_for_suffix`, `write_xml_into`, `XmlWriter`
- `strfence.cstr`: `clamp_until_nul`, `clamp_until_nul_plan` and `clamp_until_nul_for_suffix` (returning `UntilNulPlan`, whose `stopped_at_nul` tells an interior `\0` stop, including one exactly at the cap, from a byte-cap stop), `clamp_nul_sanitized`, `clamp_nul_sanitized_for_suffix`, `write_cstr_prefix`, `write_cstr_prefix_for_suffix(dst, data, suffix="")` (prefix + marker + `\0` in one call; the marker is appended only when the payload cap, never a `\0` stop, truncated the input and it fits that cap, and a NUL-containing suffix raises `ValueError`), `write_nul_sanitized`, `CStrWriter(capacity, nul_sanitized=False, suffix="")`
- `strfence.hygiene`: `contains_bidi_control`, `first_bidi_control`, `contains_unsafe_display_control`, `first_unsafe_display_control`, `contains_line_separator_control`, `first_line_separator_control`, `contains_bare_cr`, `first_bare_cr`, the single-character predicates `is_bidi_control`, `is_unsafe_display_control`, `is_line_separator_control`, and the `BIDI_CONTROLS` / `LINE_SEPARATOR_CONTROLS` tuples
- `strfence.writer`: `BoundedWriter`
- `strfence.io`: `clamp_reader`, `read_utf8_stream`, `ChunkWriter`

## Status and exception vocabulary

The C `StrfenceStatus` enum, the `strfence_status_name` strings and the
`strfence` exception classes share one vocabulary: the
[status and exception vocabulary](../../docs/architecture.md#status-and-exception-vocabulary)
table in the architecture guide maps every status to its origin (core-derived
or C boundary only) and to the exception raised here (`StrfenceUtf8Error`
with `valid_up_to`, `error_len` and `chunks`; `ZeroLimitError`;
`CharacterTooWideError` with `offset`, `required` and `limit`;
`BufferTooSmallError` with `provided`; `StreamFinishedError`; the
Python-only `InputLimitExceededError` with `max_input_bytes`), and lists the
four C-boundary statuses that have no strfence class because they can never
be derived from a core result.

The shared test-vector file `tests/support/strfence-vectors.tsv` (in the
repository root) is derived from the Rust core; `bindings/python/tests/test_vectors.py`
drives every record through the installed package and compares text, `end`,
the byte counts, the encoded lengths and the `StrfenceUtf8Error` attributes
against it, locating the file relative to the test module rather than the
working directory.

## Building and Testing Locally

`bindings/python/Cargo.toml` depends on the core crate via `strfence = { path = "../.." }`, so building with `cargo` must run from a checkout with access to the repository root. The PEP 517 build and the sdist stand alone: `pip wheel ./bindings/python` fetches `maturin` into the build environment, and the sdist produced by `maturin sdist -m bindings/python/Cargo.toml` bundles the core crate, so it builds without the repository root.

Build a wheel from the checkout and verify it by installing it into a temporary directory and running the `unittest` suite against the installed package (nothing is staged into the checkout):

```sh
scratch=$(mktemp -d)
cargo +stable fetch --locked --manifest-path bindings/python/Cargo.toml
python3 -m pip wheel --no-deps --wheel-dir "$scratch/wheel" ./bindings/python
python3 -EB dev/verify_wheel.py --wheel "$scratch"/wheel/*.whl --tests bindings/python/tests
rm -rf -- "$scratch"
```

Pass `--python /path/to/python` to run the installed-package suite against another interpreter. `dev/verify_wheel.py` checks the archive (one extension module, empty `py.typed`, stub, `RECORD` entries, both license files, `Requires-Python: >=3.9`) before installing.

Run the Rust checks:

```sh
cargo +stable fetch --locked --manifest-path bindings/python/Cargo.toml
PYO3_PYTHON=$(command -v python3) cargo +stable test --locked --offline --no-default-features --manifest-path bindings/python/Cargo.toml
PYO3_PYTHON=$(command -v python3) cargo +stable clippy --locked --offline --manifest-path bindings/python/Cargo.toml --all-targets -- -D warnings
cargo +stable fmt --manifest-path bindings/python/Cargo.toml --check
PYO3_PYTHON=$(command -v python3) cargo +1.85.0 test --locked --offline --no-default-features --manifest-path bindings/python/Cargo.toml
```

The last command is the crate's declared minimum supported Rust version (`rust-version = "1.85"` in `bindings/python/Cargo.toml`); CI runs it on the Linux 3.14 entry.

CI builds wheels from the checkout for CPython 3.9–3.14 and 3.14t on Linux plus 3.14 and 3.14t on macOS and Windows, and from the sdist on the Linux 3.14 entry only, installs them with `pip`, and runs the suite with `-X dev`. An advisory job builds under PyPy and checks that the build stops with the single refusal above.

## Quick Example

```python
import io
import strfence

res = strfence.truncate(b"caf\xc3\xa9!", 4)
assert res.text == "caf"
assert res.end == 3
assert res.was_truncated

for piece in strfence.chunk("aé€", 3, output="bytes"):
    assert isinstance(piece, bytes)

writer = strfence.json.JsonWriter(16)
writer.write('a"')
writer.write("b\n")
result = writer.finish()            # EncodedWriteResult: b'a\\"b\\n'
assert result.written_bytes == 6 and not result.was_truncated

with strfence.io.ChunkWriter(io.BytesIO(), max_bytes=8) as sink:
    sink.write(b"caf\xc3\xa9!")      # binary sink: returns 6, the bytes accepted
    sink.finish()

# Lend caller-managed scratch space instead of letting the chunker allocate:
# the bytearray cannot be resized (BufferError) until the chunker is garbage-collected.
scratch = bytearray(4096)
chunker = strfence.StreamChunker(4096, buffer=scratch)
assert chunker.borrows_buffer

clamped = strfence.io.clamp_reader(io.BytesIO(b"caf\xc3\xa9 ok"), 4)
assert clamped.text == "caf" and clamped.was_truncated

# Lossy decoding is opt-in and delegated to CPython's decoder; the default stays strict.
lossy = strfence.io.read_utf8_stream(io.BytesIO(b"caf\xc3\xa9 \xff"), 64, errors="replace")
assert lossy == "café \ufffd"
```

# Strfence Python Bindings

Strict, zero-copy-friendly Python bindings over the Rust [`strfence`](../../README.md) library via PyO3 (`0.29.3`, locked in `Cargo.lock`), supporting CPython 3.9–3.14 including free-threaded 3.14t on Linux, macOS, and Windows.

## Highlights

- **Dual API (`str` + Buffer Protocol):** Every one-shot clamping, inspection, chunking, and encoding function and every incremental encoded writer (`JsonWriter`, `UrlWriter`, `XmlWriter`, `CStrWriter`, `BoundedWriter`) accepts `str` (using PEP 393 ASCII / cached UTF-8 fast paths) and 1D C-contiguous byte buffers (`bytes`, `bytearray`, `memoryview`, `array.array('B')`). The byte-stream classes (`Utf8StreamValidator`, `StreamClamper`, `StreamChunker`, and the binary `ChunkWriter`) accept byte buffers only and raise `TypeError` for `str`. Immutable inputs (`str`, `bytes`, and a `memoryview` of `bytes`) are read in place without copying the full payload; see [mutable inputs](#known-limitations) for the others. `chunk` and `chunk_markdown` copy every input except a plain `str` or `bytes`, because their iterators outlive the call. Non-contiguous, strided, multi-dimensional, or non-byte buffers are rejected cleanly with `BufferError`. So is a `ctypes` array; pass `memoryview(array).cast("B")` instead.
- **GIL release:** Native UTF-8 validation, single-pass budget clamping, streaming pushes, and buffer writes release the GIL (`py.detach`) for inputs of 2 KiB and more. For less, releasing it would take longer than the work.
- **Fail-closed strict UTF-8 & privacy:**
  - Unpaired UTF-16 surrogates in `str` raise a payload-free `UnicodeEncodeError`.
  - Invalid UTF-8 in byte buffers raises `StrfenceUtf8Error` (a `ValueError` subclass) exposing `.valid_up_to: int` and `.error_len: int | None` without leaking input bytes in exception messages.
  - All result, iterator, writer, and stream `__repr__()` implementations emit metadata only.
- **PEP 561 typing:** Ships `py.typed` and `.pyi` type stubs, one for the package and one for each submodule, for static type checkers; a unit test keeps the stubs in parity with the compiled module (member names in both directions, plus the parameter shape of every function, method, and constructor, so `output=` is keyword-only in the stub exactly as at runtime).
- **Zero-copy byte slicing:** Every result exposes `.original_len`, `.was_truncated`, and `.dropped_bytes`, except a `MarkdownChunk`, which is one piece of an input that loses nothing. Clamp results, `MarkdownChunk`, and `UntilNulPlan` add `.end` (UTF-8 byte boundary offset), `.text`, and `.slice(buf)`, which returns a zero-copy `memoryview` of the input; `write_*_into`, `write_cstr_prefix*`, and `write_nul_sanitized` results have `.end`, `.written_bytes`, and `.slice(dst)` but no `.text`; incremental-writer results have `.end`, `.text`, and `.bytes` but no `.slice`; `OwnedStreamClamp` (from `clamp_reader`) has only `.text`. Results are frozen, compare by value including their text or bytes, and hash consistently with `__eq__`, so they work in sets and as dictionary keys.
- **Markdown previews and chunks:** `strfence.markdown.clamp_markdown(data, max_bytes)` cuts Markdown where it still reads well and closes a fenced code block that the cut leaves open. `strfence.markdown.chunk_markdown(data, max_bytes)` splits a whole document, for example into chat messages: each chunk closes the code block it splits, and the next one reopens it. A split list keeps its levels, and a split table repeats its header. `.text` (also `str(result)`) is what to show. It includes what Strfence adds, such as a closing fence, and its length `.rendered_len` never exceeds `max_bytes`. `.body`, `.end`, `.slice(buf)`, and the `.start` of a chunk describe the part of the input alone; joining the `.body` of every chunk gives the input back.
- **Pull-based streaming:** `Utf8StreamValidator`, `StreamClamper`, and `StreamChunker` (`push`, `flush`, `finish`, `recover`, `total_bytes`) avoid per-chunk Python callback GIL roundtrips. `StreamChunker` and `chunk()` emit `str` by default or `bytes` with `output="bytes"`, so pipelines that write to sockets or files never pay a decode. `StreamChunker(max_bytes, buffer=bytearray(...))` and `ChunkWriter(sink, max_bytes, buffer=...)` borrow caller-managed scratch space instead of allocating it.
- **Incremental writers:** `strfence.writer.BoundedWriter`, and `strfence.json.JsonWriter`, `strfence.url.UrlWriter`, `strfence.xml.XmlWriter`, `strfence.cstr.CStrWriter` mirror the Rust `core::fmt::Write` adapters: feed text in pieces, then `finish()` returns the encoded bytes and byte-accounting metadata (`EncodedWriteResult`, `BoundedWriteResult`, `BoundedCStrResult`). All five take `suffix="..."`, a truncation marker appended only once output overflows the capacity (for `CStrWriter`, before the `\0`, and only when the payload capacity rather than an interior `\0` truncated the output); output that fits is never shortened to make room. The marker is copied verbatim, so for the encoded writers it must already be valid in the target format. A marker longer than the capacity is never appended, and overflowing output then retains nothing. The result's `written_bytes`, `text`, and `bytes` include the marker while `retained_prefix_bytes`/`retained_raw_bytes`, `end`, `dropped_bytes`, and `was_truncated` describe the input alone, and `suffix_applied` reports whether it was appended. `StreamClamper(max_bytes, suffix="...")` follows the same rule.
- **`io` adapters:** `strfence.io.clamp_reader(reader, max_prefix_bytes, max_input_bytes=None)` and `strfence.io.read_utf8_stream(reader, max_input_bytes, errors="strict")` read any `read()`-style object in bounded chunks, and `strfence.io.ChunkWriter` is a file-like object (`.write` returns the number of input bytes consumed, never a chunk count; `.flush`, `.finish`, `.recover`, `.close`, context manager) that pushes lossless UTF-8 chunks of at most `max_bytes` to any binary sink. `read_utf8_stream` is the one opt-in lossy path: pass `errors="replace"`, `"ignore"`, `"surrogateescape"`, or any handler `bytes.decode` accepts to decode the bounded input through CPython's own decoder.
- **Fail-closed sink and reader contracts:** a `ChunkWriter` sink's `write(data)` returns an `int` count of bytes accepted (the remainder is written again), `None` for a complete write, `0` (raises `OSError`, "made no progress"), more than `len(data)` (raises `OSError`, "reported more bytes than provided"), or anything else (raises `TypeError`); any exception latches, so later `write`, `flush`, and `finish` re-raise it without calling the sink again. A `ChunkWriter` takes part in garbage collection, so a sink that owns its writer is still collected. A reader's `read(n)` must return a bytes-like object, and anything else, including a list of integers or an `array.array('H')`, raises `TypeError`: `None` (a non-blocking raw stream) raises `BlockingIOError` instead of ending the input early, and `InterruptedError` is retried.

## Known limitations

- **Some functions encode a non-ASCII `str` in full.** CPython does not store
  such strings as UTF-8 (PEP 393). `truncate`, `truncate_chars` and their
  `_for_suffix` forms cut the string without encoding it, and the other clamp
  functions and `write_*_into` encode only the start that they can keep. They
  count and check the rest in every call. Inspection functions, `chunk`,
  `chunk_markdown`, every `write`, and clamps whose limit could hold the whole
  string encode all of it once, and CPython keeps the result in the object. ASCII
  `str` and `bytes` (also through a `memoryview`, except in `chunk` and
  `chunk_markdown`) are read in place, in the same time at any length for an
  ASCII `str`.
- **Mutable inputs are copied before they are validated.** Another thread can
  rewrite a `bytearray`, a `memoryview` of one, an `array.array('B')`, or an
  `mmap` while the GIL is released, and at any time on a free-threaded build.
  Text that was valid a moment ago could then stop being UTF-8, so the
  bindings copy such input into private memory and validate the copy. The
  clamp functions and `write_*_into` copy only the prefix they can keep, in
  addition to one 16 KiB block at a time of the rest; inspection functions,
  `chunk`, `chunk_markdown`, and every `push` and `write` copy the whole
  argument. Rewriting an input during a call can therefore mix old and new
  bytes or raise `StrfenceUtf8Error`, but never yields invalid text. Pass
  `bytes` to avoid the copy. The `dst` of a `write_*_into` function is written
  in place: do not write to it from another thread during the call.
- **`StreamChunker` working memory is `O(max_bytes)` from construction.** The
  default constructor allocates a zeroed `max_bytes` buffer up front. To
  avoid that allocation, lend a `bytearray` instead:
  `StreamChunker(max_bytes, buffer=bytearray(...))` (and
  `ChunkWriter(sink, max_bytes, buffer=...)`) borrow its first `max_bytes`
  bytes as scratch without copying or allocating. While borrowed the
  `bytearray` stays alive, is zeroed initially, has unspecified contents
  afterwards, and raises `BufferError` on any resize until the chunker is
  garbage-collected. Do not write to those bytes at all, from any thread,
  while the chunker is alive. Three ways of doing that are refused with
  `BufferError` and change nothing: lending them to a second chunker, using
  them as the `dst` of a `write_*_into` function, and passing them, or a view
  overlapping them, back as input to `push` or `write`. Any other write can
  garble the emitted text. If it leaves bytes that are not UTF-8, the chunker
  has lost text and raises `BufferError` from that call on. Bytes beyond the
  lent prefix are ordinary memory.
- **One object, one thread at a time.** `Utf8StreamValidator`,
  `StreamClamper`, `StreamChunker`, `ChunkWriter`, and the
  `JsonWriter`/`UrlWriter`/`XmlWriter`/`BoundedWriter`/`CStrWriter`
  classes release the GIL while working, and PyO3 admits one call per
  object at a time: a call that arrives while another thread is inside a
  call on the same object fails immediately with
  `RuntimeError('Already borrowed')` for mutating methods and
  `RuntimeError('Already mutably borrowed')` for read-only properties and
  `repr()`. The rejected call changes nothing, so guard shared objects with
  a lock or retry. On a free-threaded build the iterators that `chunk()` and
  `chunk_markdown()` return refuse overlapping calls in the same way.
- **One interpreter per process.** PyO3 does not support subinterpreters yet,
  so importing `strfence` in a second one raises `ImportError`.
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
  handler raises `LookupError` before anything is read. If the handler
  rejects the input, the `UnicodeDecodeError` keeps its offsets and reason
  but has an empty `.object`, so it does not carry the input. The input ceiling
  counts raw bytes in every mode. To lossily bound a prefix, read with
  `errors=` and then clamp the result with `truncate` or `truncate_chars`.
  The wire budgets follow their RFCs rather than the stdlib
  defaults: `json` never escapes non-ASCII (`ensure_ascii=False`), `url`
  percent-encodes `/` (there is no `safe=`), and `xml` escapes `'` as `&#39;`
  (not `&#x27;`).

## Modules

- Top-level: `truncate`, `truncate_for_suffix`, `truncate_chars`, `truncate_chars_for_suffix`, `floor_char_boundary`, `chunk` (`ChunkIterator` / `BytesChunkIterator`), `Utf8StreamValidator`, `StreamClamper`, `StreamChunker`, `ChunkWriter`, and the result types `ClampResult`, `Utf16ClampResult`, `EscapedClampResult`, `EscapedWriteResult`, `CsvClampResult`, `CsvWriteResult`, `UrlClampResult`, `UrlWriteResult`, `EncodedWriteResult`, `BoundedWriteResult`, `BoundedCStrResult`, `CStrWriteResult`, `NulSanitizedClampResult`, `NulSanitizedWriteResult`, `UntilNulPlan`, `MarkdownClampResult`, `MarkdownChunk` (from a `MarkdownChunkIterator`), `OwnedStreamClamp`
- `strfence.preview`: `clamp_lines`, `clamp_lines_for_suffix`, `clamp_max_lines`, `clamp_max_lines_for_suffix`, `clamp_words`, `clamp_words_for_suffix`
- `strfence.utf16`: `utf16_len`, `clamp_utf16`, `clamp_utf16_for_suffix`
- `strfence.json`: `json_escaped_len`, `clamp_json`, `clamp_json_for_suffix`, `write_json_into`, `JsonWriter(capacity, suffix="")`
- `strfence.csv`: `needs_csv_quoting`, `csv_field_len`, `clamp_csv`, `clamp_csv_for_suffix`, `write_csv_into`
- `strfence.url`: `percent_encoded_len`, `clamp_url`, `clamp_url_for_suffix`, `write_url_into`, `UrlWriter(capacity, suffix="")`
- `strfence.xml`: `xml_escaped_len`, `clamp_xml`, `clamp_xml_for_suffix`, `write_xml_into`, `XmlWriter(capacity, suffix="")`
- `strfence.markdown`: `clamp_markdown`, `clamp_markdown_for_suffix` (start the suffix with a line break: text on the same line as a closing fence stops it from closing the block), `chunk_markdown`
- `strfence.cstr`: `clamp_until_nul`, `clamp_until_nul_plan` and `clamp_until_nul_for_suffix` (returning `UntilNulPlan`, whose `stopped_at_nul` tells an interior `\0` stop, including one exactly at the cap, from a byte-cap stop), `clamp_nul_sanitized`, `clamp_nul_sanitized_for_suffix`, `write_cstr_prefix`, `write_cstr_prefix_for_suffix(dst, data, suffix="")` (prefix + marker + `\0` in one call; the marker is appended only when the payload cap, never a `\0` stop, truncated the input and it fits that cap, and a NUL-containing suffix raises `ValueError`), `write_nul_sanitized`, `CStrWriter(capacity, nul_sanitized=False, suffix="")`
- `strfence.hygiene`: `contains_bidi_control`, `first_bidi_control`, `contains_unsafe_display_control`, `first_unsafe_display_control`, `contains_line_separator_control`, `first_line_separator_control`, `contains_bare_cr`, `first_bare_cr`, the single-character predicates `is_bidi_control`, `is_unsafe_display_control`, `is_line_separator_control`, and the `BIDI_CONTROLS` / `LINE_SEPARATOR_CONTROLS` tuples
- `strfence.writer`: `BoundedWriter(capacity, suffix="")`
- `strfence.io`: `clamp_reader`, `read_utf8_stream`, `ChunkWriter`

## Status and exception vocabulary

The C `StrfenceStatus` enum, the `strfence_status_name` strings and the
`strfence` exception classes share one vocabulary: the
[status and exception vocabulary](../../docs/architecture.md#status-and-exception-vocabulary)
table in the architecture guide maps every status to its origin (core-derived
or C boundary only) and to the exception raised here (`StrfenceUtf8Error`
with `valid_up_to`, `error_len` and `chunks`; `ZeroLimitError`;
`CharacterTooWideError` with `offset`, `required` and `limit`;
`LimitTooSmallError`, raised by `chunk_markdown`, with the same three;
`BufferTooSmallError` with `provided`; `StreamFinishedError`; the
Python-only `InputLimitExceededError` with `max_input_bytes`), and lists the
four C-boundary statuses that have no strfence class because they can never
be derived from a core result. The `required` of `CharacterTooWideError` and
`LimitTooSmallError` is the smallest limit for the text at `offset`; other text
can need more, so retry in a loop.

The shared test-vector file `tests/support/strfence-vectors.tsv` (in the
repository root) is derived from the Rust core; `bindings/python/tests/test_vectors.py`
drives every record through the installed package, with `bytes` and with `str`
where the function accepts both, and compares every result and error attribute
against it. It locates the file relative to the test module, not the working
directory.

## Building and Testing Locally

`bindings/python/Cargo.toml` depends on the core crate via `strfence = { path = "../.." }`, so both `cargo` builds and `pip wheel ./bindings/python` need the full repository checkout (`pip` only fetches `maturin` into its build environment). The sdist stands alone: `maturin sdist -m bindings/python/Cargo.toml` bundles the core crate, so it builds without the repository root.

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

# A Markdown preview closes the code block that it cuts.
answer = "```sh\nmake\nmake test\n```\n"
preview = strfence.markdown.clamp_markdown(answer, 16)
assert preview.text == "```sh\nmake\n```" and preview.body == "```sh\nmake"

# Markdown chunks close and reopen it, and their bodies still join to the input.
chunks = list(strfence.markdown.chunk_markdown(answer, 20))
assert [str(chunk) for chunk in chunks] == ["```sh\nmake\n```", "```sh\nmake test\n```\n"]
assert "".join(chunk.body for chunk in chunks) == answer

writer = strfence.json.JsonWriter(16)
writer.write('a"')
writer.write("b\n")
result = writer.finish()            # EncodedWriteResult: b'a\\"b\\n'
assert result.written_bytes == 6 and not result.was_truncated

# A truncation marker costs room only when the output overflows.
writer = strfence.json.JsonWriter(8, suffix="...")
writer.write("hello world")
result = writer.finish()
assert result.text == "hello..." and result.suffix_applied and result.end == 5

with strfence.io.ChunkWriter(io.BytesIO(), max_bytes=8) as sink:
    sink.write(b"caf\xc3\xa9!")      # binary sink: returns 6, the bytes accepted
    sink.finish()

# Lend caller-managed scratch space instead of letting the chunker allocate:
# the bytearray cannot be resized (BufferError), and must not be written to, until the
# chunker is garbage-collected.
scratch = bytearray(4096)
chunker = strfence.StreamChunker(4096, buffer=scratch)
assert chunker.borrows_buffer

clamped = strfence.io.clamp_reader(io.BytesIO(b"caf\xc3\xa9 ok"), 4)
assert clamped.text == "caf" and clamped.was_truncated

# Lossy decoding is opt-in and delegated to CPython's decoder; the default stays strict.
lossy = strfence.io.read_utf8_stream(io.BytesIO(b"caf\xc3\xa9 \xff"), 64, errors="replace")
assert lossy == "café \ufffd"
```

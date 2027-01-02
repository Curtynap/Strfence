# Changelog

## Unreleased

### Markdown chunks keep lists, tables and links

- **Lists keep their levels:** a chunk that starts inside a list item always repeats
  the markers of that item and of the items around it. Before, it did so only where
  the text would have read as code or a heading. The rest of a split item could turn
  into a plain paragraph, and the items nested in it could move up a level.
- **Tables repeat their header:** a chunk that starts between two rows of a table
  repeats its header and delimiter row. Before, those rows showed as plain text.
- **Blocks that fit stay whole:** a table or code block that does not fit in the rest
  of a chunk starts the next one, if it fits whole there.
- **Text stays text:** a chunk no longer ends before a line of a paragraph that would
  start a list, HTML block or link definition on its own, such as `101. is a number`.
- **Links stay whole:** a word that would fit whole in the next chunk is no longer
  split. A link on a line of its own could be cut in two to fill a chunk, which broke
  it in both. Text without spaces, such as Chinese, is still cut where the limit falls.

In 362 README files split at 2,000 bytes, 214 list lines had the wrong level, 53 of 260
table rows showed as text, and 14 of 1,412 code blocks were split although they would
fit. Now there are none of these, in 1% more chunks.

### Faster Markdown

- `chunk_str_markdown` takes 2.5 to 3 times fewer instructions at limits of 1,000 to
  4,096 bytes, and 1.9 times fewer at 280, although it now keeps lists and tables. It no
  longer scans the whole input before the first chunk, unless a fence is long or deeply
  nested for the limit, and it scans the lines of most chunks once instead of twice.
- `clamp_str_markdown` takes 1.4 times fewer.

### Faster character limits

- `clamp_str_chars` and its `clamp_utf8_chars` and `*_for_suffix` forms skip whole
  blocks of text instead of single characters. A limit of 2,000 characters takes
  13 to 41 times fewer instructions.

### `bindings/python/` is faster

- **`truncate` and `truncate_chars`** cut a `str` by the characters that CPython
  stores, without converting it to UTF-8 and back. `truncate(s, 256).text` on a
  new string takes 1.3 to 4 times fewer instructions for 200 characters, 2 to 14
  times fewer for 4,000, and 4 to 28 times fewer for 100,000.
- **Other clamp functions and `write_*_into`** encode only the start that they can
  keep of a longer non-ASCII `str`. Before, the first call encoded all of it, which
  could also triple the memory of the string object.
- An ASCII `str` takes the same time at any length, because the binding no longer
  scans it.
- Inputs under 2 KiB keep the GIL, because releasing it took longer than the
  work, and a cut result builds its `text` once.
- **`StreamClamper.finish()` can be repeated** if it ran out of memory.
- **Tests:** new ones cover input limits that several reads exceed together,
  every result field in comparisons and `repr`, and streams after their end. The
  earlier GIL tests passed even if no scan released the GIL.

## V0.0.00402 · 2027-01-02

Sixth official GitHub release. It adds Markdown previews and chunks to the crate
and to both bindings. The Cargo package version is `0.0.402`, and registry
publishing remains disabled.

### Markdown

- **Previews that still render:** the new `markdown` module cuts Markdown to a
  byte budget. `clamp_str_markdown`, `clamp_utf8_markdown` and their
  `*_for_suffix` forms prefer to cut between blocks, then between lines, then
  between words, and they close a code block that the cut leaves open. The
  result, a `MarkdownPiece`, borrows its `body()` from the input and renders
  through `Display` or `write_into`.
- **Chunks that render on their own:** `chunk_str_markdown` and
  `chunk_utf8_markdown` split a document into messages of at most `max_bytes`. A
  code block that has to be split is closed in one chunk and reopened in the
  next, with its info string and inside the same list item or quote. A chunk that
  starts inside a list item repeats the list marker when its text would otherwise
  read as something else, such as code. The bodies of all chunks joined are the
  input. Every error comes before the first chunk, and
  `MarkdownChunkError::LimitTooSmall` names the smallest limit that works.
- **`bindings/c/`:** `strfence_markdown_clamp` and
  `strfence_markdown_clamp_for_suffix` plan a preview, and
  `strfence_markdown_write_into` and `strfence_markdown_write_into_for_suffix`
  write it. `StrfenceMarkdownChunker` lives in memory that the caller provides,
  borrows the input and writes one chunk per call. A buffer that is too short
  for the next chunk returns `BUFFER_TOO_SMALL` with the needed length and skips
  nothing. The new status `STRFENCE_STATUS_LIMIT_TOO_SMALL` is 11.
- **`bindings/python/`:** `strfence.markdown` has `clamp_markdown`,
  `clamp_markdown_for_suffix` and `chunk_markdown`. Results have the rendered
  `text` and the `body` taken from the input. `LimitTooSmallError` has `offset`,
  `required` and `limit`.
- **Tests:** the shared vector file has 35 Markdown records over six new
  operations, 418 over 69 in all, and the expected output of each new one is
  written by hand or follows from the rules that the oracle checks. The property
  suite and the allocation tests cover both functions.

### Fixed in `bindings/python/`

- **Text that could not be delivered is no longer lost without notice:** if
  Python runs out of memory while `StreamChunker` or `ChunkWriter.recover()`
  hands over text that has already left the chunker, every later call raises
  `MemoryError` too. Before, a caller that handled the error could finish the
  stream without learning that a chunk was missing.
- **Importing in a second interpreter** of the same process raises
  `ImportError`. It used to raise `PanicException`, which `except Exception`
  does not catch.

## V0.0.00401 · 2027-01-01

Fifth official GitHub release, and the first with C and Python bindings. The
Cargo package version is `0.0.401`, because Cargo does not accept leading zeros.
Registry publishing remains disabled.

### Project policy and documentation

- **AI contribution policy:** `docs/AI_CONTRIBUTIONS.md` sets the rules for
  changes made with AI tools (disclose them, meet the same checks, own every
  line, one focused change per pull request), defines the `ai-generated` and
  `ai-assisted` labels and the `Assisted-by: <tool>` commit trailer, and gives
  maintainers a triage order. The pull request template has a matching
  disclosure section, and `CONTRIBUTING.md` links to the policy.
- **The documents describe a public, open source repository:** `README.md`,
  `SECURITY.md`, `CODE_OF_CONDUCT.md`, and `docs/launch.md` no longer say the
  project is private. `SECURITY.md` explains how to ask for a private report
  channel when GitHub's form is unavailable, the conduct policy names GitHub's
  abuse reports as the independent route, `README.md` has a license section,
  and `SUPPORT.md` says where to ask for help.
- **The C header is checked against the library:** `dev/test_c_abi.py` compares
  every struct field, status code, and prototype in `strfence.h` with the
  exported Rust definitions, in both directions. Two swapped fields or parameters
  of the same type, or a declared function that is not exported, used to pass
  every test.
- **Install instructions that match the documented API:** the README's Cargo
  snippet now uses `branch = "main"`. The `V0.0.004` tag it used before lacks
  APIs that the README's own example calls, and it has no `bindings/`.
- **Documents and manifests name the same release:** `dev/test_docs.py` compares
  the release that the documents name with the newest one in this file and with
  the Cargo version.

### Core

- **A truncation suffix on every writer and on `StreamClamper`:**
  `stream_encode::BoundedJsonWriter::with_suffix`,
  `BoundedUrlWriter::with_suffix`, `BoundedXmlWriter::with_suffix`, and
  `stream::StreamClamper::with_suffix` append a suffix such as `"..."` to
  truncated output, under the rule `BoundedWriter` and `BoundedCStrWriter`
  already follow: output that fits the whole buffer is never shortened, the
  suffix is copied without encoding it, and one that is longer than the buffer
  is omitted. `EncodedWriteResult` and `StreamClampResult` gain
  `suffix_applied()`, and `StreamClampResult` gains `retained_prefix_bytes()`.
  **Breaking for code that names these types:** they now take two lifetimes
  (`BoundedJsonWriter<'buf, 'suf>`, `BoundedUrlWriter<'buf, 'suf>`,
  `BoundedXmlWriter<'buf, 'suf>`, `StreamClamper<'buf, 'suf>`). `new` keeps its
  behavior and returns `<'buf, 'static>`.
- **Scalar-count clamping for raw bytes:** `clamp_utf8_chars` and
  `clamp_utf8_chars_for_suffix` validate the whole slice and return the exact
  `core::str::from_utf8` error, including for bytes past the cap.
- **Suffix forms of the combined line and byte cap:**
  `preview::clamp_str_max_lines_for_suffix` and
  `preview::clamp_utf8_max_lines_for_suffix` reserve the suffix when either cap
  truncates. The `preview` docs now say that only LF and CRLF end a line, and
  name the `hygiene` check for each other separator.
- **One name for the number of input bytes kept:** every write and streaming
  result, and every writer, has `raw_prefix_len()`. `retained_raw_bytes()` and
  `retained_prefix_bytes()` are unchanged and return the same number.
- **Public boundary helpers:** `floor_char_boundary_utf8` finds a scalar
  boundary in bytes the caller has validated, and `stream::clamp_prefix_end`
  finds where a captured stream prefix ends. Both are `const` and never panic.
- **More `truncate_*` aliases and traits:** the suffix and scalar-count helpers
  have `truncate_*` names at the crate root. `json::EscapedClampResult` and
  `cstr::NulSanitizedPlan` implement `AsRef<str>`, `AsRef<[u8]>`, and `Display`
  for their raw prefix.
- **NUL-fenced planners with a stop reason:** `cstr::clamp_str_until_nul_plan`
  and `cstr::clamp_utf8_until_nul_plan` return an `UntilNulPlan` whose
  `stopped_at_nul()` is exactly the rule `write_cstr_prefix` applies to
  `truncated_at_nul()` (`input.as_bytes().get(text().len()) == Some(&0)`, so a
  `\0` sitting exactly at the byte cap counts as a NUL stop). The existing
  `clamp_str_until_nul` and `clamp_utf8_until_nul` keep their `ClampResult`
  signatures as thin projections of the plan, with unchanged `Utf8Error` parity.
  `UntilNulPlan` carries the `ClampResult` trait set (`AsRef<str>`,
  `AsRef<[u8]>`, `Display`, `Clone`, `Copy`, `PartialEq`, `Eq`, `Hash`) and a
  metadata-only `Debug`.
- **Suffix reservation for the NUL-fenced family:** `cstr::clamp_str_until_nul_for_suffix`
  and `cstr::clamp_utf8_until_nul_for_suffix` reserve `suffix_bytes` only when
  the byte cap truncated the prefix; a prefix that an interior `\0` stopped is
  the complete NUL-fenced string and is returned unchanged (so
  `clamp_str_until_nul_for_suffix("abcdef\0gh", 8, 3)` keeps `"abcdef"` where a
  `was_truncated` trigger would cut it to `"abcde"`). Whenever the byte cap
  truncated the result and `suffix_bytes <= max_bytes`,
  `text().len() + suffix_bytes <= max_bytes`.
  `cstr::write_cstr_prefix_for_suffix(dst, input, suffix)` writes prefix,
  `suffix`, and `\0` in one call with the same capacity-only rule; the suffix is
  applied only when it is non-empty and `suffix.len() <= dst.len() - 1`, and a
  longer suffix leaves an empty prefix and is omitted, exactly as
  `writer::BoundedWriter::finish` does. `CStrWriteResult` gains
  `retained_prefix_bytes()` and `suffix_applied()`; `written_bytes()` includes
  an applied suffix while `dropped_bytes()` and `was_truncated()` describe the
  input alone (unchanged values without a suffix), and
  `write_cstr_prefix_for_suffix(dst, input, "")` equals `write_cstr_prefix`.
- **`stream_encode::BoundedCStrWriter<'buf, 'suf>` with a truncation suffix:**
  `until_nul_with_suffix(buf, suffix)` and `nul_sanitized_with_suffix(buf,
  suffix)` append `suffix` before the `\0` when payload capacity (never an
  interior `\0` stop) truncated the formatted input and the suffix fits the
  payload capacity. The suffix is not reserved up front: once output overflows,
  the payload backs off to a mark of the last scalar (or U+FFFD) boundary
  within `payload_capacity() - suffix.len()`, so a replacement is never split,
  and `BoundedCStrResult::suffix_applied()` reports the outcome while
  `written_bytes()` includes the suffix and `retained_raw_bytes()` /
  `dropped_bytes()` do not. Under the sanitizing policy, `had_nul()` describes
  the output that was kept, so it is `false` when making room for the suffix
  dropped the only U+FFFD. The plain constructors are the empty-suffix case and
  stay byte-identical. `BoundedCStrResult::nul_terminated()` is now derived from
  `bytes_with_nul()` (same value).

### Language bindings (`bindings/c/` and `bindings/python/`)

- **`bindings/c/` truncation suffixes:** `strfence_json_writer_init_with_suffix`,
  `strfence_url_writer_init_with_suffix`, `strfence_xml_writer_init_with_suffix`,
  `strfence_stream_clamper_init_with_suffix`, `_init_alloc_with_suffix`, and
  `_new_with_suffix` mirror the core's `with_suffix` constructors, and
  `strfence_preview_clamp_max_lines_for_suffix` completes the preview family.
  `StrfenceEncodedWriteResult` gains `suffix_applied`, and
  `StrfenceStreamClampResult` gains `suffix_applied` and
  `retained_prefix_bytes`. Both structs changed size, so recompile C code that
  was built against an earlier header.
- **`bindings/c/` rejects input that overlaps a borrowed buffer:** pushing a
  chunk, or writing input, from inside the buffer that the handle still borrows
  was undefined behavior that returned `OK`. The clamper, the chunker, and all
  five writers now return `INVALID_ARGUMENT` and stay usable. Suffixes that
  overlap the constructor's buffer are rejected the same way, before they are
  read.
- **`bindings/c/` finished writers stay finished:** any call on a writer after
  `*_finish` returns `STREAM_FINISHED` and leaves `dst` alone. It used to return
  `OK` and could write again.
- **`bindings/c/` a pulled chunk can be pushed back:** passing the pointer from
  `strfence_stream_chunker_next_chunk` to `strfence_stream_chunker_push` on the
  same handle read freed memory. The chunk now stays valid until the next pull.
- **`bindings/c/` rules a caller could not discover:** the header now says that
  calls on one handle must be serialised, even when they take a `const` pointer,
  and that a `StrfenceChunkCallback` must not throw a C++ exception or `longjmp`
  out. `strfence_utf8_validator_new` returns NULL when memory runs out, as
  documented, instead of aborting the process.
- **`bindings/python/` truncation suffixes:** `json.JsonWriter`,
  `url.UrlWriter`, `xml.XmlWriter`, and `StreamClamper` take `suffix="..."` and
  follow the core's rule. `ClampResult` and `EncodedWriteResult` gain
  `suffix_applied`, and `preview.clamp_max_lines_for_suffix` completes the
  preview family.
- **`bindings/python/` input that can change is copied before it is validated:**
  `str`, `bytes`, and a `memoryview` of `bytes` are read in place. A `bytearray`,
  an `array.array`, an `mmap`, or a view of one can be rewritten by another
  thread during the call, which used to be undefined behavior. The binding now
  copies such input into private memory first: a concurrent write can mix old and
  new bytes or raise `StrfenceUtf8Error`, but never yields invalid text.
- **`bindings/python/` lent scratch is guarded:** the `bytearray` passed as
  `buffer=` cannot be lent to a second chunker, used as the `dst` of a `write_*`
  function, or passed back as input to `push` or `write`. Each raises
  `BufferError` and changes nothing. If other code overwrites it with bytes that
  are not UTF-8, the chunker raises `BufferError` from then on.
- **`bindings/python/` a push that runs out of memory counts nothing:**
  `StreamClamper.push` reserves memory before it counts the chunk, so the caller
  can push the same chunk again. The extension installs its panic hook when it is
  imported; installing it later could leave a forked child process stuck.
- **`bindings/python/` the type stubs work in a type checker:** each submodule has
  its own stub file, so `import strfence.json` is accepted. `ChunkWriter` can be
  used as a type, `BoundedCStrResult.bytes_with_nul()` returns `bytes`, and an
  `mmap` is accepted as input. mypy rejected the README's example before. The
  parity test now compares constructors too.
- **`bindings/python/` a decoding error no longer carries the input:** when an
  `errors=` handler of `strfence.io.read_utf8_stream` rejects the input, the
  `UnicodeDecodeError` keeps its offsets and its reason, and its `object` is empty.
- **`bindings/python/` a `str` or `bytes` subclass is read as the text it holds:**
  the text is copied and the object is not kept. `.text` is always a plain `str`,
  and an object that owns its own result can be garbage collected.
- **`bindings/python/` functions name the module they live in:**
  `strfence.json.clamp_json` used to name the module `json`, so `pickle` and
  `inspect` looked for it in the standard library.
- **`bindings/python/` objects behave as Python expects:** `ChunkWriter` and
  `StreamChunker` take part in garbage collection. `EncodedWriteResult`,
  `BoundedWriteResult`, and `BoundedCStrResult` compare and hash their output
  bytes as well as the counts. `ChunkWriter.write` returns the number of bytes it
  consumed for every kind of buffer, and its `repr` shows the real state.
  `clamp_reader` and `read_utf8_stream` raise `TypeError` when `read()` returns
  something that is not bytes-like, such as a list of integers.
- **`bindings/python/` binding-only behaviours pinned and documented:** the
  paths that exist only in the binding now have regression tests. A reader
  whose `read()` returns `None` raises `BlockingIOError` from `clamp_reader`,
  strict `read_utf8_stream`, and the opt-in `errors=` path instead of ending
  the input early; a reader raising `InterruptedError` once is retried; the
  `ChunkWriter` sink contract holds (`None` is a complete write and `write`
  still returns the accepted input length, `0` raises `OSError` "made no
  progress" and latches, a count above `len(data)` raises `OSError`
  "reported more bytes than provided", and anything else raises `TypeError`);
  `cstr.clamp_until_nul` on bytes validates the whole slice (a bad byte
  beyond `max_bytes` still raises) while the NUL is searched only within the
  cap; and after `finish()` every writer getter reads `0`/`False` while the
  byte accounting lives on the returned result (`suffix` and `nul_sanitized`
  keep their configured values). The `finish()` docstrings, the `.pyi` class
  docstrings, the `ChunkWriter` class docstring, and the `io` bullets of
  `bindings/python/README.md` now state these contracts, and
  `is_unsafe_display_control`'s docstring no longer reads as if DEL and
  bidirectional controls were exempt: it mirrors `src/hygiene.rs` (C0
  controls other than `\t`, `\n`, and `\r`, ASCII DEL, C1 controls, or any
  bidirectional control), with `\x7f` and U+202E asserted `True` in the
  embedded-Python test. `BufferTooSmallError`'s docstring names both
  conditions that raise it, including a `buffer=` `bytearray` shorter than
  `max_bytes`. The root `README.md` names the writers where they live
  (`strfence.json.JsonWriter`, `strfence.url.UrlWriter`,
  `strfence.xml.XmlWriter`, `strfence.cstr.CStrWriter`, and
  `strfence.writer.BoundedWriter`), and both READMEs state that CI verifies
  wheels from the checkout for every interpreter but from a standalone sdist
  on the Linux 3.14 entry only.
- **`bindings/python/` one object, one thread at a time:** two tests back the
  `unsafe impl Send`/`Sync` on `StreamChunker`, `ChunkWriter`, and the five
  incremental writers. A deterministic test parks one thread inside
  `ChunkWriter.write` (through a sink that blocks) and asserts that `write`,
  `flush`, the `total_bytes` property, and `repr` from the main thread fail
  with exactly `RuntimeError('Already borrowed')` or
  `RuntimeError('Already mutably borrowed')` and change nothing; a second
  test hammers one object of each class from four barrier-started threads
  and requires every call to either succeed or be refused with those two
  messages while the finished output is a permutation of the accepted input
  plus a serial tail (a rejection is never asserted, because it is
  timing-dependent on GIL builds). `bindings/python/README.md` documents the
  limitation.
- **`bindings/python/` internal sink helper unexported, stub corrected, results
  hashable:** `strfence.io.ChunkWriter.deliver` is no longer a Python method.
  It wrote arbitrary bytes to the sink without the UTF-8 validation `write`
  applies, bypassing the fail-closed contract of the class; it is now a plain
  Rust helper. The stub-parity test compares stub and runtime members in both
  directions and the parameter shape of every function and method, so a
  runtime-only member or a keyword-only parameter declared positional fails it.
  The `__init__.pyi` stub accordingly marks `output` keyword-only on `chunk`
  and every `StreamChunker` method (matching the pyo3 signatures: passing it
  positionally raises `TypeError`), and `ReadableBuffer`, `WritableBuffer`, and
  `TextInput` accept `array.array`, which the runtime always did. Every result
  class that defines `__eq__` (the fifteen `*Result`/`*Plan` types and
  `OwnedStreamClamp`) now defines `__hash__` over exactly the fields `__eq__`
  compares, so results can be deduplicated in sets and used as dictionary keys
  like the Rust results.
- **`bindings/c/` every declaration and every struct field documented:**
  each of the 156 `strfence_*` declarations and every field of the 25 result
  and error structs in `strfence.h` now carries its own `/** */` doc comment
  (mirroring the Rust docs), stating the units of every `*_len` and `max_*`
  parameter (UTF-8 bytes, UTF-16 code units, or escaped/encoded bytes) and
  what each `written_bytes`, `raw_prefix_len`, `retained_raw_bytes`,
  `original_len`, `dropped_bytes`, `encoded_len`, and `sanitized_len` counts.
  The General contracts gain a *Short destination* contract: only
  `strfence_stream_clamper_copy` with `dst_len < retained_len` and the stream
  chunker constructors with a buffer under 4 bytes return
  `STRFENCE_STATUS_BUFFER_TOO_SMALL`; `*_write_into`, `strfence_cstr_write_*`,
  and the in-place writers treat a `dst` too short for the whole encoded
  output, even `dst_len == 0`, as truncation (`STRFENCE_STATUS_OK` with
  `was_truncated = true`, only whole escape items written), and their only
  error statuses are `NULL_POINTER`, `LENGTH_OVERFLOW`, `INVALID_ARGUMENT`
  (overlap or a misaligned out-pointer), and `INVALID_UTF8`.
  `strfence_cstr_clamp_until_nul` now states that `was_truncated` is true
  whenever an interior `\0` or the byte cap stopped the scan.
  `dev/test_c_smoke.py` keeps the header that way: a declaration or field
  without its own `/** */` block, one block shared by two declarations, or a
  `*_len` / `max_*` parameter whose doc states no unit after naming it fails
  the test. No ABI or behaviour change: comment-only header edits.
- **`bindings/c/` writer accessors and the chunk-limit query are tested:**
  the URL, XML, and C-string in-place writers are now polled through their
  full accessor set (`*_writer_capacity`, `_written_bytes`,
  `_retained_raw_bytes`, `_original_len`, `_was_truncated`, and
  `_had_nul`/`_payload_capacity`) in both the Rust FFI tests and the C smoke
  test, agreeing with the `finish` results (an interior `\0` stop counts as
  truncation under the until-NUL policy, while under `nul_sanitized = true` a
  fitted `\0` is replaced with U+FFFD and only sets `had_nul`, which both
  harnesses now pin), the `sizeof`/`alignof` queries are compared with the exact
  Rust layout for all five writers, and `strfence_stream_chunker_max_bytes`
  is exercised for every chunker constructor plus its NULL contracts. No
  exported C function is untested any more.
- **`bindings/c/` NUL-fenced stop reason and truncation marker:** Adds
  `StrfenceUntilNulPlan` (`retained_len`, `original_len`, `dropped_bytes`,
  `was_truncated`, `stopped_at_nul`) filled by the new
  `strfence_cstr_clamp_until_nul_plan` and
  `strfence_cstr_clamp_until_nul_for_suffix`, `strfence_cstr_write_prefix_for_suffix`,
  and `strfence_cstr_writer_init_with_suffix` (a new symbol beside
  `strfence_cstr_writer_init` that borrows the suffix until `finish`, like
  `strfence_bounded_writer_init`). `StrfenceCStrWriteResult` appends
  `retained_prefix_bytes` and `suffix_applied`, and
  `StrfenceBoundedCStrResult` appends `suffix_applied`; `written_bytes` includes
  an applied suffix while the retained and dropped counts exclude it. The suffix
  is validated like the input (strict UTF-8), must be NUL-free and disjoint from
  `dst` (`STRFENCE_STATUS_INVALID_ARGUMENT`), and must be non-null even when
  empty. `StrfenceClampResult` is unchanged.
- **`bindings/python/` NUL-fenced stop reason and truncation marker:** Adds the
  top-level `UntilNulPlan` result (`text`, `end`, `original_len`,
  `was_truncated`, `dropped_bytes`, `stopped_at_nul`, `slice`),
  `cstr.clamp_until_nul_plan(data, max_bytes)`,
  `cstr.clamp_until_nul_for_suffix(data, max_bytes, suffix_bytes)`,
  `cstr.write_cstr_prefix_for_suffix(dst, data, suffix="")`, and
  `cstr.CStrWriter(capacity, nul_sanitized=False, suffix="")`. `CStrWriteResult`
  gains `retained_prefix_bytes` and `suffix_applied`, with `end` now an alias of
  `retained_prefix_bytes` (so `end`, `dropped_bytes`, and `was_truncated` exclude
  an applied suffix exactly like the Rust accessors while `written_bytes` and
  `slice(dst)` include it; no value changes without a suffix), and
  `BoundedCStrResult` gains `suffix_applied`. A suffix containing NUL raises
  `ValueError`. The `.pyi` stub covers every new name and the stub-parity test
  checks `UntilNulPlan`.

- **`bindings/c/` whole-buffer validation contract and `*_trusted` variants:**
  The header's General contracts now state that every `(input, input_len)`
  function validates all `input_len` bytes as strict UTF-8 before computing
  anything, at `O(input_len)` cost, and that a malformed byte anywhere (past
  the cap or past an interior `\0`) returns `STRFENCE_STATUS_INVALID_UTF8`
  with no result written. A runtime that already guarantees UTF-8 can opt out
  through six new byte-level entry points: `strfence_truncate_utf8_trusted`,
  `strfence_clamp_utf8_for_suffix_trusted`, and
  `strfence_floor_char_boundary_trusted` (`O(1)`);
  `strfence_clamp_chars_trusted` and
  `strfence_clamp_chars_for_suffix_trusted` (`O(max_chars)`); and
  `strfence_cstr_clamp_until_nul_trusted` (`O(min(max_bytes, input_len))`).
  They take no `out_error`, never validate, never return
  `STRFENCE_STATUS_INVALID_UTF8`, and stay in bounds on arbitrary bytes
  because they never build a `&str`. The previously undocumented
  `strfence_cstr_*` declarations now state the validation contract, and
  `strfence_floor_char_boundary` no longer describes itself as its own
  mirror. No `*_trusted` form exists for the encoded, preview, `utf16`,
  `chunk`, or `nul_sanitized` entry points, which need a real `&str`.
- **`bindings/c/` per-scalar hygiene and bounded writer capacity:** Adds
  `strfence_hygiene_is_bidi_control`,
  `strfence_hygiene_is_unsafe_display_control`, and
  `strfence_hygiene_is_line_separator_control`, which classify one Unicode
  code point without UTF-8-encoding it into a scratch buffer and return
  `STRFENCE_STATUS_INVALID_ARGUMENT` for a non-scalar code point
  (`0xD800..=0xDFFF` or above `0x10FFFF`) instead of `false`, plus the
  `strfence_hygiene_bidi_controls` and
  `strfence_hygiene_line_separator_controls` table getters (pass
  `out == NULL` with `cap == 0` to query the length), giving C the same
  per-scalar hygiene surface as the Python binding.
  `strfence_bounded_writer_capacity` reports the `dst_len` passed to
  `strfence_bounded_writer_init`, so every in-place writer now has a
  `*_writer_capacity` accessor.
- **`bindings/c/` status and version diagnostics:** `strfence_status_name` now
  takes a `uint32_t` and returns `"UNKNOWN"` for any code outside
  `StrfenceStatus` (source- and ABI-compatible; previously undefined
  behaviour). The header exposes `STRFENCE_VERSION_MAJOR`, `_MINOR`, `_PATCH`,
  and `STRFENCE_VERSION_STRING`; the runtime string comes from
  `CARGO_PKG_VERSION` instead of a hand-written literal, and tests tie the
  macros, the root manifest, and `strfence_version()` together.
  `strfence_stream_clamper_new_with_status` reports why a heap clamper
  constructor returned NULL, the `STRFENCE_STATUS_BUFFER_TOO_SMALL` docs list
  its sites, and `strfence_stream_chunker_total_bytes` follows one rule in
  both bindings: a failed push never lowers the counter below what earlier
  pushes accepted.
- **`bindings/c/` (`strfence-ffi`):** Add standalone zero-dependency C99/C11
  FFI bindings (`bindings/c/include/strfence.h`, `staticlib`/`cdylib`/`rlib`)
  exposing UTF-8 truncation, suffix reservation, stack-allocated
  `StrfenceChunkCursor` iteration, opaque streaming handles
  (`StrfenceUtf8Validator`, `StrfenceStreamClamper`, `StrfenceStreamChunker`),
  `preview`, `utf16`, `json`, `csv`, `url`, `xml`, `cstr`, and `hygiene`, with
  strict non-null/overflow/aliasing contracts, `extern "C"` panic guards,
  Rust FFI tests (`bindings/c/tests/ffi_tests.rs`), and a C11 smoke test
  (`bindings/c/tests/c_smoke.c`).
- **`bindings/python/` (`strfence-py`):** Add standalone PyO3 (`0.29.3`)
  Python bindings (`strfence` package targeting Python 3.9–3.14, PEP 561
  `py.typed` and `.pyi` stubs) supporting `str` and 1D C-contiguous buffer
  protocol inputs (`bytes`, `bytearray`, `memoryview`, `array.array('B')`),
  GIL release (`py.detach`), zero-copy `.slice(buf)` `memoryview` slicing,
  fail-closed lone-surrogate and `StrfenceUtf8Error` handling, metadata-only
  `__repr__`, pull-based streaming (`Utf8StreamValidator`, `StreamClamper`,
  `StreamChunker`), and submodules `preview`, `utf16`, `json`, `csv`, `url`,
  `xml`, `cstr`, and `hygiene`.
- **`bindings/c/` in-place handles and writers:** Every opaque streaming
  handle and encoded writer can now be built directly in caller-provided
  storage with `strfence_utf8_validator_init`,
  `strfence_stream_clamper_init`/`_init_alloc`,
  `strfence_stream_chunker_init`/`_init_alloc`, `strfence_json_writer_init`,
  `strfence_url_writer_init`, `strfence_xml_writer_init`,
  `strfence_cstr_writer_init`, and `strfence_bounded_writer_init`, using the
  `STRFENCE_*_STORAGE(name)` macros and the target-independent
  `STRFENCE_*_SIZE`/`_ALIGN` upper bounds with `strfence_*_sizeof()` and
  `strfence_*_alignof()` queries (the storage macros forward plain integer
  `*_LITERAL` forms because MSVC only accepts a number token inside
  `__declspec(align(...))`); in-place streaming handles are released with the
  matching `*_deinit`, writers need no release, and none of them allocate when
  the caller supplies the working buffer. Adds `strfence_floor_char_boundary`,
  `strfence_clamp_chars`, and `strfence_clamp_chars_for_suffix`, and the
  `StrfenceEncodedWriteResult`, `StrfenceBoundedWriteResult`, and
  `StrfenceBoundedCStrResult` types. The header keeps undefined macros out of
  `#if` expressions and prefers `__declspec(align)` under MSVC so it stays
  clean at `/W4 /WX`. Derives the pointers exported by
  `strfence_stream_chunker_next_chunk` and `strfence_stream_chunker_recover`
  after storing the chunk, fixing a Stacked-Borrows violation reported by
  Miri (the bytes were always valid; the borrow was not).
- **`bindings/c/` installation:** `dev/install_c_bindings.py` installs
  `strfence.h` and the static library into a prefix together with pkg-config
  (`bindings/c/strfence.pc.in`, `Libs.private` from
  `rustc --print native-static-libs`) and CMake
  (`bindings/c/cmake/strfenceConfig.cmake.in`, imported target
  `strfence::strfence`, and `strfenceConfigVersion.cmake.in`) metadata;
  `--verify` builds and runs the C smoke test as a consumer of the fresh prefix
  (`dev/c-consumer/CMakeLists.txt`) through each of the two that is on `PATH`.
- **`bindings/c/` smoke test on every platform:** `dev/c_smoke.py` builds the
  release library and compiles and runs the smoke test with `cc` on POSIX
  hosts and MSVC through `vswhere` and `vcvars64` on Windows, linking the
  extra system libraries the Rust `staticlib` needs; `--compiler` and
  `--extra-flags` support sanitizer runs. The installer ignores an unusable
  `pkg-config` (Strawberry Perl's broken shim on Windows runner images)
  unless one was explicitly required.
- **`bindings/python/` API additions:** Adds `io` adapters
  (`strfence.io.clamp_reader`, `read_utf8_stream` with bounded reads and an
  `InputLimitExceededError` guard, and the file-like `ChunkWriter` that
  pushes lossless chunks to any binary `write(b)` sink), incremental writers
  (`strfence.writer.BoundedWriter`, `JsonWriter`, `UrlWriter`, `XmlWriter`,
  and `CStrWriter` with `EncodedWriteResult`, `BoundedWriteResult`, and
  `BoundedCStrResult` byte accounting), `output="bytes"` on `chunk()` and
  every `StreamChunker` method (`BytesChunkIterator`), a `buffer=bytearray(...)`
  parameter on `StreamChunker` and `ChunkWriter` that borrows the first
  `max_bytes` bytes of a caller's `bytearray` as scratch space instead of
  allocating (a held buffer export keeps it alive and makes every resize raise
  `BufferError` until the chunker is collected; `borrows_buffer` reports the
  mode), an opt-in `errors=` handler on `strfence.io.read_utf8_stream`
  (`"strict"` by default and fail-fast; any other handler accepted by
  `bytes.decode` decodes the bounded input through CPython's own decoder so
  `surrogateescape`/`replace` match the stdlib, and an unknown name raises
  `LookupError` before anything is read), `floor_char_boundary`,
  `truncate_chars`, `truncate_chars_for_suffix`, the hygiene
  single-character predicates `is_bidi_control`, `is_unsafe_display_control`,
  and `is_line_separator_control` with the `BIDI_CONTROLS` and
  `LINE_SEPARATOR_CONTROLS` tuples, and `OwnedStreamClamp`. The `.pyi` stub
  covers every new name with overloads and is kept in parity by a unit test.
- **`bindings/python/` packaging:** Commits `Cargo.lock` so CI fetches the
  locked PyO3 dependency set (`cargo fetch --locked`) instead of resolving
  online, ships `LICENSE-MIT` and `LICENSE-APACHE` copies declared through
  `license-files` so checkout-built wheels carry both licenses, and adds
  `dev/verify_wheel.py`, which inspects a built wheel (one extension module,
  empty `py.typed`, stub, `RECORD`, licenses, `Requires-Python: >=3.9`),
  installs it into a temporary directory, and runs the suite against the
  installed package. The sdist bundles the core crate and builds standalone.
  Wheels are verified on CPython 3.9–3.14 and free-threaded 3.14t; PyPy is
  unsupported (PyO3 exposes neither PEP 393 string data nor the buffer
  protocol there), and `build.rs` now refuses a PyPy build with a single
  `cargo::error` before the crate compiles: a crate-level `compile_error!`
  still let the missing-method errors through behind the message.

### CI and documentation

- The `bindings-python` job now enforces the Python crate's declared MSRV:
  the Linux 3.14 entry installs Rust 1.85.0 and runs
  `cargo +1.85.0 test --locked --offline --no-default-features` after
  Clippy, so a PyO3 bump or crate edit that breaks 1.85 fails CI instead of
  only users on the documented minimum. The matrix grows from nine to eleven
  entries with free-threaded `3.14t` on `macos-latest` and `windows-latest`,
  matching the README's "free-threaded 3.14t on Linux, macOS, and Windows"
  claim; the eleven required check names in
  `dev/rulesets/integration.json` and `docs/launch.md` are unchanged (the
  two new entries stay advisory). `dev/test_verification_entrypoints.py`
  pins the eleven-entry count and the two `include:` lines, and
  `dev/test_verify_wheel.py` pins the MSRV command.
- The C smoke driver enforces the header's compatibility claim on every OS:
  `dev/c_smoke.py` links and runs `bindings/c/tests/c_smoke.c` once as strict
  C11 and then as strict C99, C17, C++17, and C++20 (`STANDARDS`), with
  `--cxx` selecting the POSIX C++ compiler (default `c++`) beside
  `--compiler`; MSVC has no C99 mode, so the Windows matrix is C11, C17,
  C++17, and C++20 (`/std:c17`, then `/EHsc /std:c++17` and `/EHsc /std:c++20`
  with `/Tp` on the source alone, because `/TP` makes `cl` read the static
  library as C++ source). Linking rather than compiling only is what catches a header
  that loses its `extern "C"` guards, and the UBSan smoke run passes
  `--cxx clang++` so the C++ modes link the clang runtime. A mocked
  `main()` test pins the five build-and-run invocations and the failure
  paths, so the matrix cannot be dropped silently.
- Run offline `bindings/c` debug/release tests, the C11 smoke test through
  `dev/c_smoke.py`, and the install plus consumer verification (CMake on every
  platform, pkg-config on Linux) on Linux with Rust 1.85.0 and stable and on
  macOS and Windows with stable; replace the
  staged-library `bindings-python` job with an eleven-entry matrix
  (`ubuntu-latest` on CPython 3.10–3.14 and free-threaded 3.14t, end-of-life
  3.9 on `ubuntu-24.04` with the last `actions/setup-python` v6 release
  because v7 dropped it and the newest Ubuntu image ships no 3.9 build, plus
  `macos-latest` and `windows-latest` on 3.14 and free-threaded 3.14t)
  that fetches the locked dependency set, runs Clippy, tests the crate on its
  declared MSRV 1.85.0 on the Linux 3.14 entry, builds real wheels
  from the checkout and (on
  one entry) from a standalone sdist, and verifies each with
  `dev/verify_wheel.py`; add an advisory `sanitizers` job on a pinned
  nightly (Miri and AddressSanitizer over the C FFI tests, UBSan over the C
  smoke test) that is deliberately not a required check; and add an advisory
  `bindings-python-pypy` job that builds under PyPy 3.11 and checks that the
  refusal is the only error printed.
- `dev/rulesets/integration.json` and `docs/launch.md` now require eleven
  checks: the previous six plus `Python bindings (ubuntu-24.04, 3.9)`,
  `(ubuntu-latest, 3.14)`, `(ubuntu-latest, 3.14t)`, `(macos-latest, 3.14)`,
  and `(windows-latest, 3.14)` (the macOS/Windows 3.14t entries stay
  advisory); `test_verification_entrypoints.py` checks that every required
  context is a job the workflow can report, that the matrix produces eleven
  entries, and that its `include:` list carries 3.14t on `macos-latest` and
  `windows-latest`.
- `dev/benchmark_strfence.py` tolerates `EPIPE` when closing a child's stdin
  after the child exited without draining it, removing a transient
  `BrokenPipeError` in the A/B parity harness under parallel test runs.
- Document both bindings across `README.md`, `CONTRIBUTING.md`,
  `CHANGELOG.md`, `docs/architecture.md`, `dev/README.md`, and the
  per-binding READMEs.

### Testing

- **Shared cross-language test vectors:** `tests/support/corpus.rs` generates the
  383 vectors of `tests/support/strfence-vectors.tsv` (63 operations,
  hex-encoded, with NUL-bearing and invalid inputs and per-step stream and
  writer scripts) from the public core API. An oracle in the same file, which
  never calls `strfence`, works out every expected output a second time, and the
  generator refuses to write a file when the core disagrees with it.
  `tests/vectors.rs` fails when the checked-in file is stale or has lost a
  record. Regenerate it with
  `STRFENCE_UPDATE_VECTORS=1 cargo test --test vectors -- --ignored`; a normal
  `cargo test` never writes files.
- **Both bindings are checked against the same file:**
  `bindings/c/tests/vectors_ffi.rs` drives every record through `strfence_ffi`,
  and every operation that has a `*_trusted` twin through both entry points.
  `bindings/python/tests/test_vectors.py` runs every operation that accepts both
  types with `bytes` and with `str`, and compares every result and error
  attribute. Both fail on an unknown operation, parameter, or field, and on any
  record they skipped.
- **One status vocabulary:** the
  [status and exception vocabulary](docs/architecture.md#status-and-exception-vocabulary)
  table maps every `StrfenceStatus` value to `strfence_status_name`, its origin,
  and the Python exception. `test_strfence.py` pins the Python exception
  attributes, `.gitattributes` pins the vector file to LF newlines, and the
  packaged-crate checks cover the four new test files (43 packaged files).

## V0.0.004 · 2026-12-31

Fourth official private GitHub release. The Cargo package version is `0.0.4`.
Registry publishing remains disabled.

### New modules (`no_std`, zero-allocation, `#![forbid(unsafe_code)]`)

- **`preview`:** Single-pass line- and word-boundary UTF-8 preview clamping
  returning `ClampResult`. Provides LF/CRLF whole-line clamping
  (`clamp_str_lines`, `clamp_str_lines_for_suffix`, `clamp_utf8_lines`,
  `clamp_utf8_lines_for_suffix`) that backs up before `\r` when a cap lands
  between `\r` and `\n` (eliminating orphan bare `\r`), combined line- and
  byte-count capping (`clamp_str_max_lines`, `clamp_utf8_max_lines`), and
  Unicode-whitespace word-boundary clamping (`clamp_str_words`,
  `clamp_str_words_for_suffix`, `clamp_utf8_words`,
  `clamp_utf8_words_for_suffix`) with clean `floor_char_boundary` fallback for
  oversized tokens and full-slice SIMD `Utf8Error` parity.
- **`csv`:** Single-pass RFC 4180 CSV field quoting detection
  (`needs_csv_quoting`), saturating length measurement (`csv_field_len`),
  byte-budget clamping (`clamp_str_csv_field`, `clamp_str_csv_field_for_suffix`,
  `clamp_utf8_csv_field`, `clamp_utf8_csv_field_for_suffix`, `CsvClampResult`),
  and zero-allocation writers (`write_csv_field`, `write_csv_field_into`,
  `CsvWriteResult`). Tracks surrounding `"..."` quoting transitions (+2 bytes)
  and doubled internal `""` quotes without ever leaving unclosed quotes,
  unpaired internal quotes, or split UTF-8 scalars, reserves plain suffix room
  only on truncation, and reuses the SIMD tail validator for exact `Utf8Error`
  parity.
- **`stream_encode`:** Infallible streaming encoded and C-FFI
  `core::fmt::Write` writers targeting caller-owned `&mut [u8]` buffers:
  `BoundedJsonWriter`, `BoundedUrlWriter`, `BoundedXmlWriter` (finalizing to
  `EncodedWriteResult`), and `BoundedCStrWriter` (`until_nul` and
  `nul_sanitized` policies finalizing to `BoundedCStrResult`). Preserves UTF-8
  scalar boundaries, escape/entity atomicity, and trailing `\0` termination
  across arbitrary `write!` / `writeln!` calls, matches single-shot
  `json`/`url`/`xml`/`cstr` writers byte-for-byte, treats empty writes at exact
  capacity as no-ops, and emits metadata-only `Debug`.

### Verification and documentation

- Add zero-dependency deterministic cross-module property and adversarial
  invariant test suite (`tests/property_invariants.rs`) verifying tightness,
  monotonicity, suffix reservation, writer parity, exact `core::str::from_utf8`
  `Utf8Error` parity across all 20 `*_utf8*` clamping entrypoints +
  `chunk_utf8`, arbitrary-split streaming equivalence & recovery (including
  `std` `ChunkWriter`, `clamp_reader`, `read_utf8_stream`), and universal
  metadata-only `Debug` secret redaction across every public `Debug` type.
- Add zero-allocation `GlobalAlloc` tests for `preview`, `csv`, and all four
  `stream_encode` writers (including valid and malformed 1 MiB tails) in
  `dev/path-consumer/tests/clamp_allocations.rs`, expand `.crate` archive
  verification to all 39 expected files, and update `README.md`, crate docs,
  `docs/pitch.md`, `docs/architecture.md`, `CONTRIBUTING.md`, `SECURITY.md`,
  and `dev/README.md`.

## V0.0.003 · 2026-12-31

Third official private GitHub release. The Cargo package version is `0.0.3`.
Registry publishing remains disabled.

### New modules (`no_std`, zero-allocation, `#![forbid(unsafe_code)]`)

- **`url`:** Single-pass RFC 3986 §2.3 percent-encoding measurement
  (`percent_encoded_len`), byte-budget clamping (`clamp_str_percent_encoded`,
  `clamp_str_percent_encoded_for_suffix`, `clamp_utf8_percent_encoded`,
  `clamp_utf8_percent_encoded_for_suffix`, `UrlClampResult`), and
  zero-allocation encoders (`write_percent_encoded`,
  `write_percent_encoded_into`, `UrlWriteResult`). Preserves unreserved ASCII
  (`A-Za-z0-9-._~`) verbatim and emits uppercase `%XX` for all other bytes
  without splitting `%XX` triplets or multi-byte UTF-8 scalars (6/9/12 encoded
  bytes), reserves suffix bytes only on truncation, and reuses the SIMD tail
  validator for full-slice `&[u8]` validation with exact `core::str::from_utf8`
  error parity.
- **`xml`:** Single-pass XML 1.0 and HTML4/HTML5 5-entity escaping measurement
  (`xml_escaped_len`), byte-budget clamping (`clamp_str_xml_escaped`,
  `clamp_str_xml_escaped_for_suffix`, `clamp_utf8_xml_escaped`,
  `clamp_utf8_xml_escaped_for_suffix`, `XmlClampResult`), and zero-allocation
  writers (`write_xml_escaped`, `write_xml_escaped_into`, `XmlWriteResult`).
  Escapes `&` (`&amp;`), `<` (`&lt;`), `>` (`&gt;`), `"` (`&quot;`), and `'`
  (`&#39;`) without ever half-emitting an entity reference or splitting a
  Unicode scalar, reserves suffix bytes only on truncation, and reuses the SIMD
  tail validator for full-slice `&[u8]` validation with exact `Utf8Error`
  parity.

### Streaming `std::io::Write` adapter (`features = ["std"]`)

- **`stream::ChunkWriter`:** Caller-buffered `std::io::Write` adapter over
  `StreamChunker` (`new`, `max_bytes`, `sink`, `sink_mut`, `into_inner`,
  `finish`, `recover`) backed by internal `no_std` fallible push/flush/finish
  helpers. Preserves split multi-byte scalars across arbitrary writes and
  `flush()`, rejects incomplete trailing scalars on `finish()` with one-time
  `recover()`, halts immediately and latches sink `io::Error` fail-closed
  (overriding `write_all` and remapping `Interrupted` to `Other` so `io::copy`
  and `write_all` never loop or duplicate chunks), and uses metadata-only
  `Debug`.

### Verification and documentation

- Add `wasm32-unknown-unknown` `--no-default-features --release` target
  checks alongside `riscv64gc-unknown-none-elf` on Linux CI (Rust 1.85.0 and
  stable).
- Add zero-allocation `GlobalAlloc` tests for `url` and `xml` (valid and
  malformed inputs including 1 MiB tails) in
  `dev/path-consumer/tests/clamp_allocations.rs`, expand `.crate` archive
  verification to all 32 expected files, and update `README.md`, crate docs,
  `docs/pitch.md`, `docs/architecture.md`, `CONTRIBUTING.md`, `SECURITY.md`,
  and `dev/README.md`.

## V0.0.002 · 2026-12-31

Second official private GitHub release. The Cargo package version is `0.0.2`.
Registry publishing remains disabled.

### New modules (`no_std`, zero-allocation, `#![forbid(unsafe_code)]`)

- **`utf16`:** Zero-allocation UTF-16 code-unit measurement (`utf16_len`) and
  clamping (`clamp_str_utf16`, `clamp_str_utf16_for_suffix`,
  `clamp_utf8_utf16`, `clamp_utf8_utf16_for_suffix`, `Utf16ClampResult`).
  Never splits UTF-8 scalars or UTF-16 surrogate pairs, reserves suffix code
  units only on actual truncation, and reuses the SIMD tail validator for
  full-slice `&[u8]` validation with exact `core::str::from_utf8` error parity.
- **`writer`:** Infallible bounded `core::fmt::Write` formatting into
  caller-owned byte buffers (`BoundedWriter::new`, `BoundedWriter::with_suffix`,
  `BoundedWriteResult`). Backs off on Unicode scalar boundaries across
  multiple `write!` calls, tracks saturating `original_len()`, treats empty
  writes at exact capacity as no-ops, and appends the configured suffix only
  when formatted output overflows.

### Privacy, reliability, and documentation

- Omit text, suffixes, unused buffer bytes, and reader messages from `Debug`
  output across all public types. Explicit text access and `Display` retain
  their documented behavior.
- Explain how read boundaries affect stream counters after a failed read.
- Check new commits, Git identities, ref names, history, staged files, and
  archives for private content. Keep raw Clippy diagnostics out of CI.
- Verify bare-metal `riscv64gc-unknown-none-elf`, update CI to Python 3.14,
  enforce clean checkouts, add zero-allocation tests for `utf16` and `writer`,
  and prove chunk reassembly, split reads, and one-time recovery in the
  offline showcase.
- Rewrite the developer pitch, `str::floor_char_boundary` differentiation, and
  contributor roadmap across `README.md`, crate docs, `CONTRIBUTING.md`, and
  `docs/pitch.md`.

## Version ordering

`v0.1.0` marks an older development snapshot. It was never an official
GitHub release. Git version sorting puts it ahead of every `V0.0` release, so
pin the exact release tag. None of these tags will move.

Cargo reads `0.0.401` as patch number 401. That sorts above `0.0.4`, and it
would also sort above a `0.0.5`, so the Cargo versions after it continue from
`0.0.402`. A first registry version should sort above all existing tags.

## V0.0.001 · 2026-12-19

First official private GitHub release. The Cargo package version is `0.0.1`.
Registry publishing is disabled.

### UTF-8 byte limits

- `truncate_str` and `truncate_utf8` borrow the longest prefix that fits and
  report omitted bytes. The original `clamp_str` and `clamp_utf8` names are aliases.
- `chunk_str` and `chunk_utf8` return lossless borrowed slices. They reject
  zero limits and report an oversized character before returning any chunks.
- `stream::StreamChunker` accepts fragmented input in a caller-provided
  buffer of four bytes or more. It supports explicit flushing, byte offsets
  for errors and one-time recovery of valid pending text.

### Additional tools

- The stream module also supports incremental validation, bounded previews
  and optional allocating `std` readers.
- Helpers cover suffix reservations, scalar counts, JSON escaping, C string
  buffers and display-control inspection.
- The [compiler diagnostic example](docs/diagnostics.md) demonstrates
  truncation in a command-line tool.

### Verification

- Test the dependency-free `no_std` core with Rust 1.85 and latest stable.
- Check heap allocations and measure throughput and latency, including
  time to the first live chunk. Verify benchmark inputs and compiler selection.
- Scan source, filenames and release packages for sensitive references.

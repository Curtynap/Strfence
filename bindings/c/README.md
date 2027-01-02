# Strfence C99/C11 FFI Bindings (`strfence-ffi`)

Standalone C/C++ FFI wrapper over [`strfence`](../../README.md), exposing
strict UTF-8 truncation, suffix-reserved and scalar-count clamping,
`floor_char_boundary`, lossless chunking, incremental streaming
validation/clamping/chunking, bounded and encoded `Write` adapters
(`BoundedWriter`, JSON, URL, XML, NUL-fenced C strings), line/word previews,
Markdown previews and chunks that close their fenced code blocks,
UTF-16 code-unit budgets, RFC 8259 JSON / RFC 4180 CSV / RFC 3986 URL /
XML/HTML budgets, C-FFI NUL handling, and display hygiene inspection
(whole-string scans; the per-scalar `strfence_hygiene_is_bidi_control`,
`strfence_hygiene_is_unsafe_display_control`, and
`strfence_hygiene_is_line_separator_control` predicates, which classify one
code point without a scratch buffer and return
`STRFENCE_STATUS_INVALID_ARGUMENT` for `0xD800..=0xDFFF` and values above
`0x10FFFF`; and the `strfence_hygiene_bidi_controls` and
`strfence_hygiene_line_separator_controls` table getters).

## Building

From the repository root:

```sh
cargo build --release --offline --manifest-path bindings/c/Cargo.toml
```

This builds `libstrfence_ffi.a` (`staticlib`), `libstrfence_ffi.dylib`/`.so`
(`cdylib`), and `libstrfence_ffi.rlib` under `bindings/c/target/release/`.
The crate depends only on the core `strfence` crate and builds offline.

## Installing into a prefix (pkg-config and CMake)

`dev/install_c_bindings.py` copies the header and static library into a
prefix and generates pkg-config and CMake package metadata next to them:

```sh
python3 -EB dev/install_c_bindings.py --prefix "$HOME/strfence" --toolchain stable --verify
```

| Installed file | Consumer entry point |
| --- | --- |
| `include/strfence.h` | `#include <strfence.h>` |
| `lib/libstrfence_ffi.a` (`strfence_ffi.lib` on Windows) | `pkg-config --static --libs strfence` or `strfence::strfence` |
| `lib/pkgconfig/strfence.pc` | `PKG_CONFIG_PATH=<prefix>/lib/pkgconfig pkg-config --cflags --libs strfence` |
| `lib/cmake/strfence/strfenceConfig.cmake` | `find_package(strfence CONFIG REQUIRED)` with `CMAKE_PREFIX_PATH=<prefix>` |

`--libdir` selects another directory relative to the prefix; CMake only
searches `lib` and `lib64` by default, so any other value must be passed as
`-Dstrfence_DIR=<prefix>/<libdir>/cmake/strfence`. `--verify` builds and runs
the C smoke test against the fresh prefix through each of `pkg-config` and
CMake that is on `PATH`, and fails when neither is; add `--require-pkg-config`
or `--require-cmake` to insist on one. The CMake run uses
[`dev/c-consumer/CMakeLists.txt`](../../dev/c-consumer/CMakeLists.txt), the
reference CMake consumer.

## Compiling and Running the C Smoke Test

`dev/c_smoke.py` builds the release static library, then links and runs the
smoke test once as strict C11 and once more in every language mode of its
`STANDARDS` matrix: strict C99, C17, C++17, and C++20. POSIX hosts use `cc`
(`--compiler`) for the C modes and `c++` (`--cxx`) for the C++ modes; Windows
locates MSVC through `vswhere`, which has no C99 mode, so there the matrix is
C11, C17, C++17, and C++20:

```sh
python3 -EB dev/c_smoke.py --toolchain stable
```

Manually on macOS / Linux (linking the static library; the C++ modes need the
`-x` tokens because the source keeps its `.c` name and the static library must
not be parsed as C++):

```sh
cc -std=c11 -Wall -Wextra -Wpedantic -Werror \
  -I bindings/c/include \
  bindings/c/tests/c_smoke.c \
  bindings/c/target/release/libstrfence_ffi.a \
  -lpthread -ldl -lm \
  -o /tmp/strfence_c_smoke && /tmp/strfence_c_smoke
c++ -std=c++17 -Wall -Wextra -Wpedantic -Werror \
  -I bindings/c/include \
  -x c++ bindings/c/tests/c_smoke.c -x none bindings/c/target/release/libstrfence_ffi.a \
  -lpthread -ldl -lm \
  -o /tmp/strfence_c_smoke_cxx17 && /tmp/strfence_c_smoke_cxx17
```

The header and smoke test compile as strict C99, C11, C17, C++17, and C++20
with warnings promoted to errors. The driver enforces that on every OS CI
runs (`cc`/`c++` on Linux and macOS, MSVC on Windows), linking and running
each mode rather than only compiling it, so a header edit that drops the
`extern "C"` guards or breaks the C99 (`__attribute__((aligned))`) or C++
(`alignas`) branch of `STRFENCE_ALIGNED` fails the build.

Every `strfence_*` declaration and every struct field in `strfence.h` carries
its own `/** */` doc comment, including the units (UTF-8 bytes, UTF-16 code
units, escaped or encoded bytes) of every `*_len` and `max_*` parameter;
`dev/test_c_smoke.py` keeps that true, failing on a declaration or field
without its own block, on a length or budget parameter whose doc names it
without stating its unit, and on a comment that names a `strfence_*` function or
`Strfence*` type the header does not declare.

## In-place handles (no heap allocation)

Every opaque streaming handle and writer can be constructed directly in
caller-provided storage, so callers that avoid heap-allocated handles never
need the `*_new`/`*_free` pairs. (The FFI crate itself needs a target with Rust
`std`; only the core `strfence` crate is `no_std`.) Declare storage with the
matching macro and initialize it in place. Release a streaming handle with
`*_deinit`; a writer needs no release after its `*_finish`, and a Markdown
chunker, which exists only in place, needs none at all:

```c
#include "strfence.h"

STRFENCE_STREAM_CLAMPER_STORAGE(store);           /* aligned uninitialized bytes */
STRFENCE_WRITER_STORAGE(json_store);
uint8_t prefix[32];
uint8_t json_out[64];

StrfenceStreamClamper *clamper = (StrfenceStreamClamper *)store;
StrfenceJsonWriter *json = (StrfenceJsonWriter *)json_store;
StrfenceStreamUtf8Error stream_err;
StrfenceUtf8Error err;
StrfenceStreamClampResult clamped;
StrfenceEncodedWriteResult json_result;

strfence_stream_clamper_init(clamper, prefix, sizeof(prefix));   /* borrows `prefix`; init_alloc uses a heap buffer instead */
strfence_stream_clamper_push(clamper, (const uint8_t *)"caf\xc3\xa9", 5, &stream_err);
strfence_stream_clamper_finish(clamper, &clamped, &stream_err);  /* the text is prefix[0..clamped.retained_len] */
strfence_stream_clamper_deinit(clamper);                         /* `deinit(NULL)` is a no-op */

strfence_json_writer_init(json, json_out, sizeof(json_out));
strfence_json_writer_write(json, (const uint8_t *)"a\"b", 3, &err);
strfence_json_writer_finish(json, &json_result);
```

| Handle | Storage macro | In-place constructor | Release |
| --- | --- | --- | --- |
| `StrfenceUtf8Validator` | `STRFENCE_UTF8_VALIDATOR_STORAGE` | `strfence_utf8_validator_init` | `strfence_utf8_validator_deinit` |
| `StrfenceStreamClamper` | `STRFENCE_STREAM_CLAMPER_STORAGE` | `strfence_stream_clamper_init(storage, prefix_buf, len)` (borrows the buffer) or `strfence_stream_clamper_init_alloc(storage, max_bytes)`; `strfence_stream_clamper_init_with_suffix` and `strfence_stream_clamper_init_alloc_with_suffix` also take `suffix, suffix_len, out_error` | `strfence_stream_clamper_deinit` |
| `StrfenceStreamChunker` | `STRFENCE_STREAM_CHUNKER_STORAGE` | `strfence_stream_chunker_init(storage, chunk_buf, len, out_error)` or `strfence_stream_chunker_init_alloc(storage, max_bytes, out_status, out_error)` | `strfence_stream_chunker_deinit` |
| `StrfenceJsonWriter`, `StrfenceUrlWriter`, `StrfenceXmlWriter` | `STRFENCE_WRITER_STORAGE` | `strfence_<kind>_writer_init(writer, dst, dst_len)` or `strfence_<kind>_writer_init_with_suffix(writer, dst, dst_len, suffix, suffix_len, out_error)` | none needed |
| `StrfenceCStrWriter` | `STRFENCE_WRITER_STORAGE` | `strfence_cstr_writer_init(writer, dst, dst_len, nul_sanitized)` or `strfence_cstr_writer_init_with_suffix(writer, dst, dst_len, nul_sanitized, suffix, suffix_len, out_error)` | none needed |
| `StrfenceBoundedWriter` | `STRFENCE_WRITER_STORAGE` | `strfence_bounded_writer_init(writer, dst, dst_len, suffix, suffix_len, out_error)` | none needed |
| `StrfenceMarkdownChunker` | `STRFENCE_MARKDOWN_CHUNKER_STORAGE` | `strfence_markdown_chunker_init(storage, input, input_len, max_bytes, out_error)` (borrows `input`) | none needed |

The `STRFENCE_*_SIZE` / `STRFENCE_*_ALIGN` constants are upper bounds on the
handle size and alignment on every supported target, so storage of that size
and alignment is always sufficient; `strfence_*_sizeof()` and
`strfence_*_alignof()` report the exact (smaller or equal) values at runtime.
(The `STRFENCE_*_SIZE_LITERAL` / `_ALIGN_LITERAL` forms behind them exist
because MSVC only accepts a number token inside `__declspec(align(...))`; the
storage macros forward those, so the public constants stay `size_t`-typed.)
Storage must be aligned to the reported alignment
(`STRFENCE_STATUS_INVALID_ARGUMENT` otherwise), and `deinit` must receive the
same pointer that was initialized — never pass such handles to `*_free`.

A buffer handed to an in-place constructor must outlive the handle and must be
neither read nor written by the caller while it is borrowed: until `finish` for
a writer's `dst`, until `finish` for a clamper's `prefix_buf` (which may then be
read, but not modified before `deinit`), and until `deinit` for a chunker's
`chunk_buf`. A `suffix` is borrowed until `finish`. The `input` of a Markdown
chunker is borrowed until the last `strfence_markdown_chunker_next` call; the
caller may read it, but not modify it.

A finished writer must not be used again before a new `*_init` on its storage.
While the storage is untouched, every such call returns
`STRFENCE_STATUS_STREAM_FINISHED` and leaves `dst` alone; once the storage has
been reused or released, calling is undefined behaviour.

## Contracts & Safety

- **Header:** [`bindings/c/include/strfence.h`](include/strfence.h) (`#ifdef __cplusplus` guarded).
- **Strict non-null contract:** Required pointer parameters must be non-null
  even when the associated byte length is `0` (passing `NULL` returns
  `STRFENCE_STATUS_NULL_POINTER`). Parameters explicitly documented as
  `optional, may be NULL` (such as `out_error`) are zeroed on entry when non-null.
- **Length & overlap checks:** Byte lengths exceeding `PTRDIFF_MAX` or wrapping
  the address space return `STRFENCE_STATUS_LENGTH_OVERFLOW`. Overlapping
  non-empty `dst` and `input` buffers in `*_write_*` functions return
  `STRFENCE_STATUS_INVALID_ARGUMENT`. So does a `chunk` or `input` that overlaps
  the buffer an in-place handle still borrows, a `dst` that overlaps the `input`
  a Markdown chunker borrows, and a `suffix` that overlaps the buffer passed to
  the same constructor; a rejected chunk, input, or `dst` leaves the handle
  unchanged and usable.
- **Validation and `*_trusted` variants:** Every function taking
  `(input, input_len)` validates all `input_len` bytes as strict UTF-8 before
  computing anything, whatever `max_bytes`, `max_chars`, or `index` say. A
  malformed byte anywhere (past the cap, or past an interior `\0`) returns
  `STRFENCE_STATUS_INVALID_UTF8` and writes no result, and the validation
  costs `O(input_len)` even for a tiny cap, so bound the input itself to bound
  the work. Two functions check their limit first: `strfence_chunk_utf8_init` or
  `strfence_markdown_chunker_init` with `max_bytes == 0` returns
  `STRFENCE_STATUS_ZERO_LIMIT` without validating `input`.
  A runtime that already guarantees UTF-8 (CPython `str`, the JVM,
  .NET, JavaScript) opts out through six byte-level `*_trusted` entry points:
  `strfence_truncate_utf8_trusted`, `strfence_clamp_utf8_for_suffix_trusted`,
  and `strfence_floor_char_boundary_trusted` (`O(1)`; the last backs up at
  most 3 bytes), `strfence_clamp_chars_trusted` and
  `strfence_clamp_chars_for_suffix_trusted` (`O(max_chars)`), and
  `strfence_cstr_clamp_until_nul_trusted` (`O(min(max_bytes, input_len))`).
  They take no `out_error`, never validate, and never return
  `STRFENCE_STATUS_INVALID_UTF8`. The input must be valid UTF-8 for a
  meaningful result; on malformed input the result is an unspecified offset
  that is always in bounds and never undefined behaviour, because they compute
  from raw bytes and never build a `&str`. The suffix is `_trusted` rather
  than the core's `_str`, which in a C header reads as a NUL-terminated string.
  No `*_trusted` form exists for the encoded (`json`, `csv`, `url`, `xml`),
  `preview`, `markdown`, `utf16`, `chunk`, or `nul_sanitized` entry points: they
  need a real `&str`, and a sound prefix-validating design needs per-function
  lookahead analysis.
- **Unwind & privacy safety:** All FFI entrypoints catch unexpected Rust panics
  at the `extern "C"` boundary (`STRFENCE_STATUS_INTERNAL_ERROR`) and never
  include input payload bytes in diagnostics or status strings. The reverse
  direction is not covered: a `StrfenceChunkCallback` must return normally. It
  must not let a C++ exception escape and must not `longjmp` out; catch inside
  the callback and report the failure through `user_data`. An exception that
  reaches the library is undefined behaviour.
- **One handle, one thread at a time:** The library does no locking. The caller
  must serialise all calls on one handle, including those taking a `const`
  pointer. A handle may move between threads, and different handles may be used
  concurrently.
- **Truncation suffixes on streams and encoded output:**
  `strfence_json_writer_init_with_suffix`, `strfence_url_writer_init_with_suffix`,
  `strfence_xml_writer_init_with_suffix`, and the three
  `strfence_stream_clamper_*_with_suffix` constructors follow the rule of
  `strfence_bounded_writer_init`. Output that fits the buffer gains no suffix.
  Once it overflows, the retained output backs off to the last whole scalar or
  escape item within `capacity - suffix_len`, and `finish` appends the suffix; a
  suffix longer than the buffer leaves the output empty and is omitted. The
  suffix is copied verbatim, never encoded, so pass text that is valid in the
  target format (`%E2%80%A6` in a URL). `suffix` must be strict UTF-8
  (`STRFENCE_STATUS_INVALID_UTF8`). `StrfenceEncodedWriteResult.written_bytes`
  and `StrfenceStreamClampResult.retained_len` (the length
  `strfence_stream_clamper_data` reports) include an applied suffix;
  `retained_raw_bytes`, `retained_prefix_bytes`, `dropped_bytes`, and
  `was_truncated` describe the input alone, and `suffix_applied` tells them
  apart. `strfence_preview_clamp_max_lines_for_suffix` reserves the suffix when
  either the line cap or the byte cap truncates.
- **NUL-fenced buffers with a truncation marker:** `strfence_cstr_clamp_until_nul_plan`
  and `strfence_cstr_clamp_until_nul_for_suffix` fill a `StrfenceUntilNulPlan`
  whose `stopped_at_nul` says whether an interior `\0` (including one exactly at
  `max_bytes`) or the byte cap ended the prefix, so a caller can tell "the string
  was NUL-terminated" from "it was cut". `strfence_cstr_write_prefix_for_suffix`
  and `strfence_cstr_writer_init_with_suffix` append `suffix` before the `\0`
  only when the payload cap (`dst_len - 1`), never a `\0` stop, truncated the
  input and `suffix_len <= dst_len - 1`; a longer suffix leaves an empty prefix
  and is omitted, and the suffix room is reserved only once output overflows.
  `suffix` must be strict UTF-8 (`STRFENCE_STATUS_INVALID_UTF8`), NUL-free and
  disjoint from `dst` (`STRFENCE_STATUS_INVALID_ARGUMENT`). In the results,
  `written_bytes` includes an applied suffix while `retained_prefix_bytes`
  (`StrfenceCStrWriteResult`), `retained_raw_bytes` (`StrfenceBoundedCStrResult`),
  `dropped_bytes`, and `was_truncated` describe the input alone, matching the
  Rust accessors. `had_nul` of a `nul_sanitized` writer describes the retained
  output: it is false when making room for the suffix dropped the only U+FFFD.
- **Markdown previews and chunks:** `strfence_markdown_clamp` plans a preview
  whose body is `input[0..retained_len]`; `rendered_len` also counts the closing
  fence that is added when `closes_fence` is true. `strfence_markdown_write_into`
  writes the rendered preview to `dst`. `strfence_markdown_clamp_for_suffix` and
  `strfence_markdown_write_into_for_suffix` also reserve `suffix_bytes` when
  `input` does not fit whole. The caller appends the suffix: when
  `was_truncated` is true and `suffix_bytes <= dst_len`, copy it to
  `dst + rendered_len`. It must start with a line break, because text on the same
  line as a closing fence, whether added or already in the body, stops it from
  closing the block.
  `strfence_markdown_chunker_init` splits a whole document into chunks of at most
  `max_bytes` and reports every error before the first chunk.
  `STRFENCE_STATUS_LIMIT_TOO_SMALL` means that the scalar or code block at
  `StrfenceChunkError.offset` needs a limit of `StrfenceChunkError.required`.
  `strfence_markdown_chunker_next` writes one rendered chunk to `dst`, for which
  `max_bytes` bytes are always enough. If `dst` is too short, it returns
  `STRFENCE_STATUS_BUFFER_TOO_SMALL` with `out_chunk` filled, and a call with
  `rendered_len` bytes then writes the same chunk.
- **Status and version diagnostics:** `strfence_status_name` takes a plain
  `uint32_t` and returns `"UNKNOWN"` for codes outside `StrfenceStatus`
  instead of undefined behaviour, and `STRFENCE_VERSION_MAJOR`/`_MINOR`/`_PATCH`
  and `STRFENCE_VERSION_STRING` let a consumer compare its header with
  `strfence_version()`. The twelve status codes share one vocabulary with
  the Rust core and the Python binding: the
  [status and exception vocabulary](../../docs/architecture.md#status-and-exception-vocabulary)
  table in the architecture guide maps every `StrfenceStatus` value to its
  `strfence_status_name` string, its origin (core-derived or C boundary only)
  and the Python exception, and states which values a core result can never
  produce.
- **Shared test vectors:** `tests/support/strfence-vectors.tsv` (in the
  repository root) is derived from the Rust core and consumed by
  `bindings/c/tests/vectors_ffi.rs`, which drives every record through this
  crate and compares status, error payloads, result-struct fields and written
  bytes against the parsed file; every op with a `*_trusted` twin runs through
  both entry points.
- **Opaque heap handle lifecycles:**
  - `strfence_utf8_validator_new` / `strfence_utf8_validator_free`
  - `strfence_stream_clamper_new` / `strfence_stream_clamper_new_with_status`
    (reports why a NULL return happened) /
    `strfence_stream_clamper_new_with_suffix` (also borrows a truncation suffix
    until `finish`) / `strfence_stream_clamper_free`
  - `strfence_stream_chunker_new` / `strfence_stream_chunker_free`
  Calling `*_free(NULL)` is a safe no-op. `finish` finalizes stream state
  without freeing the handle; callers must still call `*_free` once.

## Verification

```sh
cargo +1.85.0 test --offline --manifest-path bindings/c/Cargo.toml
cargo +stable test --offline --manifest-path bindings/c/Cargo.toml
cargo +stable clippy --offline --manifest-path bindings/c/Cargo.toml --all-targets -- -D warnings
cargo +stable fmt --manifest-path bindings/c/Cargo.toml --check
python3 -EB dev/c_smoke.py --toolchain stable
python3 -EB dev/privacy.py --worktree
```

CI runs the Rust FFI tests (including the shared-vector consumer
`bindings/c/tests/vectors_ffi.rs`, also under Miri and AddressSanitizer), the
C smoke test through the driver (C11 plus the C99/C17/C++17/C++20 matrix on
Linux and macOS, C11/C17/C++17/C++20 on Windows), and the install plus consumer
verification (CMake on every OS, `pkg-config` required on Linux). Apart from the
Miri and AddressSanitizer runs (Linux, pinned nightly), all of that runs on Linux
with Rust 1.85.0 and stable, and on macOS and Windows with stable.

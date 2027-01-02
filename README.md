# Strfence

**Safe, zero-allocation UTF-8 and UTF-16 text budgets for Rust — truncate to
a byte, line, or word preview, split into lossless chunks, cut Markdown
without breaking its code blocks, or format directly via `core::fmt::Write`
across strings, raw bytes, live streams, JSON, CSV, URL, XML/HTML, and C FFI —
with standalone C99/C11 (`strfence-ffi`) and Python (`strfence-py`) bindings in
the repository checkout.**

Logs, database columns, wire frames, LSP/JS/Win32 UTF-16 limits, C buffers,
and API payloads enforce hard size limits. Naive byte slicing panics on
multi-byte UTF-8, escaping silently blows past wire caps, live network or
pipe reads split characters across arbitrary chunk boundaries, and `format!`
allocates on the heap just to truncate. Strfence solves the full surface in
one dependency-free, `#![no_std]`, `#![forbid(unsafe_code)]` crate. It is open
source under the [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE) license,
whichever you prefer.

Suppose a field accepts four bytes. The string `café!` takes six: the first
three ASCII bytes leave only one byte for the two-byte `é`.

```rust
use strfence::{chunk_str, truncate_str};

let preview = truncate_str("café!", 4);
assert_eq!(preview.text(), "caf");
assert_eq!(preview.dropped_bytes(), 3);

let parts = chunk_str("café!", 4).unwrap();
assert!(parts.eq(["caf", "é!"]));
```

**Truncate** when a bounded preview is enough, such as a log entry, telemetry
attribute, or database field. **Chunk** when a receiver accepts multiple
messages and needs every byte — joining the chunks in order reproduces the
original text verbatim.

## Why Strfence?

Rust 1.91 stabilized `str::floor_char_boundary`, which locates a scalar
boundary inside an already-validated `&str`. Production boundaries usually
demand much more:

- **Live, fragmented byte streams:** `stream::StreamChunker`,
  `stream::StreamClamper`, and `stream::Utf8StreamValidator` process arbitrary
  read sizes inside a caller-supplied stack buffer with `O(buffer)` memory,
  explicit `flush()`, `u64` error offsets, fail-closed latching, and one-time
  `recover()` of valid undelivered text after malformed input; behind
  `features = ["std"]`, `stream::ChunkWriter` wraps `StreamChunker` as a
  fail-closed `std::io::Write` sink for `io::copy` and `write!`.
- **Lossless framing with upfront rejection:** `chunk_str` and `chunk_utf8`
  reject zero limits and oversized scalars (`CharacterTooWide`) before
  emitting the first chunk, so downstream receivers never see a half-sent
  message fail mid-stream.
- **Safe SIMD raw-byte validation:** `truncate_utf8` validates the entire
  `&[u8]` slice (matching `core::str::from_utf8` exact error offsets even past
  the cap) with a safe, auto-vectorized tail validator and zero heap
  allocations.
- **Line- and word-boundary previews:** `preview` clamps to whole LF/CRLF
  lines (without ever leaving an orphan bare `\r`), enforces combined line- and
  byte-count limits (`clamp_str_max_lines`, `clamp_utf8_max_lines`, and their
  `*_for_suffix` forms), and breaks
  on Unicode whitespace word boundaries (`clamp_str_words`, `clamp_utf8_words`)
  with clean scalar fallback, optional suffix reservation, and full-slice SIMD
  UTF-8 validation.
- **Markdown with intact code blocks:** `markdown::chunk_str_markdown` splits a
  document into messages, such as a long LLM answer for a chat app. It breaks
  between blocks or lines where it can. A code block that has to be split is
  closed in one message and reopened in the next, inside the same list item or
  quote, and the added lines count toward the limit. `clamp_str_markdown` makes
  a single preview the same way.
- **Budgets where escaping, quoting, UTF-16 units, or NUL bytes break raw
  clamping:** `json` enforces RFC 8259 JSON-escaped byte caps (where `\0`
  expands 6x to `\u0000` and `"` expands 2x) in one `O(max_escaped_bytes)`
  pass; `csv` enforces RFC 4180 CSV field byte caps (tracking surrounding
  `"..."` quoting transitions and doubled `""` quotes) without leaving unclosed
  or unpaired quotes; `url` enforces RFC 3986 percent-encoded byte caps
  (leaving `A-Za-z0-9-._~` verbatim and encoding all other bytes as uppercase
  `%XX`, expanding 2/3/4-byte UTF-8 scalars to 6/9/12 bytes without splitting);
  `xml` enforces XML 1.0 and HTML4/HTML5 5-entity escaped byte caps (`&amp;`,
  `&lt;`, `&gt;`, `&quot;`, `&#39;`) without half-emitting entities; `utf16`
  measures and clamps to UTF-16 code-unit limits (LSP, JavaScript, JVM, Win32,
  SQL) without splitting UTF-8 scalars or UTF-16 surrogate pairs; `cstr` writes
  NUL-fenced or `\0`-to-U+FFFD sanitized C-FFI buffers; suffix helpers
  (`clamp_str_for_suffix`, `clamp_str_chars_for_suffix`,
  `preview::clamp_str_lines_for_suffix`,
  `preview::clamp_str_max_lines_for_suffix`, `preview::clamp_str_words_for_suffix`,
  `utf16::clamp_str_utf16_for_suffix`, `json::clamp_str_json_escaped_for_suffix`,
  `csv::clamp_str_csv_field_for_suffix`, `url::clamp_str_percent_encoded_for_suffix`,
  `xml::clamp_str_xml_escaped_for_suffix`, `cstr::clamp_str_until_nul_for_suffix`,
  `cstr::clamp_str_nul_sanitized_for_suffix`) reserve marker room only when
  truncation actually occurs (and, for `cstr`, only when the byte cap rather than
  an interior `\0` ended the prefix).
- **Zero-allocation bounded and streaming encoded `core::fmt::Write`:**
  `writer::BoundedWriter` formats raw UTF-8 via `write!` / `writeln!` /
  `format_args!` directly into a caller-owned `&mut [u8]` on Unicode scalar
  boundaries with optional truncation-suffix reservation (`with_suffix`), while
  `stream_encode` formats directly into `&mut [u8]` **already encoded** for
  JSON (`BoundedJsonWriter`), URL percent-encoding (`BoundedUrlWriter`),
  XML/HTML (`BoundedXmlWriter`), or NUL-terminated C-FFI (`BoundedCStrWriter`
  with `until_nul` and `nul_sanitized` policies) without ever splitting a
  Unicode scalar, escape sequence, entity, or trailing `\0`. Every one of them,
  and `stream::StreamClamper`, has a `with_suffix` constructor
  (`until_nul_with_suffix` and `nul_sanitized_with_suffix` for C strings) that
  marks truncated output with a suffix such as `"..."`. Output that fits the
  whole buffer is never shortened to make room for it.
- **Display hygiene and metadata-only `Debug`:** `hygiene` inspects untrusted
  text for Trojan Source bidirectional controls (`CVE-2021-42574`), terminal
  escapes, `U+2028`/`U+2029` separators, and bare-`\r` overwrite spoofing.
  Strfence's `Debug` implementations emit lengths and state metadata instead
  of dumping payload text into logs.
- **Embedded and strict supply-chain ready:** Zero third-party dependencies,
  `#![no_std]`, `#![forbid(unsafe_code)]`, Rust 1.85+ (edition 2024), verified
  on bare-metal `riscv64gc-unknown-none-elf` and `wasm32-unknown-unknown`, and
  enforced by a custom `GlobalAlloc` zero-allocation test suite.

## Choose an API

### Core truncation and lossless chunking

| Input | Keep one prefix | Keep everything |
| --- | --- | --- |
| Valid text, `&str` | `truncate_str` | `chunk_str` |
| Raw bytes, `&[u8]` | `truncate_utf8` | `chunk_utf8` |
| Bytes arriving over time | `stream::StreamClamper` | `stream::StreamChunker` |

Complete inputs return borrowed text. Each chunk is the longest nonempty
slice that fits. Boundaries preserve Unicode scalar values; a word, an emoji
sequence, or a letter with combining marks can span chunks.

### Previews, wire budgets, UTF-16, streaming formatting, FFI, hygiene, and `std` adapters

| Need | API |
| --- | --- |
| Reserve `"..."` room only on truncation | `clamp_str_for_suffix`, `clamp_utf8_for_suffix` |
| Bound Unicode scalar count (`char`s) | `clamp_str_chars`, `clamp_utf8_chars`, and their `*_for_suffix` forms |
| Line- & word-boundary previews (LF/CRLF, Unicode ws) | `preview::clamp_str_lines`, `preview::clamp_str_max_lines`, `preview::clamp_str_words`, and their `*_for_suffix` forms |
| Markdown previews and messages with intact code blocks | `markdown::clamp_str_markdown`, `markdown::chunk_str_markdown`, and their `clamp_utf8_*`, `chunk_utf8_*` and `clamp_*_for_suffix` forms |
| UTF-16 code-unit limits (LSP, JS, JVM, Win32, SQL) | `utf16::utf16_len`, `utf16::clamp_str_utf16`, `utf16::clamp_utf8_utf16_for_suffix` |
| Bounded `core::fmt::Write` into a stack buffer | `writer::BoundedWriter::new`, `writer::BoundedWriter::with_suffix` |
| Streaming encoded `core::fmt::Write` (JSON/URL/XML/C-FFI) | `stream_encode::BoundedJsonWriter`, `BoundedUrlWriter`, `BoundedXmlWriter`, `BoundedCStrWriter` (`with_suffix`, or `until_nul_with_suffix` / `nul_sanitized_with_suffix`, for a `"..."` marker) |
| First bytes of a live stream, with a `"..."` marker when cut | `stream::StreamClamper::with_suffix` |
| RFC 8259 JSON-escaped byte cap | `json::clamp_str_json_escaped`, `json::write_json_escaped_into` |
| RFC 4180 CSV field byte cap & quoting | `csv::clamp_str_csv_field`, `csv::write_csv_field_into` |
| RFC 3986 percent-encoded byte cap | `url::clamp_str_percent_encoded`, `url::write_percent_encoded_into` |
| XML/HTML-escaped byte cap | `xml::clamp_str_xml_escaped`, `xml::write_xml_escaped_into` |
| C-FFI fixed buffer (`\0`-fenced or `\0` -> `U+FFFD`) | `cstr::write_cstr_prefix`, `cstr::write_cstr_prefix_for_suffix`, `cstr::clamp_str_until_nul_plan` (reports `stopped_at_nul`), `cstr::write_nul_sanitized` |
| Detect bidi, ANSI escape, or bare-`\r` spoofing | `hygiene::contains_bidi_control`, `hygiene::contains_unsafe_display_control`, `hygiene::contains_bare_cr` |
| `std::io::Write` / `Read` adapters (`features = ["std"]`) | `stream::ChunkWriter`, `stream::clamp_reader`, `stream::read_utf8_stream` |

The `clamp_*` names also exist as `truncate_*` at the crate root, including the
suffix and `char`-count forms (`truncate_str_for_suffix`,
`truncate_utf8_chars`). Every write and streaming result has `raw_prefix_len()`,
the number of input bytes it kept. Where `retained_raw_bytes()` or
`retained_prefix_bytes()` also exists, it returns the same number.

```rust
use core::fmt::Write as _;
use strfence::{
    clamp_str_for_suffix, cstr, csv, hygiene, json, preview,
    stream_encode::BoundedJsonWriter, url, utf16, writer::BoundedWriter, xml,
};

// Reserve 3 bytes for "..." only when the input actually exceeds 7 bytes.
let cut = clamp_str_for_suffix("café world", 7, 3);
assert_eq!(cut.text(), "caf");
assert!(cut.was_truncated());

// Line- and word-boundary previews avoid mid-line cuts and orphan bare '\r'.
let line_cut = preview::clamp_str_lines("alpha\r\nbeta\r\ngamma", 6);
assert_eq!(line_cut.text(), "alpha");
let word_cut = preview::clamp_str_words("café latte espresso", 10);
assert_eq!(word_cut.text(), "café");

// UTF-16 code-unit budget: "🦀" needs 2 units (a surrogate pair), so a 2-unit cap keeps "a".
let lsp = utf16::clamp_str_utf16("a🦀b", 2);
assert_eq!(lsp.text(), "a");
assert_eq!(lsp.utf16_len(), 1);

// Format directly into a stack buffer with optional suffix, zero heap allocations.
let mut stack_buf = [0_u8; 7];
let mut w = BoundedWriter::with_suffix(&mut stack_buf, "...");
write!(w, "café {}", "world").unwrap();
let formatted = w.finish();
assert_eq!(formatted.text(), "caf...");
assert_eq!(formatted.dropped_bytes(), 8);

// Or format directly into a stack buffer already JSON/URL/XML/C-FFI encoded.
let mut json_buf = [0_u8; 16];
let mut jw = BoundedJsonWriter::new(&mut json_buf);
write!(jw, "msg=\"café\"\n").unwrap();
assert_eq!(jw.finish().text(), "msg=\\\"café\\\"\\n");

// JSON escaping expands '\0' to "\u0000" (6 bytes), so only "a" fits in 6 bytes.
let escaped = json::clamp_str_json_escaped("a\0b", 6);
assert_eq!(escaped.text(), "a");
assert_eq!(escaped.escaped_len(), 1);

// RFC 4180 CSV quoting: adding ',' would need `"a,"` (4 bytes > 3), so keep "a" unquoted.
let csv_cut = csv::clamp_str_csv_field("a,b", 3);
assert_eq!(csv_cut.text(), "a");
assert!(!csv_cut.needs_quoting());

// RFC 3986 percent-encoding expands 'é' to "%C3%A9" (6 bytes), so a 6-byte cap keeps "a".
let url_cut = url::clamp_str_percent_encoded("aé", 6);
assert_eq!(url_cut.text(), "a");
assert_eq!(url_cut.encoded_len(), 1);

// XML/HTML escaping expands '&' to "&amp;" (5 bytes), never half-emitting an entity.
let xml_cut = xml::clamp_str_xml_escaped("a&b", 5);
assert_eq!(xml_cut.text(), "a");
assert_eq!(xml_cut.escaped_len(), 1);

// Five-byte C buffer leaves 4 bytes for UTF-8 payload plus the trailing '\0'.
let mut cbuf = [0_u8; 5];
let written = cstr::write_cstr_prefix(&mut cbuf, "café");
assert_eq!(&cbuf[..=written.written_bytes()], b"caf\0");

// The same buffer with a "..." marker: the payload cap backs off to "c" so the
// marker fits, and the counts separate input ("c") from marker.
let mut cbuf = [0_u8; 5];
let written = cstr::write_cstr_prefix_for_suffix(&mut cbuf, "café", "...");
assert_eq!(&cbuf[..=written.written_bytes()], b"c...\0");
assert_eq!(written.retained_prefix_bytes(), 1);
assert!(written.suffix_applied());
// A prefix that an interior '\0' stopped is the whole C string and never gains one.
let plan = cstr::clamp_str_until_nul_plan("ab\0c", 16);
assert!(plan.stopped_at_nul());

// Core operations preserve control bytes verbatim; opt into hygiene before display.
assert!(hygiene::contains_bidi_control("ok\u{202e}spoof"));
assert!(hygiene::contains_bare_cr("trusted\rfake"));
```

For a prompt or API request, apply the byte limit to the text you send.
Allow separately for headers, framing, and escaping. A UTF-8 byte count
doesn't predict a model's token count, cost, or response time.

## Limits and errors

- Truncation at zero returns an empty prefix for valid input. The result
  reports the original length and dropped bytes. Existing `clamp_str` and
  `clamp_utf8` calls keep working as aliases.
- A zero chunk limit always fails, even for empty input. A positive limit
  on empty input produces no chunks.
- For complete input, an oversized character fails before the first chunk.
  With `"Go🦀!"` and a three-byte limit, the crab at byte offset 2 needs four.
- Markdown chunks fail upfront too. `MarkdownChunkError::LimitTooSmall` reports
  the place and the smallest limit that works there. A chunk has to hold both
  fence lines of a code block, with the list and quote markers in front of them,
  and some of its text.
- With a valid limit, both byte-slice functions validate the entire input,
  including bytes beyond a truncation point. Bound the input separately to
  limit validation work.

```rust
use strfence::{ChunkError, chunk_str, truncate_utf8};

let error = truncate_utf8(b"valid\xff", 2).unwrap_err();
assert_eq!(error.valid_up_to(), 5);
assert_eq!(
    chunk_str("Go🦀!", 3).unwrap_err(),
    ChunkError::CharacterTooWide { offset: 2, required: 4, limit: 3 },
);
```

## Split Markdown into messages

`chunk_str_markdown` splits a document into pieces that keep code as code and text
as text. Here the limit falls inside a code block:

```rust
use strfence::markdown::chunk_str_markdown;

let answer = "Run the checks:\n\n```sh\ncargo fmt --check\ncargo test\n```\n\nThen push.\n";
let messages: Vec<String> = chunk_str_markdown(answer, 48)
    .unwrap()
    .map(|chunk| chunk.to_string())
    .collect();
assert_eq!(
    messages,
    [
        "Run the checks:\n\n```sh\ncargo fmt --check\n```",
        "```sh\ncargo test\n```\n\nThen push.\n",
    ],
);
```

Only this example's collector allocates; `MarkdownChunk::write_into` renders a
message into your own buffer. Joining the `body()` of every chunk gives the
original text back. The limit counts UTF-8 bytes. Text never has more characters
or UTF-16 units than bytes, so a byte limit also keeps a message under a limit
that counts those.

`clamp_str_markdown` keeps one preview instead. To add `"..."`, reserve room with
`clamp_str_markdown_for_suffix` and start the suffix with a line break: a closing
fence has to be alone on its line.

`markdown_segments` separates prose from code instead. To support another
language, add a row to your own table:

```rust
use strfence::markdown::{MarkdownSegment, markdown_segments};

const LANGUAGES: &[(&str, &str)] = &[("py", "Python"), ("rs", "Rust"), ("rust", "Rust")];

for segment in markdown_segments("Run:\n\n> ```py\n> print(1)\n> ```\n") {
    if let MarkdownSegment::Code(block) = segment {
        assert_eq!(block.language(LANGUAGES), Some("Python"));
        assert_eq!(block.to_string(), "print(1)\n");
    }
}
```

The scanner follows the CommonMark rules for blocks. A chunk that starts inside
a list item repeats the list marker when its text would otherwise read as
something else, such as code.

Some things still change when a split falls inside them:

- The rest of a table has no header, so it shows as plain text.
- Text from a list item can show outside the list or at a higher level.
- A reference link such as `[guide]` shows as plain text if its address is in
  another chunk.
- Emphasis, links and inline code are not repaired when a long paragraph has to be
  cut, and neither is an HTML block longer than a chunk.

The function's documentation has the details.

## Chunk a live stream

Supply a buffer of at least four bytes so any UTF-8 character can fit.
A callback receives a borrowed chunk when it fills or the next complete
character would overflow it. Reads can split a character anywhere.

```rust
use strfence::stream::StreamChunker;

let mut buffer = [0; 4];
let mut stream = StreamChunker::new(&mut buffer).unwrap();
let mut output = Vec::new();
let mut save = |part: &str| output.push(part.to_owned());

stream.push(b"caf\xc3", &mut save).unwrap();
stream.push(b"\xa9!", &mut save).unwrap();
stream.finish(save).unwrap();
assert_eq!(output, ["caf", "é!"]);
```

Only this example's collector allocates. Process each callback directly
to keep memory bounded by the buffer and fixed bookkeeping. Call
`flush(callback)` for early delivery of complete text. Any partial character
waits for the next read. Call `finish(callback)` at end of input. With
`features = ["std"]`, `stream::ChunkWriter` exposes `StreamChunker` as a
`std::io::Write` sink for `io::copy` and `write!`, stopping immediately and
latching errors if the downstream callback fails.

Malformed UTF-8 stops the stream immediately. An incomplete final character
fails at `finish`. The error reports an absolute byte offset. Previously
delivered chunks stay valid and `recover()` returns any remaining valid text
once. Replaying a failed read can duplicate chunks already delivered.

## Try it locally

Everything builds and verifies offline from a checkout:

```sh
# Preview a truncated UTF-8 diagnostic with the packaged CLI example
printf 'café!' | cargo run --quiet --offline --example diagnostic_preview -- --max-bytes 4

# Measure truncation, chunking, live streaming, and zero-allocation enforcement
cargo run --release --offline --example chunk_bench

# Browse full rustdoc API guides locally
cargo doc --offline --no-deps --all-features --open
```

In a full checkout, run `dev/run_showcase.py` (Python 3.11+) to execute the
four-stage deterministic offline showcase described in `docs/showcase.md`.

## C and Python bindings

The packaged Rust crate (`Cargo.toml`) ships the dependency-free `#![no_std]`
and `#![forbid(unsafe_code)]` core. Standalone wrapper crates in a repository
checkout expose the same surface to C/C++ and Python without changing the
core crate's zero-dependency guarantees (`publish = false` for both wrappers):

- **C99/C11 FFI (`bindings/c/`, crate `strfence-ffi`):** Zero-dependency
  wrapper exposing `bindings/c/include/strfence.h` (`#ifdef __cplusplus`
  guarded) as `staticlib`, `cdylib`, and `rlib`. Covers UTF-8 truncation,
  suffix reservation, scalar-count clamping (`strfence_clamp_chars*`),
  `strfence_floor_char_boundary`, stack-allocated `StrfenceChunkCursor`
  iteration, opaque streaming handles (`StrfenceUtf8Validator`,
  `StrfenceStreamClamper`, `StrfenceStreamChunker`), incremental encoded
  writers (`StrfenceJsonWriter`, `StrfenceUrlWriter`, `StrfenceXmlWriter`,
  `StrfenceCStrWriter`, `StrfenceBoundedWriter`), `*_with_suffix` constructors
  that mark truncated output with `"..."`, Markdown previews and the in-place
  `StrfenceMarkdownChunker`, `preview`, `utf16`, `json`,
  `csv`, `url`, `xml`, `cstr`, and `hygiene` (whole-string scans plus the
  per-scalar `strfence_hygiene_is_bidi_control`,
  `strfence_hygiene_is_unsafe_display_control`, and
  `strfence_hygiene_is_line_separator_control` predicates and the
  `strfence_hygiene_bidi_controls`/`_line_separator_controls` tables, the
  same per-scalar surface the Python binding exposes). Every streaming handle
  and writer can be built directly in caller-provided storage with the
  `strfence_*_init` functions and `STRFENCE_*_STORAGE` macros, so C callers
  never need the heap-allocating `*_new`/`*_free` pairs. The wrapper library
  itself links Rust's `std`, so it needs a hosted target. Enforces strict non-null pointer and `PTRDIFF_MAX` length checks,
  rejects overlapping buffers (including input that overlaps a buffer a stream
  handle or writer still borrows), catches Rust panics at the `extern "C"`
  boundary (`STRFENCE_STATUS_INTERNAL_ERROR`), and keeps all status/error
  outputs free of payload bytes. Every `(input, input_len)` function
  validates the whole buffer as strict UTF-8 first at `O(input_len)` cost
  (`strfence_chunk_utf8_init` and `strfence_markdown_chunker_init` reject a zero
  limit before that); a runtime that already guarantees UTF-8 opts out through the byte-level
  `*_trusted` variants (`strfence_truncate_utf8_trusted`,
  `strfence_clamp_utf8_for_suffix_trusted`,
  `strfence_floor_char_boundary_trusted`, `strfence_clamp_chars_trusted`,
  `strfence_clamp_chars_for_suffix_trusted`, and
  `strfence_cstr_clamp_until_nul_trusted`), which never validate, never
  return `STRFENCE_STATUS_INVALID_UTF8`, and stay in bounds on arbitrary
  bytes. `strfence_status_name` takes a plain
  `uint32_t` and returns `"UNKNOWN"` for codes outside `StrfenceStatus`
  instead of undefined behaviour, and `STRFENCE_VERSION_MAJOR`/`_MINOR`/`_PATCH`
  and `STRFENCE_VERSION_STRING` let a consumer compare its header with
  `strfence_version()`. Build and test offline from the checkout
  root with `cargo test --offline --manifest-path bindings/c/Cargo.toml`, run
  the C smoke test on Linux, macOS, and Windows with
  `python3 -EB dev/c_smoke.py`, and install the header and static library
  with pkg-config and CMake package metadata through
  `python3 -EB dev/install_c_bindings.py --prefix <dir> --verify` (see
  `bindings/c/README.md`).
- **Python (`bindings/python/`, crate `strfence-py`):** PyO3 (`0.29.3`,
  locked `Cargo.lock`) extension (`strfence._strfence`, built with `maturin`
  or `pip wheel` against `strfence = { path = "../.." }`, targeting CPython
  3.9–3.14 including free-threaded 3.14t) with PEP 561 typing metadata
  (`py.typed` and a stub file for each module) and license files inside every
  wheel.
  Accepts `str` (PEP 393 fast paths) and 1D C-contiguous byte buffers
  (`bytes`, `bytearray`, `memoryview`, `array.array('B')`), reads immutable
  input in place and copies mutable input before validating it, releases the GIL
  (`py.detach`) during native work, returns zero-copy `.slice(buf)`
  `memoryview` slices and metadata-only `__repr__` values, rejects lone
  UTF-16 surrogates and invalid UTF-8 fail-closed (`StrfenceUtf8Error`)
  without leaking payload bytes, and exposes pull-based streaming
  (`Utf8StreamValidator`, `StreamClamper`, `StreamChunker`) whose chunking
  APIs return `str` or `bytes` per call (`output="str" | "bytes"`) and lend a
  caller-supplied `bytearray` as scratch space (`buffer=`) instead of
  allocating,
  `floor_char_boundary` and `truncate_chars*`, incremental writers with an
  optional truncation suffix (`strfence.json.JsonWriter`,
  `strfence.url.UrlWriter`, `strfence.xml.XmlWriter`,
  `strfence.cstr.CStrWriter`, and `strfence.writer.BoundedWriter`), `io` adapters
  (`strfence.io.clamp_reader`, `read_utf8_stream`, and the file-object
  `ChunkWriter`), and submodules `markdown`, `preview`, `utf16`, `json`, `csv`,
  `url`, `xml`, `cstr`, and `hygiene` with single-character predicates (see
  `bindings/python/README.md`). CI builds real wheels from the checkout for
  every supported interpreter and, on one Linux 3.14 entry, from a
  standalone sdist; it installs the wheels and runs the test suite against
  the installed package.
- **One expected-output corpus for all three surfaces:**
  `tests/support/strfence-vectors.tsv` is generated from the public Rust
  core and checked against an independent oracle (`tests/vectors.rs` fails when
  it goes stale), and both bindings are verified against it:
  `bindings/c/tests/vectors_ffi.rs` drives every record
  through the C ABI and `bindings/python/tests/test_vectors.py` through the
  Python package, each comparing against the parsed file under the
  [status and exception vocabulary](docs/architecture.md#status-and-exception-vocabulary).

## Install from Git or a local checkout

Strfence requires Rust 1.85 or later. It is not on crates.io or PyPI yet, so
install it from Git. This README describes the `main` branch:

```toml
[dependencies]
strfence = { git = "https://github.com/Curtynap/Strfence", branch = "main" }
```

Cargo records the exact commit in `Cargo.lock`, so the version you build only
changes when you run `cargo update`.

The latest tagged release is `V0.0.00402` (Cargo `0.0.402`). To stay on it, pin
the tag instead of the branch:

```toml
[dependencies]
strfence = { git = "https://github.com/Curtynap/Strfence", tag = "V0.0.00402" }
```

Anything listed under "Unreleased" in the [changelog](CHANGELOG.md) is newer
than that tag and needs `main`. The older `v0.1.0` tag is historical and sorts
ahead of every `V0.0` release.

To test unreleased changes locally, clone the repository into a directory
named `Strfence` beside your project:

```toml
[dependencies]
strfence = { path = "../Strfence" }
```

## Documentation

- [Compiler diagnostic workflow](docs/diagnostics.md) — end-to-end bounded
  preview CLI (`examples/diagnostic_preview.rs`), binary `--batch` framing,
  and Cargo capture helpers.
- [Architecture and verification](docs/architecture.md) — safe SIMD UTF-8
  validation, streaming state machines, system boundaries, and CI invariants.
- [Changelog](CHANGELOG.md) — release history and unreleased changes.
- In a repository checkout, see `docs/pitch.md` for the project pitch and
  roadmap, `CONTRIBUTING.md` for contributor onboarding and test matrices,
  `docs/AI_CONTRIBUTIONS.md` for the AI contribution policy,
  `bindings/c/README.md` and `bindings/python/README.md` for C/Python wrapper
  usage, `docs/showcase.md` for the offline showcase, and `docs/launch.md` for
  the release checklist.

## Project status and contributing

Strfence is an open source project in early development, and contributions are
welcome. The API can still change between releases. Publishing to crates.io and
PyPI is still to come (`docs/launch.md`). The core library is compact (under
13,000 lines across fourteen `no_std` modules), thoroughly tested (including a deterministic
cross-module property and adversarial invariant suite in
`tests/property_invariants.rs`), and already verified across Linux, macOS,
Windows, Rust 1.85, latest stable Rust, bare-metal RISC-V, and WebAssembly
(`wasm32-unknown-unknown`).

Start with `CONTRIBUTING.md`. Pull requests go to the `develop` branch. Changes
made with AI tools are welcome when they are disclosed
(`docs/AI_CONTRIBUTIONS.md`). These tracks are self-contained, with more detail
in `docs/pitch.md`:

- **Additional encoding and wire budgets:** Shell, YAML, or SQL quoting
  planners matching the single-pass `json`, `csv`, `url`, `xml`, and `utf16`
  designs.
- **Ecosystem integrations:** Lightweight integrations and companion examples for
  logging (`tracing`), editor/LSP diagnostic previews, and CI step summaries.
- **Safe SIMD and cross-arch tuning:** Benchmarking and improving safe
  auto-vectorized validation and streaming across x86_64, ARM64, WASM, and
  RISC-V without introducing `unsafe`.
- **Fuzzing and formal verification:** `cargo-fuzz` / libFuzzer targets and
  Miri/Kani verification harnesses complementing the deterministic
  `tests/property_invariants.rs` suite.
- **Release polish:** API ergonomics review, documentation, and closing the
  release checklist in `docs/launch.md`.

### Security and sensitive text

Keep the details of security and conduct reports out of issues and pull
requests. `SECURITY.md` explains how to report a vulnerability privately, and
`CODE_OF_CONDUCT.md` explains how to report someone's behavior.

Treat application text as sensitive. `V0.0.002` and newer omit payloads,
suffixes, and unused buffer bytes from the library's `Debug` formatting
(`V0.0.001` predates this change). Avoid logging data-bearing values,
including explicit text and `Display` output.

## License

Strfence is open source software, licensed under either of these at your option:

- [MIT License](LICENSE-MIT)
- [Apache License, Version 2.0](LICENSE-APACHE)

Unless you say otherwise, any contribution you submit for inclusion in Strfence
is licensed under both, without additional terms or conditions.

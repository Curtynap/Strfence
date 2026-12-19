# Strfence

**Truncate UTF-8 text to a byte limit or split it into lossless chunks.**
Strfence is a dependency-free Rust crate for strings, byte slices and live
streams. Its core uses safe Rust, works with `no_std` and never allocates.
Choose either the [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE) license.

Suppose a field accepts four bytes. The string `café!` takes six. The first
three letters use three bytes, leaving only one for the two-byte `é`.

```rust
use strfence::{chunk_str, truncate_str};

let preview = truncate_str("café!", 4);
assert_eq!(preview.text(), "caf");
assert_eq!(preview.dropped_bytes(), 3);

let parts = chunk_str("café!", 4).unwrap();
assert!(parts.eq(["caf", "é!"]));
```

**Truncate** when a preview is enough, such as a log entry or a database
field. **Chunk** when a receiver accepts multiple messages and needs every
byte. Joining the chunks in order reproduces the original text exactly.

## Choose an API

| Input | Keep one prefix | Keep everything |
| --- | --- | --- |
| Valid text, `&str` | `truncate_str` | `chunk_str` |
| Raw bytes, `&[u8]` | `truncate_utf8` | `chunk_utf8` |
| Bytes arriving over time | `stream::StreamClamper` | `stream::StreamChunker` |

Complete inputs return borrowed text. Each chunk is the longest nonempty
slice that fits. Boundaries preserve Unicode scalar values. A word, an emoji
sequence or a letter with combining marks can span chunks.

For a prompt or API request, apply the byte limit to the text you send.
Allow separately for headers, framing and escaping. A UTF-8 byte count
doesn't predict a model's token count, cost or response time.

## Install from Git or a local checkout

Strfence requires Rust 1.85 or later. Registry publishing is disabled.
Use the exact tag below for the first official release (Cargo `0.0.1`).
The older `v0.1.0` tag is historical and sorts ahead of it. While the
repository is private, configure Git credentials for your account.

```toml
[dependencies]
strfence = { git = "https://github.com/Curtynap/Strfence", tag = "V0.0.001" }
```

To test the latest changes, including privacy fixes made after the release,
clone the current branch into a directory named `Strfence` beside your
project. Use this dependency in your application.

```toml
[dependencies]
strfence = { path = "../Strfence" }
```

## Limits and errors

- Truncation at zero returns an empty prefix for valid input. The result
  reports the original length and dropped bytes. Existing `clamp_str` and
  `clamp_utf8` calls keep working as aliases.
- A zero chunk limit always fails, even for empty input. A positive limit
  on empty input produces no chunks.
- For complete input, an oversized character fails before the first chunk.
  With `"Go🦀!"` and a three-byte limit, the crab at byte offset 2 needs four.
- With a valid limit, both byte-slice functions validate the entire input,
  including bytes beyond a truncation point. Bound the input separately to limit validation work.

```rust
use strfence::{chunk_str, truncate_utf8, ChunkError};

let error = truncate_utf8(b"valid\xff", 2).unwrap_err();
assert_eq!(error.valid_up_to(), 5);
assert_eq!(
    chunk_str("Go🦀!", 3).unwrap_err(),
    ChunkError::CharacterTooWide { offset: 2, required: 4, limit: 3 },
);
```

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
waits for the next read. Call `finish(callback)` at end of input.

Malformed UTF-8 stops the stream immediately. An incomplete final character
fails at `finish`. The error reports an absolute byte offset. Previously
delivered chunks stay valid and `recover()` returns any remaining valid text
once. Replaying a failed read can duplicate chunks already delivered.

## Other uses

- Reserve bytes for a suffix with `clamp_str_for_suffix`, or count Unicode
  scalar values with `clamp_str_chars`.
- Use `json` for escaped byte budgets, `cstr` for NUL-terminated buffers and
  `hygiene` to inspect display controls. The basic operations preserve controls.
- Enable `features = ["std"]` for allocating readers. `stream::clamp_reader`
  owns a bounded preview and `stream::read_utf8_stream` owns the full input
  up to a caller-supplied limit.

See the [compiler diagnostic example](docs/diagnostics.md) for a complete
preview workflow, [architecture](docs/architecture.md) for validation and
performance details, and the [changelog](CHANGELOG.md) for release notes.
Run `cargo doc --offline --no-deps --all-features --open` to read the API
guides locally.

## Project status and reporting

Strfence remains private during launch preparation. For security concerns,
collaborators should reach the repository owner through their established
private channel. Keep reports out of issues and pull requests. Outside
conduct reporting is pending a confidential contact.

Treat application text as sensitive. Current development builds omit payloads
from the library’s debug formatting. The first release predates this change.
Avoid logging data-bearing values, including explicit text and display output.

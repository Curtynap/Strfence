# Strfence Python Bindings

Strict, zero-copy-friendly Python bindings over the Rust [`strfence`](../../README.md) library via PyO3.

## Highlights

- **Dual API (`str` + Buffer Protocol):** Every clamping, inspection, chunking, and encoding entrypoint accepts `str` (using PEP 393 ASCII / cached UTF-8 fast paths) and 1D C-contiguous byte buffers (`bytes`, `bytearray`, `memoryview`, `array.array('B')`) without copying the full payload. Non-contiguous, strided, multi-dimensional, or non-byte buffers are rejected cleanly with `BufferError`.
- **GIL release:** Native UTF-8 validation, single-pass budget clamping, streaming pushes, and buffer writes release the GIL (`py.detach`).
- **Fail-closed strict UTF-8 & privacy:**
  - Unpaired UTF-16 surrogates in `str` raise a payload-free `UnicodeEncodeError`.
  - Invalid UTF-8 in byte buffers raises `StrfenceUtf8Error` (a `ValueError` subclass) exposing `.valid_up_to: int` and `.error_len: int | None` without leaking input bytes in exception messages.
  - All result, iterator, and stream `__repr__()` implementations emit metadata only.
- **PEP 561 typing:** Ships `py.typed` and `__init__.pyi` type stubs for static type checkers.
- **Zero-copy byte slicing:** Result objects expose `.end` (UTF-8 byte boundary offset), `.text`, `.original_len`, `.was_truncated`, `.dropped_bytes`, and `.slice(buf)` returning a zero-copy `memoryview`.
- **Pull-based streaming:** `Utf8StreamValidator`, `StreamClamper`, and `StreamChunker` (`push(data) -> list[str]`, `flush() -> list[str]`, `finish() -> list[str]`, `recover()`, `total_bytes`) avoid per-chunk Python callback GIL roundtrips.

## Modules

- Top-level: `truncate`, `truncate_for_suffix`, `chunk`, `Utf8StreamValidator`, `StreamClamper`, `StreamChunker`
- `strfence.preview`: `clamp_lines`, `clamp_lines_for_suffix`, `clamp_max_lines`, `clamp_words`, `clamp_words_for_suffix`
- `strfence.utf16`: `utf16_len`, `clamp_utf16`, `clamp_utf16_for_suffix`
- `strfence.json`: `json_escaped_len`, `clamp_json`, `clamp_json_for_suffix`, `write_json_into`
- `strfence.csv`: `needs_csv_quoting`, `csv_field_len`, `clamp_csv`, `clamp_csv_for_suffix`, `write_csv_into`
- `strfence.url`: `percent_encoded_len`, `clamp_url`, `clamp_url_for_suffix`, `write_url_into`
- `strfence.xml`: `xml_escaped_len`, `clamp_xml`, `clamp_xml_for_suffix`, `write_xml_into`
- `strfence.cstr`: `clamp_until_nul`, `clamp_nul_sanitized`, `clamp_nul_sanitized_for_suffix`, `write_cstr_prefix`, `write_nul_sanitized`
- `strfence.hygiene`: `contains_bidi_control`, `first_bidi_control`, `contains_unsafe_display_control`, `first_unsafe_display_control`, `contains_line_separator_control`, `first_line_separator_control`, `contains_bare_cr`, `first_bare_cr`

## Building and Testing Locally

`bindings/python/Cargo.toml` depends on the core crate via `strfence = { path = "../.." }`, so building or installing with `maturin` or `pip install ./bindings/python` must run from a checkout with access to the repository root (not from an isolated copy of `bindings/python/`).

Build the release extension against `/usr/bin/python3` and run the `unittest` suite inside a temporary staging directory (keeping the checkout free of compiled binaries):

```sh
PYO3_PYTHON=/usr/bin/python3 cargo +stable build --release --offline --manifest-path bindings/python/Cargo.toml

ws=$(pwd)
ext_name=$(/usr/bin/python3 -c 'import sysconfig; print("_strfence" + sysconfig.get_config_var("EXT_SUFFIX"))')
stage=$(mktemp -d)
cp -R bindings/python/python/strfence "$stage/strfence"
cp bindings/python/target/release/lib_strfence.dylib "$stage/strfence/$ext_name"

(cd "$stage" && /usr/bin/python3 -EB -m unittest discover -s "$ws/bindings/python/tests" -v)
rm -rf "$stage"
```

Note that copying `bindings/python/python/strfence` stages `__init__.py`, `__init__.pyi`, and `py.typed`. On Linux, replace `lib_strfence.dylib` with `lib_strfence.so`. On Windows, copy `bindings/python/target/release/_strfence.dll` to `"$stage/strfence/_strfence$EXT_SUFFIX"` (using `sysconfig.get_config_var("EXT_SUFFIX")`).

Run the Rust checks:

```sh
cargo +stable test --offline --no-default-features --manifest-path bindings/python/Cargo.toml
cargo +stable clippy --offline --manifest-path bindings/python/Cargo.toml --all-targets -- -D warnings
cargo +stable fmt --manifest-path bindings/python/Cargo.toml --check
```

## Quick Example

```python
import strfence

res = strfence.truncate(b"caf\xc3\xa9!", 4)
assert res.text == "caf"
assert res.end == 3
assert res.was_truncated

buf = bytearray(16)
written = strfence.json.write_json_into(buf, 'a"b\n')
assert bytes(written.slice(buf)) == b'a\\"b\\n'
```

# Strfence C99/C11 FFI Bindings (`strfence-ffi`)

Standalone C/C++ FFI wrapper over [`strfence`](../../README.md), exposing
strict UTF-8 truncation, suffix-reserved clamping, lossless chunking,
incremental streaming validation/clamping/chunking, line/word previews,
UTF-16 code-unit budgets, RFC 8259 JSON / RFC 4180 CSV / RFC 3986 URL /
XML/HTML budgets, C-FFI NUL handling, and display hygiene inspection.

## Building

From the repository root:

```sh
cargo build --release --offline --manifest-path bindings/c/Cargo.toml
```

This builds `libstrfence_ffi.a` (`staticlib`), `libstrfence_ffi.dylib`/`.so`
(`cdylib`), and `libstrfence_ffi.rlib` under `bindings/c/target/release/`.

## Compiling and Running the C Smoke Test

On macOS / Linux (linking the static library):

```sh
cc -std=c11 -Wall -Wextra -Wpedantic -Werror \
  -I bindings/c/include \
  bindings/c/tests/c_smoke.c \
  bindings/c/target/release/libstrfence_ffi.a \
  -lpthread -ldl -lm \
  -o /tmp/strfence_c_smoke && /tmp/strfence_c_smoke
```

## Contracts & Safety

- **Header:** [`bindings/c/include/strfence.h`](include/strfence.h) (`#ifdef __cplusplus` guarded).
- **Strict non-null contract:** Required pointer parameters must be non-null
  even when the associated byte length is `0` (passing `NULL` returns
  `STRFENCE_STATUS_NULL_POINTER`). Parameters explicitly documented as
  `optional, may be NULL` (such as `out_error`) are zeroed on entry when non-null.
- **Length & overlap checks:** Byte lengths exceeding `PTRDIFF_MAX` or wrapping
  the address space return `STRFENCE_STATUS_LENGTH_OVERFLOW`. Overlapping
  non-empty `dst` and `input` buffers in `*_write_*` functions return
  `STRFENCE_STATUS_INVALID_ARGUMENT`.
- **Unwind & privacy safety:** All FFI entrypoints catch unexpected Rust panics
  at the `extern "C"` boundary (`STRFENCE_STATUS_INTERNAL_ERROR`) and never
  include input payload bytes in diagnostics or status strings.
- **Opaque handle lifecycles:**
  - `strfence_utf8_validator_new` / `strfence_utf8_validator_free`
  - `strfence_stream_clamper_new` / `strfence_stream_clamper_free`
  - `strfence_stream_chunker_new` / `strfence_stream_chunker_free`
  Calling `*_free(NULL)` is a safe no-op. `finish` finalizes stream state
  without freeing the handle; callers must still call `*_free` once.

## Verification

```sh
cargo +1.85.0 test --offline --manifest-path bindings/c/Cargo.toml
cargo +stable test --offline --manifest-path bindings/c/Cargo.toml
cargo +stable clippy --offline --manifest-path bindings/c/Cargo.toml --all-targets -- -D warnings
cargo +stable fmt --manifest-path bindings/c/Cargo.toml --check
python3 -EB dev/privacy.py --worktree
```

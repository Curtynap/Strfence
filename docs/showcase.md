# Try Strfence offline

Run the showcase from a repository checkout with Python 3.11 or later,
Cargo and Rust 1.85 or later. It builds the examples in a temporary copy
using offline Cargo. Keep the output outside the checkout.

```sh
scratch=$(mktemp -d)
python3 -EB dev/run_showcase.py --output "$scratch/one"
cat "$scratch/one/artifacts/stage1_clamp_utf8/chunking.txt"
```

## See what fits in four bytes

The first stage compiles a Rust example against the current library. It
truncates `café!🦀`, splits the same string into chunks and feeds a live
stream one byte at a time. The live result must match the complete input
even though both `é` and `🦀` arrive across several reads.

```text
prefix = caf
complete = caf | é! | 🦀
live = caf | é! | 🦀
reassembled = café!🦀
delivered = abcd | efgh
invalid byte offset = 10
recovered once = ij
```

The last three lines come from a separate stream. After `abcdefghij` an
invalid byte stops delivery. The caller has received two chunks and can
recover `ij` exactly once. A second recovery must return `None`.

## What the four stages verify

| Stage | Checks |
| --- | --- |
| 1. UTF-8 byte limits | Truncation, lossless reassembly, streaming and recovery. The compiler preview example also checks scalar boundaries, zero limits, malformed and oversized input, batch parity and summary size limits. |
| 2. Cargo diagnostics | Real offline Cargo failures, lockfile and workspace guidance, grouped preview parity and Rust compatibility reports. |
| 3. Clippy JSON | Clean builds, warnings, errors and duplicate fields in synthetic captures. |
| 4. Archive integrity | A deterministic archive of the first three stages. The verifier rejects altered receipts, extra members, trailing data and a mismatched ledger digest. |

Each run writes `manifest.json`, `checksums.sha256` and an `artifacts/`
directory containing the four stages. The command refuses existing output
paths and symlinks and removes partial output on failure. Pass
`--renderer PATH` to reuse a built `diagnostic_preview` executable.
The chunking example still compiles against the checkout.

For an isolated Rust installation, set `CARGO` and `RUSTC` or put both
tools on `PATH`. The tool also looks in `CARGO_HOME/bin` and respects
`RUSTUP_HOME` and `RUSTUP_TOOLCHAIN`.

## Verify repeatability

From the same shell, repeat the run with the same tools. A successful
comparison prints nothing and exits with code 0.

```sh
python3 -EB dev/run_showcase.py --output "$scratch/two"
diff -ru "$scratch/one" "$scratch/two"
```

To verify the archive independently, use the ledger digest saved from
the original run.

```sh
archive="$scratch/one/artifacts/stage4_archive"
python3 -EB dev/verify_benchmark_archive.py \
  "$archive/showcase-sealed.tar.gz" "$(cat "$archive/ledger.sha256")"
```

The [contributor guide](../CONTRIBUTING.md) includes PowerShell commands
for running the showcase twice and comparing outputs.

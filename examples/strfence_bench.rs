//! Zero-dependency microbenchmark for `strfence::clamp_utf8` with live allocation counting.
//!
//! Measures latency and throughput across valid ASCII and multi-byte UTF-8 (2-, 3-, 4-byte,
//! mixed, and realistic `rustc` diagnostic text), early-cap vs full-slice vs zero-cap modes,
//! and invalid-UTF-8 error paths (early/mid/late across 4 KiB and 1 MiB) with exact
//! `Utf8Error` parity and zero heap allocations verified on every timed benchmark iteration.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::hint::black_box;
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use strfence::clamp_utf8;

const ONE_MIB: usize = 1024 * 1024;
const DEFAULT_SAMPLES: usize = 9;
const DEFAULT_SAMPLE_MS: u64 = 15;
const USAGE: &str = "usage: strfence_bench [--json] [--samples N] [--sample-ms MS] [--filter TEXT]";

thread_local! {
    static ALLOC_CALLS: Cell<u64> = const { Cell::new(0) };
    static ALLOC_BYTES: Cell<u64> = const { Cell::new(0) };
}

struct CountingSystem;

fn record_allocation(bytes: usize) {
    // Const-initialized Cells require no allocation and register no destructor.
    let _ = ALLOC_CALLS.try_with(|calls| calls.set(calls.get().saturating_add(1)));
    let _ = ALLOC_BYTES.try_with(|total| total.set(total.get().saturating_add(bytes as u64)));
}

// SAFETY: Every allocator operation delegates the caller's original pointer,
// layout, and size directly to `std::alloc::System`. The observer only updates
// thread-local integer counters.
unsafe impl GlobalAlloc for CountingSystem {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record_allocation(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record_allocation(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record_allocation(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingSystem = CountingSystem;

fn observe_allocs<T>(operation: impl FnOnce() -> T) -> (T, u64, u64) {
    ALLOC_CALLS.with(|calls| calls.set(0));
    ALLOC_BYTES.with(|total| total.set(0));
    let value = operation();
    let calls = ALLOC_CALLS.with(Cell::get);
    let bytes = ALLOC_BYTES.with(Cell::get);
    (value, calls, bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    Ascii,
    Utf8TwoByte,
    Utf8ThreeByte,
    Utf8FourByte,
    Utf8Mixed,
    Utf8RustcDiag,
}

impl Encoding {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ascii => "ascii",
            Self::Utf8TwoByte => "utf8_2byte",
            Self::Utf8ThreeByte => "utf8_3byte",
            Self::Utf8FourByte => "utf8_4byte",
            Self::Utf8Mixed => "utf8_mixed",
            Self::Utf8RustcDiag => "utf8_rustc_diag",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CapMode {
    Zero,
    Early,
    Full,
}

impl CapMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::Early => "early",
            Self::Full => "full",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InvalidPosition {
    Early,
    Mid,
    Late,
    SplitBoundary,
}

impl InvalidPosition {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Early => "early",
            Self::Mid => "mid",
            Self::Late => "late",
            Self::SplitBoundary => "split_boundary",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InvalidKind {
    Byte0xFf,
    Overlong2Byte,
    Utf16Surrogate,
    SplitBoundaryIncomplete,
}

impl InvalidKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Byte0xFf => "0xff",
            Self::Overlong2Byte => "overlong",
            Self::Utf16Surrogate => "surrogate",
            Self::SplitBoundaryIncomplete => "split_boundary",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct BenchSpec {
    name: &'static str,
    encoding: Encoding,
    size_bytes: usize,
    cap_mode: CapMode,
    max_bytes: usize,
    invalid_position: Option<InvalidPosition>,
    invalid_kind: Option<InvalidKind>,
}

#[derive(Debug)]
struct BenchResult {
    spec: BenchSpec,
    expect_error: bool,
    error_valid_up_to: Option<usize>,
    error_len: Option<usize>,
    retained_bytes: usize,
    backed_off_bytes: usize,
    was_truncated: bool,
    samples: usize,
    iters_per_sample: usize,
    alloc_calls: u64,
    alloc_bytes: u64,
    min_ns: f64,
    median_ns: f64,
    p95_ns: f64,
    mean_ns: f64,
    max_ns: f64,
    median_throughput_mib_s: Option<f64>,
    median_throughput_gb_s: Option<f64>,
    samples_ns_per_op: Vec<f64>,
}

struct Config {
    json: bool,
    samples: usize,
    sample_ms: u64,
    filter: Option<String>,
}

const fn valid_spec(
    name: &'static str,
    encoding: Encoding,
    size_bytes: usize,
    cap_mode: CapMode,
    max_bytes: usize,
) -> BenchSpec {
    BenchSpec {
        name,
        encoding,
        size_bytes,
        cap_mode,
        max_bytes,
        invalid_position: None,
        invalid_kind: None,
    }
}

const fn invalid_spec(
    name: &'static str,
    encoding: Encoding,
    size_bytes: usize,
    cap_mode: CapMode,
    max_bytes: usize,
    invalid_position: InvalidPosition,
) -> BenchSpec {
    invalid_kind_spec(
        name,
        encoding,
        size_bytes,
        cap_mode,
        max_bytes,
        invalid_position,
        InvalidKind::Byte0xFf,
    )
}

const fn invalid_kind_spec(
    name: &'static str,
    encoding: Encoding,
    size_bytes: usize,
    cap_mode: CapMode,
    max_bytes: usize,
    invalid_position: InvalidPosition,
    invalid_kind: InvalidKind,
) -> BenchSpec {
    BenchSpec {
        name,
        encoding,
        size_bytes,
        cap_mode,
        max_bytes,
        invalid_position: Some(invalid_position),
        invalid_kind: Some(invalid_kind),
    }
}

#[allow(clippy::too_many_lines)]
fn build_specs() -> Vec<BenchSpec> {
    // Early caps are congruent to 11 (mod 12), which forces maximum scalar-boundary
    // backoff on 2-byte (1 B), 3-byte (2 B), and 4-byte (3 B) homogeneous payloads.
    const EARLY_256: usize = 119;
    const EARLY_4K: usize = 2039;
    const EARLY_LARGE: usize = 4091;

    vec![
        // Small (256 B) sweep: ASCII vs 4-byte UTF-8
        valid_spec(
            "ascii_256b_early",
            Encoding::Ascii,
            256,
            CapMode::Early,
            EARLY_256,
        ),
        valid_spec("ascii_256b_full", Encoding::Ascii, 256, CapMode::Full, 256),
        valid_spec(
            "utf8_4byte_256b_early",
            Encoding::Utf8FourByte,
            256,
            CapMode::Early,
            EARLY_256,
        ),
        valid_spec(
            "utf8_4byte_256b_full",
            Encoding::Utf8FourByte,
            256,
            CapMode::Full,
            256,
        ),
        // Medium (4 KiB) full encoding matrix
        valid_spec(
            "ascii_4k_early",
            Encoding::Ascii,
            4096,
            CapMode::Early,
            EARLY_4K,
        ),
        valid_spec("ascii_4k_full", Encoding::Ascii, 4096, CapMode::Full, 4096),
        valid_spec("ascii_4k_zero", Encoding::Ascii, 4096, CapMode::Zero, 0),
        valid_spec(
            "utf8_2byte_4k_early",
            Encoding::Utf8TwoByte,
            4096,
            CapMode::Early,
            EARLY_4K,
        ),
        valid_spec(
            "utf8_2byte_4k_full",
            Encoding::Utf8TwoByte,
            4096,
            CapMode::Full,
            4096,
        ),
        valid_spec(
            "utf8_3byte_4k_early",
            Encoding::Utf8ThreeByte,
            4096,
            CapMode::Early,
            EARLY_4K,
        ),
        valid_spec(
            "utf8_3byte_4k_full",
            Encoding::Utf8ThreeByte,
            4096,
            CapMode::Full,
            4096,
        ),
        valid_spec(
            "utf8_4byte_4k_early",
            Encoding::Utf8FourByte,
            4096,
            CapMode::Early,
            EARLY_4K,
        ),
        valid_spec(
            "utf8_4byte_4k_full",
            Encoding::Utf8FourByte,
            4096,
            CapMode::Full,
            4096,
        ),
        valid_spec(
            "utf8_4byte_4k_zero",
            Encoding::Utf8FourByte,
            4096,
            CapMode::Zero,
            0,
        ),
        valid_spec(
            "utf8_mixed_4k_early",
            Encoding::Utf8Mixed,
            4096,
            CapMode::Early,
            EARLY_4K,
        ),
        valid_spec(
            "utf8_mixed_4k_full",
            Encoding::Utf8Mixed,
            4096,
            CapMode::Full,
            4096,
        ),
        // Large (64 KiB) sweep
        valid_spec(
            "ascii_64k_early",
            Encoding::Ascii,
            65_536,
            CapMode::Early,
            EARLY_LARGE,
        ),
        valid_spec(
            "ascii_64k_full",
            Encoding::Ascii,
            65_536,
            CapMode::Full,
            65_536,
        ),
        valid_spec(
            "utf8_4byte_64k_early",
            Encoding::Utf8FourByte,
            65_536,
            CapMode::Early,
            EARLY_LARGE,
        ),
        valid_spec(
            "utf8_4byte_64k_full",
            Encoding::Utf8FourByte,
            65_536,
            CapMode::Full,
            65_536,
        ),
        // Max diagnostic size (1 MiB) full encoding matrix + zero-cap check
        valid_spec(
            "ascii_1mib_early",
            Encoding::Ascii,
            ONE_MIB,
            CapMode::Early,
            EARLY_LARGE,
        ),
        valid_spec(
            "ascii_1mib_full",
            Encoding::Ascii,
            ONE_MIB,
            CapMode::Full,
            ONE_MIB,
        ),
        valid_spec(
            "ascii_1mib_zero",
            Encoding::Ascii,
            ONE_MIB,
            CapMode::Zero,
            0,
        ),
        valid_spec(
            "utf8_2byte_1mib_early",
            Encoding::Utf8TwoByte,
            ONE_MIB,
            CapMode::Early,
            EARLY_LARGE,
        ),
        valid_spec(
            "utf8_2byte_1mib_full",
            Encoding::Utf8TwoByte,
            ONE_MIB,
            CapMode::Full,
            ONE_MIB,
        ),
        valid_spec(
            "utf8_3byte_1mib_early",
            Encoding::Utf8ThreeByte,
            ONE_MIB,
            CapMode::Early,
            EARLY_LARGE,
        ),
        valid_spec(
            "utf8_3byte_1mib_full",
            Encoding::Utf8ThreeByte,
            ONE_MIB,
            CapMode::Full,
            ONE_MIB,
        ),
        valid_spec(
            "utf8_4byte_1mib_early",
            Encoding::Utf8FourByte,
            ONE_MIB,
            CapMode::Early,
            EARLY_LARGE,
        ),
        valid_spec(
            "utf8_4byte_1mib_full",
            Encoding::Utf8FourByte,
            ONE_MIB,
            CapMode::Full,
            ONE_MIB,
        ),
        valid_spec(
            "utf8_4byte_1mib_zero",
            Encoding::Utf8FourByte,
            ONE_MIB,
            CapMode::Zero,
            0,
        ),
        valid_spec(
            "utf8_mixed_1mib_early",
            Encoding::Utf8Mixed,
            ONE_MIB,
            CapMode::Early,
            EARLY_LARGE,
        ),
        valid_spec(
            "utf8_mixed_1mib_full",
            Encoding::Utf8Mixed,
            ONE_MIB,
            CapMode::Full,
            ONE_MIB,
        ),
        // Realistic Rust compiler stderr diagnostics with Unicode box-drawing (│─╭╰), CJK, and emoji
        valid_spec(
            "utf8_rustc_diag_4k_early",
            Encoding::Utf8RustcDiag,
            4096,
            CapMode::Early,
            EARLY_4K,
        ),
        valid_spec(
            "utf8_rustc_diag_4k_full",
            Encoding::Utf8RustcDiag,
            4096,
            CapMode::Full,
            4096,
        ),
        valid_spec(
            "utf8_rustc_diag_64k_early",
            Encoding::Utf8RustcDiag,
            65_536,
            CapMode::Early,
            EARLY_LARGE,
        ),
        valid_spec(
            "utf8_rustc_diag_64k_full",
            Encoding::Utf8RustcDiag,
            65_536,
            CapMode::Full,
            65_536,
        ),
        valid_spec(
            "utf8_rustc_diag_1mib_early",
            Encoding::Utf8RustcDiag,
            ONE_MIB,
            CapMode::Early,
            EARLY_LARGE,
        ),
        valid_spec(
            "utf8_rustc_diag_1mib_full",
            Encoding::Utf8RustcDiag,
            ONE_MIB,
            CapMode::Full,
            ONE_MIB,
        ),
        valid_spec(
            "utf8_rustc_diag_1mib_zero",
            Encoding::Utf8RustcDiag,
            ONE_MIB,
            CapMode::Zero,
            0,
        ),
        // Invalid-UTF-8 error-path matrix: early / mid / late across 4 KiB & 1 MiB (ASCII + UTF-8)
        invalid_spec(
            "invalid_ascii_4k_early",
            Encoding::Ascii,
            4096,
            CapMode::Early,
            EARLY_4K,
            InvalidPosition::Early,
        ),
        invalid_spec(
            "invalid_ascii_4k_mid",
            Encoding::Ascii,
            4096,
            CapMode::Early,
            EARLY_4K,
            InvalidPosition::Mid,
        ),
        invalid_spec(
            "invalid_ascii_4k_late",
            Encoding::Ascii,
            4096,
            CapMode::Early,
            EARLY_4K,
            InvalidPosition::Late,
        ),
        invalid_spec(
            "invalid_utf8_4k_early",
            Encoding::Utf8RustcDiag,
            4096,
            CapMode::Early,
            EARLY_4K,
            InvalidPosition::Early,
        ),
        invalid_spec(
            "invalid_utf8_4k_mid",
            Encoding::Utf8RustcDiag,
            4096,
            CapMode::Early,
            EARLY_4K,
            InvalidPosition::Mid,
        ),
        invalid_spec(
            "invalid_utf8_4k_late",
            Encoding::Utf8RustcDiag,
            4096,
            CapMode::Early,
            EARLY_4K,
            InvalidPosition::Late,
        ),
        invalid_spec(
            "invalid_ascii_1mib_early",
            Encoding::Ascii,
            ONE_MIB,
            CapMode::Early,
            EARLY_LARGE,
            InvalidPosition::Early,
        ),
        invalid_spec(
            "invalid_ascii_1mib_mid",
            Encoding::Ascii,
            ONE_MIB,
            CapMode::Early,
            EARLY_LARGE,
            InvalidPosition::Mid,
        ),
        invalid_spec(
            "invalid_ascii_1mib_late",
            Encoding::Ascii,
            ONE_MIB,
            CapMode::Early,
            EARLY_LARGE,
            InvalidPosition::Late,
        ),
        invalid_spec(
            "invalid_utf8_1mib_early",
            Encoding::Utf8RustcDiag,
            ONE_MIB,
            CapMode::Early,
            EARLY_LARGE,
            InvalidPosition::Early,
        ),
        invalid_spec(
            "invalid_utf8_1mib_mid",
            Encoding::Utf8RustcDiag,
            ONE_MIB,
            CapMode::Early,
            EARLY_LARGE,
            InvalidPosition::Mid,
        ),
        invalid_spec(
            "invalid_utf8_1mib_late",
            Encoding::Utf8RustcDiag,
            ONE_MIB,
            CapMode::Early,
            EARLY_LARGE,
            InvalidPosition::Late,
        ),
        invalid_spec(
            "invalid_ascii_1mib_early_zero",
            Encoding::Ascii,
            ONE_MIB,
            CapMode::Zero,
            0,
            InvalidPosition::Early,
        ),
        invalid_spec(
            "invalid_utf8_1mib_early_zero",
            Encoding::Utf8RustcDiag,
            ONE_MIB,
            CapMode::Zero,
            0,
            InvalidPosition::Early,
        ),
        // Overlong (0xC0 0xAF), UTF-16 surrogate (0xED 0xA0 0x80), and split-boundary
        // incomplete sequences (`error_len == None` on prefix -> `clamp_fallback`).
        invalid_kind_spec(
            "invalid_overlong_4k_mid",
            Encoding::Utf8RustcDiag,
            4096,
            CapMode::Early,
            EARLY_4K,
            InvalidPosition::Mid,
            InvalidKind::Overlong2Byte,
        ),
        invalid_kind_spec(
            "invalid_surrogate_4k_mid",
            Encoding::Utf8RustcDiag,
            4096,
            CapMode::Early,
            EARLY_4K,
            InvalidPosition::Mid,
            InvalidKind::Utf16Surrogate,
        ),
        invalid_kind_spec(
            "invalid_split_boundary_4k",
            Encoding::Ascii,
            4096,
            CapMode::Early,
            EARLY_4K,
            InvalidPosition::SplitBoundary,
            InvalidKind::SplitBoundaryIncomplete,
        ),
        invalid_kind_spec(
            "invalid_split_boundary_1mib",
            Encoding::Ascii,
            ONE_MIB,
            CapMode::Early,
            EARLY_LARGE,
            InvalidPosition::SplitBoundary,
            InvalidKind::SplitBoundaryIncomplete,
        ),
    ]
}

fn make_payload(encoding: Encoding, size_bytes: usize) -> Vec<u8> {
    let pattern: &[u8] = match encoding {
        Encoding::Ascii => {
            b"error[E0308]: mismatched types in src/lib.rs:42:17 -- expected `&str`, found `u32`\n"
        }
        Encoding::Utf8TwoByte => "éβ".as_bytes(),
        Encoding::Utf8ThreeByte => "€雪".as_bytes(),
        Encoding::Utf8FourByte => "🦀😀".as_bytes(),
        Encoding::Utf8Mixed => {
            "error[E0308]: mismatched café β € 雪 🦀 types at src/lib.rs:42\n".as_bytes()
        }
        Encoding::Utf8RustcDiag => concat!(
            "error[E0308]: mismatched types in `render_café` (日本語 🦀)\n",
            "  ╭─[src/renderer/utf8_preview.rs:142:17]\n",
            "  │\n",
            "142 │     let preview: &str = clamp_utf8(input, 4096)?; // 境界: 雪 € β\n",
            "  │                  ────   ^^^^^^^^^^^^^^^^^^^^^^^ expected `&str`, found `ClampResult<'_>`\n",
            "  │\n",
            "  ├─ help: call `.text()` to borrow the bounded UTF-8 slice\n",
            "  ╰─ note: diagnostic spans include box-drawing (│─╭╰) and emoji (🦀)\n",
        )
        .as_bytes(),
    };

    let mut buffer = Vec::with_capacity(size_bytes);
    while buffer.len() + pattern.len() <= size_bytes {
        buffer.extend_from_slice(pattern);
    }

    let remaining = size_bytes - buffer.len();
    if remaining > 0 {
        let pattern_str = std::str::from_utf8(pattern).expect("pattern must be valid UTF-8");
        let mut take = remaining.min(pattern.len());
        while !pattern_str.is_char_boundary(take) {
            take -= 1;
        }
        buffer.extend_from_slice(&pattern[..take]);
        while buffer.len() < size_bytes {
            buffer.push(b'x');
        }
    }

    debug_assert_eq!(buffer.len(), size_bytes);
    debug_assert!(std::str::from_utf8(&buffer).is_ok());
    buffer
}

fn overwrite_invalid_sequence(buffer: &mut [u8], idx: usize, seq: &[u8]) {
    let end = idx + seq.len();
    buffer[idx..end].copy_from_slice(seq);
    // Replace any leftover continuation bytes from an overwritten multi-byte scalar with ASCII.
    let mut repair = end;
    while repair < buffer.len() && (buffer[repair] & 0xC0) == 0x80 {
        buffer[repair] = b'x';
        repair += 1;
    }
}

fn make_payload_for_spec(spec: BenchSpec) -> Vec<u8> {
    let mut buffer = make_payload(spec.encoding, spec.size_bytes);
    if let Some(pos) = spec.invalid_position {
        let kind = spec.invalid_kind.unwrap_or(InvalidKind::Byte0xFf);
        let seq: &[u8] = match kind {
            InvalidKind::Byte0xFf => &[0xFF],
            InvalidKind::Overlong2Byte => &[0xC0, 0xAF],
            InvalidKind::Utf16Surrogate => &[0xED, 0xA0, 0x80],
            InvalidKind::SplitBoundaryIncomplete => &[0xE2, 0x82],
        };
        let mut idx = match pos {
            InvalidPosition::Early => 64.min(buffer.len().saturating_sub(seq.len())),
            InvalidPosition::Mid => (buffer.len() / 2).min(buffer.len().saturating_sub(seq.len())),
            InvalidPosition::Late => buffer.len().saturating_sub(seq.len()),
            InvalidPosition::SplitBoundary => spec
                .max_bytes
                .checked_sub(seq.len())
                .expect("split-boundary cap must fit incomplete sequence"),
        };
        if pos != InvalidPosition::SplitBoundary {
            while idx > 0 && (buffer[idx] & 0xC0) == 0x80 {
                idx -= 1;
            }
        }
        overwrite_invalid_sequence(&mut buffer, idx, seq);
        if kind == InvalidKind::SplitBoundaryIncomplete && spec.max_bytes < buffer.len() {
            // Ensure the byte right at `max_bytes` is plain ASCII so `clamp_utf8` does not
            // back off and `from_utf8(prefix)` returns `error_len() == None`.
            buffer[spec.max_bytes] = b'a';
        }
        debug_assert!(std::str::from_utf8(&buffer).is_err());
    }
    buffer
}

fn calibrate_iterations(
    payload: &[u8],
    max_bytes: usize,
    expect_error: bool,
    target: Duration,
) -> usize {
    let mut iters = 1_usize;
    let target_nanos = target.as_nanos().max(1);
    loop {
        let start = Instant::now();
        let mut acc = 0_usize;
        if expect_error {
            for _ in 0..iters {
                let Err(err) = clamp_utf8(black_box(payload), black_box(max_bytes)) else {
                    panic!("invalid benchmark payload unexpectedly validated as UTF-8");
                };
                acc ^= err.valid_up_to() ^ err.error_len().unwrap_or(0);
            }
        } else {
            for _ in 0..iters {
                let Ok(res) = clamp_utf8(black_box(payload), black_box(max_bytes)) else {
                    panic!("benchmark payload was not valid UTF-8");
                };
                acc ^= res.text().len().wrapping_add(res.original_len());
            }
        }
        black_box(acc);
        let elapsed = start.elapsed().as_nanos();
        if elapsed >= target_nanos || iters >= 2_000_000 {
            if elapsed == 0 {
                return iters;
            }
            let scaled = (iters as u128).saturating_mul(target_nanos) / elapsed;
            return usize::try_from(scaled)
                .unwrap_or(2_000_000)
                .clamp(1, 2_000_000);
        }
        iters = iters.saturating_mul(2);
    }
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]
fn run_case(spec: BenchSpec, samples: usize, sample_ms: u64) -> Result<BenchResult, String> {
    let payload = make_payload_for_spec(spec);
    let expect_error = spec.invalid_position.is_some();

    let (error_valid_up_to, error_len, retained_bytes, backed_off_bytes, was_truncated) =
        if expect_error {
            let expected_err = std::str::from_utf8(&payload)
                .err()
                .ok_or_else(|| format!("case {} expected invalid UTF-8 payload", spec.name))?;
            let actual_err = clamp_utf8(&payload, spec.max_bytes).err().ok_or_else(|| {
                format!(
                    "case {} unexpectedly succeeded on invalid UTF-8 payload",
                    spec.name
                )
            })?;
            if actual_err != expected_err
                || actual_err.valid_up_to() != expected_err.valid_up_to()
                || actual_err.error_len() != expected_err.error_len()
            {
                return Err(format!(
                    "case {} Utf8Error mismatch: actual={actual_err:?}, expected={expected_err:?}",
                    spec.name
                ));
            }
            (
                Some(actual_err.valid_up_to()),
                actual_err.error_len(),
                0,
                0,
                false,
            )
        } else {
            let initial = clamp_utf8(&payload, spec.max_bytes)
                .map_err(|err| format!("case {} invalid payload: {err}", spec.name))?;
            let retained = initial.text().len();
            let backed_off = spec.max_bytes.min(payload.len()) - retained;
            (None, None, retained, backed_off, initial.was_truncated())
        };

    let target = Duration::from_millis(sample_ms.max(1));
    let iters_per_sample = calibrate_iterations(&payload, spec.max_bytes, expect_error, target);

    let mut samples_ns_per_op = Vec::with_capacity(samples);
    let mut total_alloc_calls = 0_u64;
    let mut total_alloc_bytes = 0_u64;

    for _ in 0..samples {
        let (elapsed, calls, bytes) = observe_allocs(|| {
            let start = Instant::now();
            let mut acc = 0_usize;
            if expect_error {
                for _ in 0..iters_per_sample {
                    let Err(err) =
                        clamp_utf8(black_box(payload.as_slice()), black_box(spec.max_bytes))
                    else {
                        panic!("invalid benchmark payload unexpectedly validated as UTF-8");
                    };
                    acc ^= err.valid_up_to() ^ err.error_len().unwrap_or(0);
                }
            } else {
                for _ in 0..iters_per_sample {
                    let Ok(res) =
                        clamp_utf8(black_box(payload.as_slice()), black_box(spec.max_bytes))
                    else {
                        panic!("benchmark payload became invalid UTF-8");
                    };
                    acc ^= res.text().len() ^ res.original_len() ^ usize::from(res.was_truncated());
                }
            }
            black_box(acc);
            start.elapsed()
        });
        total_alloc_calls = total_alloc_calls.saturating_add(calls);
        total_alloc_bytes = total_alloc_bytes.saturating_add(bytes);
        samples_ns_per_op.push(elapsed.as_nanos() as f64 / iters_per_sample as f64);
    }

    if total_alloc_calls != 0 || total_alloc_bytes != 0 {
        return Err(format!(
            "case {} unexpectedly allocated {total_alloc_calls} times ({total_alloc_bytes} bytes)",
            spec.name
        ));
    }

    let mut sorted = samples_ns_per_op.clone();
    sorted.sort_by(f64::total_cmp);
    let min_ns = sorted[0];
    let max_ns = sorted[sorted.len() - 1];
    let median_ns = if sorted.len() % 2 == 1 {
        sorted[sorted.len() / 2]
    } else {
        f64::midpoint(sorted[sorted.len() / 2 - 1], sorted[sorted.len() / 2])
    };
    let p95_idx = ((sorted.len() as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    let p95_ns = sorted[p95_idx];
    let mean_ns = samples_ns_per_op.iter().sum::<f64>() / samples_ns_per_op.len() as f64;

    let (median_throughput_mib_s, median_throughput_gb_s) = if expect_error {
        (None, None)
    } else {
        let median_secs = median_ns / 1e9;
        let mib_s = if median_secs > 0.0 {
            (spec.size_bytes as f64 / (1024.0 * 1024.0)) / median_secs
        } else {
            0.0
        };
        let gb_s = if median_ns > 0.0 {
            spec.size_bytes as f64 / median_ns
        } else {
            0.0
        };
        (Some(mib_s), Some(gb_s))
    };

    Ok(BenchResult {
        spec,
        expect_error,
        error_valid_up_to,
        error_len,
        retained_bytes,
        backed_off_bytes,
        was_truncated,
        samples,
        iters_per_sample,
        alloc_calls: total_alloc_calls,
        alloc_bytes: total_alloc_bytes,
        min_ns,
        median_ns,
        p95_ns,
        mean_ns,
        max_ns,
        median_throughput_mib_s,
        median_throughput_gb_s,
        samples_ns_per_op,
    })
}

fn verify_allocator_hook() -> Result<(bool, u64, u64), String> {
    let (probe_len, calls, bytes) = observe_allocs(|| {
        let probe = vec![black_box(7_u8); black_box(64)];
        black_box(probe.len())
    });
    if probe_len != 64 || calls == 0 || bytes < 64 {
        return Err(format!(
            "allocator hook probe failed: calls={calls}, bytes={bytes}"
        ));
    }
    Ok((true, calls, bytes))
}

fn format_json(
    probe_detected: bool,
    probe_calls: u64,
    probe_bytes: u64,
    results: &[BenchResult],
) -> String {
    let debug_assertions = cfg!(debug_assertions);
    let build_profile = if debug_assertions { "debug" } else { "release" };
    let mut out = String::new();
    let _ = writeln!(out, "{{");
    let _ = writeln!(out, "  \"schema_version\": 1,");
    let _ = writeln!(out, "  \"debug_assertions\": {debug_assertions},");
    let _ = writeln!(out, "  \"build_profile\": \"{build_profile}\",");
    let _ = writeln!(out, "  \"allocator_probe_detected\": {probe_detected},");
    let _ = writeln!(out, "  \"allocator_probe_calls\": {probe_calls},");
    let _ = writeln!(out, "  \"allocator_probe_bytes\": {probe_bytes},");
    let _ = writeln!(out, "  \"cases\": [");
    for (idx, r) in results.iter().enumerate() {
        let comma = if idx + 1 == results.len() { "" } else { "," };
        let _ = writeln!(out, "    {{");
        let _ = writeln!(out, "      \"name\": \"{}\",", r.spec.name);
        let _ = writeln!(out, "      \"encoding\": \"{}\",", r.spec.encoding.as_str());
        let _ = writeln!(out, "      \"input_bytes\": {},", r.spec.size_bytes);
        let _ = writeln!(out, "      \"cap_mode\": \"{}\",", r.spec.cap_mode.as_str());
        let _ = writeln!(out, "      \"max_bytes\": {},", r.spec.max_bytes);
        let _ = writeln!(out, "      \"expect_error\": {},", r.expect_error);
        match r.spec.invalid_position {
            Some(pos) => {
                let _ = writeln!(out, "      \"invalid_position\": \"{}\",", pos.as_str());
            }
            None => {
                let _ = writeln!(out, "      \"invalid_position\": null,");
            }
        }
        match r.spec.invalid_kind {
            Some(kind) => {
                let _ = writeln!(out, "      \"invalid_kind\": \"{}\",", kind.as_str());
            }
            None => {
                let _ = writeln!(out, "      \"invalid_kind\": null,");
            }
        }
        match r.error_valid_up_to {
            Some(v) => {
                let _ = writeln!(out, "      \"error_valid_up_to\": {v},");
            }
            None => {
                let _ = writeln!(out, "      \"error_valid_up_to\": null,");
            }
        }
        match r.error_len {
            Some(v) => {
                let _ = writeln!(out, "      \"error_len\": {v},");
            }
            None => {
                let _ = writeln!(out, "      \"error_len\": null,");
            }
        }
        let _ = writeln!(out, "      \"retained_bytes\": {},", r.retained_bytes);
        let _ = writeln!(out, "      \"backed_off_bytes\": {},", r.backed_off_bytes);
        let _ = writeln!(out, "      \"was_truncated\": {},", r.was_truncated);
        let _ = writeln!(out, "      \"samples\": {},", r.samples);
        let _ = writeln!(out, "      \"iters_per_sample\": {},", r.iters_per_sample);
        let _ = writeln!(out, "      \"alloc_calls\": {},", r.alloc_calls);
        let _ = writeln!(out, "      \"alloc_bytes\": {},", r.alloc_bytes);
        let _ = writeln!(out, "      \"min_ns\": {:.3},", r.min_ns);
        let _ = writeln!(out, "      \"median_ns\": {:.3},", r.median_ns);
        let _ = writeln!(out, "      \"p95_ns\": {:.3},", r.p95_ns);
        let _ = writeln!(out, "      \"mean_ns\": {:.3},", r.mean_ns);
        let _ = writeln!(out, "      \"max_ns\": {:.3},", r.max_ns);
        match r.median_throughput_mib_s {
            Some(v) => {
                let _ = writeln!(out, "      \"median_throughput_mib_s\": {v:.3},");
            }
            None => {
                let _ = writeln!(out, "      \"median_throughput_mib_s\": null,");
            }
        }
        match r.median_throughput_gb_s {
            Some(v) => {
                let _ = writeln!(out, "      \"median_throughput_gb_s\": {v:.3},");
            }
            None => {
                let _ = writeln!(out, "      \"median_throughput_gb_s\": null,");
            }
        }
        let _ = write!(out, "      \"samples_ns_per_op\": [");
        for (s_idx, sample) in r.samples_ns_per_op.iter().enumerate() {
            if s_idx > 0 {
                let _ = write!(out, ", ");
            }
            let _ = write!(out, "{sample:.3}");
        }
        let _ = writeln!(out, "]");
        let _ = writeln!(out, "    }}{comma}");
    }
    let _ = writeln!(out, "  ]");
    let _ = writeln!(out, "}}");
    out
}

fn format_table(results: &[BenchResult]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<32} {:>10} {:>10} {:>10} {:>10} {:>10} {:>8}",
        "case", "input_B", "cap_B", "median_ns", "p95_ns", "MiB/s", "allocs"
    );
    let _ = writeln!(out, "{}", "-".repeat(96));
    for r in results {
        let mib_s = r
            .median_throughput_mib_s
            .map_or_else(|| "n/a".to_string(), |v| format!("{v:.1}"));
        let _ = writeln!(
            out,
            "{:<32} {:>10} {:>10} {:>10.1} {:>10.1} {:>10} {:>8}",
            r.spec.name,
            r.spec.size_bytes,
            r.spec.max_bytes,
            r.median_ns,
            r.p95_ns,
            mib_s,
            r.alloc_calls
        );
    }
    out
}

fn parse_args(args: impl Iterator<Item = OsString>) -> Result<Option<Config>, String> {
    let mut config = Config {
        json: false,
        samples: DEFAULT_SAMPLES,
        sample_ms: DEFAULT_SAMPLE_MS,
        filter: None,
    };
    let mut iter = args;
    while let Some(raw_arg) = iter.next() {
        let arg = raw_arg.to_str().ok_or_else(|| USAGE.to_string())?;
        match arg {
            "--help" | "-h" => return Ok(None),
            "--json" => config.json = true,
            "--samples" => {
                let raw = iter
                    .next()
                    .and_then(|v| v.into_string().ok())
                    .ok_or_else(|| "--samples requires a positive integer".to_string())?;
                let parsed: usize = raw
                    .parse()
                    .map_err(|_| "--samples requires a positive integer".to_string())?;
                if parsed == 0 {
                    return Err("--samples must be at least 1".to_string());
                }
                config.samples = parsed;
            }
            "--sample-ms" => {
                let raw = iter
                    .next()
                    .and_then(|v| v.into_string().ok())
                    .ok_or_else(|| "--sample-ms requires a positive integer".to_string())?;
                let parsed: u64 = raw
                    .parse()
                    .map_err(|_| "--sample-ms requires a positive integer".to_string())?;
                if parsed == 0 {
                    return Err("--sample-ms must be at least 1".to_string());
                }
                config.sample_ms = parsed;
            }
            "--filter" => {
                let raw = iter
                    .next()
                    .and_then(|v| v.into_string().ok())
                    .ok_or_else(|| "--filter requires a valid UTF-8 pattern".to_string())?;
                config.filter = Some(raw);
            }
            _ => return Err(USAGE.to_string()),
        }
    }
    Ok(Some(config))
}

fn run(args: impl Iterator<Item = OsString>, mut output: impl Write) -> Result<(), String> {
    let Some(config) = parse_args(args)? else {
        writeln!(output, "{USAGE}").map_err(|err| err.to_string())?;
        return Ok(());
    };

    let (probe_detected, probe_calls, probe_bytes) = verify_allocator_hook()?;
    let specs: Vec<BenchSpec> = build_specs()
        .into_iter()
        .filter(|spec| {
            config
                .filter
                .as_deref()
                .is_none_or(|needle| spec.name.contains(needle))
        })
        .collect();
    if specs.is_empty() {
        return Err("no benchmark cases matched --filter".to_string());
    }

    let mut results = Vec::with_capacity(specs.len());
    for spec in specs {
        results.push(run_case(spec, config.samples, config.sample_ms)?);
    }

    let rendered = if config.json {
        format_json(probe_detected, probe_calls, probe_bytes, &results)
    } else {
        format_table(&results)
    };
    output
        .write_all(rendered.as_bytes())
        .map_err(|err| err.to_string())
}

fn main() -> ExitCode {
    match run(std::env::args_os().skip(1), io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let _ = writeln!(io::stderr().lock(), "{message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads_have_exact_size_valid_utf8_and_expected_boundary_backoff() {
        let mut valid_count = 0_usize;
        let mut invalid_count = 0_usize;
        for spec in build_specs() {
            let payload = make_payload_for_spec(spec);
            assert_eq!(payload.len(), spec.size_bytes, "case {}", spec.name);
            if let Some(pos) = spec.invalid_position {
                invalid_count += 1;
                let expected = std::str::from_utf8(&payload)
                    .expect_err("invalid benchmark payload must fail std::str::from_utf8");
                let actual = clamp_utf8(&payload, spec.max_bytes)
                    .expect_err("invalid benchmark payload must fail clamp_utf8");
                assert_eq!(actual, expected, "case {}", spec.name);
                assert_eq!(
                    actual.valid_up_to(),
                    expected.valid_up_to(),
                    "case {}",
                    spec.name
                );
                assert_eq!(
                    actual.error_len(),
                    expected.error_len(),
                    "case {}",
                    spec.name
                );
                let kind = spec.invalid_kind.unwrap_or(InvalidKind::Byte0xFf);
                let expected_err_len = match kind {
                    InvalidKind::Byte0xFf
                    | InvalidKind::Overlong2Byte
                    | InvalidKind::Utf16Surrogate => Some(1),
                    InvalidKind::SplitBoundaryIncomplete => Some(2),
                };
                assert_eq!(actual.error_len(), expected_err_len, "case {}", spec.name);
                match pos {
                    InvalidPosition::Early => {
                        assert!(actual.valid_up_to() <= 64, "case {}", spec.name);
                    }
                    InvalidPosition::Mid => assert!(
                        actual.valid_up_to() <= spec.size_bytes / 2
                            && actual.valid_up_to() + 4 >= spec.size_bytes / 2,
                        "case {}",
                        spec.name
                    ),
                    InvalidPosition::Late => assert!(
                        actual.valid_up_to() + 4 >= spec.size_bytes,
                        "case {}",
                        spec.name
                    ),
                    InvalidPosition::SplitBoundary => {
                        let prefix_err = std::str::from_utf8(&payload[..spec.max_bytes])
                            .expect_err("split-boundary prefix must end in incomplete UTF-8");
                        assert_eq!(prefix_err.error_len(), None, "case {}", spec.name);
                        assert_eq!(
                            actual.valid_up_to(),
                            spec.max_bytes - 2,
                            "case {}",
                            spec.name
                        );
                    }
                }
                continue;
            }

            valid_count += 1;
            assert!(
                std::str::from_utf8(&payload).is_ok(),
                "invalid UTF-8 for {}",
                spec.name
            );

            let clamped = clamp_utf8(&payload, spec.max_bytes).unwrap();
            assert!(clamped.text().len() <= spec.max_bytes);
            let backed_off = spec.max_bytes.min(payload.len()) - clamped.text().len();
            match (spec.encoding, spec.cap_mode) {
                (Encoding::Utf8TwoByte, CapMode::Early) => {
                    assert_eq!(backed_off, 1, "{}", spec.name);
                }
                (Encoding::Utf8ThreeByte, CapMode::Early) => {
                    assert_eq!(backed_off, 2, "{}", spec.name);
                }
                (Encoding::Utf8FourByte, CapMode::Early) => {
                    assert_eq!(backed_off, 3, "{}", spec.name);
                }
                (Encoding::Ascii, _) | (_, CapMode::Zero | CapMode::Full) => {
                    assert_eq!(backed_off, 0, "{}", spec.name);
                }
                (Encoding::Utf8Mixed | Encoding::Utf8RustcDiag, CapMode::Early) => {
                    assert!(backed_off <= 3, "{}", spec.name);
                }
            }
        }
        assert_eq!(valid_count, 39);
        assert_eq!(invalid_count, 18);
    }

    #[test]
    fn allocator_hook_and_quick_json_run_confirm_zero_allocations() {
        let mut out = Vec::new();
        run(
            [
                OsString::from("--json"),
                OsString::from("--samples"),
                OsString::from("2"),
                OsString::from("--sample-ms"),
                OsString::from("1"),
                OsString::from("--filter"),
                OsString::from("utf8_4byte_4k_early"),
            ]
            .into_iter(),
            &mut out,
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        let expected_debug = cfg!(debug_assertions);
        let expected_profile = if expected_debug { "debug" } else { "release" };
        assert!(text.contains(&format!("\"debug_assertions\": {expected_debug}")));
        assert!(text.contains(&format!("\"build_profile\": \"{expected_profile}\"")));
        assert!(text.contains("\"allocator_probe_detected\": true"));
        assert!(text.contains("\"name\": \"utf8_4byte_4k_early\""));
        assert!(text.contains("\"expect_error\": false"));
        assert!(text.contains("\"backed_off_bytes\": 3"));
        assert!(text.contains("\"alloc_calls\": 0"));
        assert!(text.contains("\"alloc_bytes\": 0"));
        assert!(!text.contains("\"median_throughput_mib_s\": null"));
        assert!(!text.contains("\"median_throughput_gb_s\": null"));
    }

    #[test]
    fn invalid_error_path_json_run_confirms_parity_and_zero_allocations() {
        let mut out = Vec::new();
        run(
            [
                OsString::from("--json"),
                OsString::from("--samples"),
                OsString::from("2"),
                OsString::from("--sample-ms"),
                OsString::from("1"),
                OsString::from("--filter"),
                OsString::from("invalid_split_boundary_4k"),
            ]
            .into_iter(),
            &mut out,
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\"name\": \"invalid_split_boundary_4k\""));
        assert!(text.contains("\"expect_error\": true"));
        assert!(text.contains("\"invalid_position\": \"split_boundary\""));
        assert!(text.contains("\"invalid_kind\": \"split_boundary\""));
        assert!(text.contains("\"error_len\": 2"));
        assert!(text.contains("\"median_throughput_mib_s\": null"));
        assert!(text.contains("\"median_throughput_gb_s\": null"));
        assert!(text.contains("\"alloc_calls\": 0"));
        assert!(text.contains("\"alloc_bytes\": 0"));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_os_arguments_fail_cleanly_without_panicking() {
        use std::os::unix::ffi::OsStringExt;

        let bad_flag = OsString::from_vec(vec![b'-', b'-', 0xff]);
        let mut out = Vec::new();
        let err = run([bad_flag].into_iter(), &mut out).unwrap_err();
        assert_eq!(err, USAGE);
        assert!(out.is_empty());

        let bad_filter = OsString::from_vec(vec![b'x', 0xff]);
        let err_filter = run(
            [OsString::from("--filter"), bad_filter].into_iter(),
            &mut out,
        )
        .unwrap_err();
        assert!(err_filter.contains("UTF-8"));
        assert!(out.is_empty());
    }
}

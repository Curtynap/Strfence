//! Count allocation requests on the thread that calls the public library.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;

thread_local! {
    static ALLOCATED: Cell<bool> = const { Cell::new(false) };
}

struct ObservedSystem;

fn record_allocation() {
    // A const-initialized Cell needs no allocation and has no destructor.
    let _ = ALLOCATED.try_with(|flag| flag.set(true));
}

// SAFETY: Each operation delegates the caller's original pointer, layout and
// size to System. The observer only sets a thread-local flag.
unsafe impl GlobalAlloc for ObservedSystem {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record_allocation();
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record_allocation();
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record_allocation();
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static SYSTEM: ObservedSystem = ObservedSystem;

fn observe<T>(call: impl FnOnce() -> T) -> (T, bool) {
    ALLOCATED.with(|flag| {
        flag.set(false);
        let result = black_box(call());
        (result, flag.get())
    })
}

#[test]
fn clamping_valid_and_malformed_bytes_makes_no_allocation_request() {
    let (_, observed) = observe(|| vec![black_box(7_u8); black_box(64)]);
    assert!(
        observed,
        "allocator observation must detect an owned buffer"
    );

    let mut large = [b'a'; 8192];
    let cases: &[(&[u8], usize)] = &[
        (b"", 0),
        (b"label", 0),
        (b"label", 5),
        ("a🦀".as_bytes(), 2),
        (&large, usize::MAX),
        (b"\xff", 1),
    ];
    for &(input, cap) in cases {
        let (result, allocated) =
            observe(|| strfence::clamp_utf8(black_box(input), black_box(cap)));
        assert!(!allocated, "input length {}, cap {cap}", input.len());
        assert_eq!(result.is_ok(), std::str::from_utf8(input).is_ok());
    }

    large[8191] = 0xff;
    let (result, allocated) = observe(|| strfence::clamp_utf8(black_box(&large), black_box(0)));
    assert!(!allocated, "late invalid byte at cap zero");
    assert_eq!(result.unwrap_err().valid_up_to(), 8191);
}

#[test]
fn clamping_multibyte_and_one_mib_inputs_makes_no_allocation_request() {
    const ONE_MIB: usize = 1024 * 1024;

    for scalar in ["é", "€", "🦀"] {
        let bytes = scalar.as_bytes();
        for cap in 0..=bytes.len() + 1 {
            let (result, allocated) =
                observe(|| strfence::clamp_utf8(black_box(bytes), black_box(cap)));
            assert!(!allocated, "scalar {scalar:?}, cap {cap}");
            let clamped = result.unwrap();
            assert_eq!(clamped.original_len(), bytes.len());
            assert_eq!(
                clamped.text().len(),
                if cap >= bytes.len() { bytes.len() } else { 0 }
            );
        }
    }

    let ascii_mib = vec![b'x'; ONE_MIB];
    let utf8_2b_mib = "éβ".repeat(ONE_MIB / 4);
    let utf8_3b_mib = "€雪".repeat(ONE_MIB / 6);
    let utf8_4b_mib = "🦀".repeat(ONE_MIB / 4);
    let rustc_block = concat!(
        "error[E0308]: mismatched types in `render_café` (日本語 🦀)\n",
        "  ╭─[src/renderer/utf8_preview.rs:142:17]\n",
        "142 │     let preview: &str = clamp_utf8(input, 4096)?; // 境界: 雪 € β\n",
        "  ╰─ note: diagnostic spans include box-drawing (│─╭╰) and emoji (🦀)\n",
    );
    let mut rustc_mib = Vec::with_capacity(ONE_MIB);
    while rustc_mib.len() + rustc_block.len() <= ONE_MIB {
        rustc_mib.extend_from_slice(rustc_block.as_bytes());
    }
    while rustc_mib.len() < ONE_MIB {
        rustc_mib.push(b'a');
    }
    for (label, data) in [
        ("ascii_1mib", ascii_mib.as_slice()),
        ("utf8_2byte_1mib", utf8_2b_mib.as_bytes()),
        ("utf8_3byte_1mib", utf8_3b_mib.as_bytes()),
        ("utf8_4byte_1mib", utf8_4b_mib.as_bytes()),
        ("utf8_rustc_diag_1mib", rustc_mib.as_slice()),
    ] {
        for cap in [0, 1, 3, 4095, 4096, data.len() - 1, data.len(), usize::MAX] {
            let (result, allocated) =
                observe(|| strfence::clamp_utf8(black_box(data), black_box(cap)));
            assert!(!allocated, "{label} cap {cap}");
            let clamped = result.unwrap();
            assert_eq!(clamped.original_len(), data.len());
            assert!(clamped.text().len() <= cap.min(data.len()));
        }
    }

    let mut invalid_mib = ascii_mib;
    invalid_mib[ONE_MIB - 1] = 0xff;
    for cap in [0, 4096] {
        let (result, allocated) =
            observe(|| strfence::clamp_utf8(black_box(&invalid_mib), black_box(cap)));
        assert!(!allocated, "invalid 1 MiB cap {cap}");
        assert_eq!(result.unwrap_err().valid_up_to(), ONE_MIB - 1);
    }

    // Early invalid byte in 1 MiB ASCII & rustc diagnostic (exercises prefix-first fast exit).
    invalid_mib[64] = 0xff;
    for cap in [0, 4091, 4096] {
        let (result, allocated) =
            observe(|| strfence::clamp_utf8(black_box(&invalid_mib), black_box(cap)));
        assert!(!allocated, "early invalid ASCII 1 MiB cap {cap}");
        assert_eq!(result.unwrap_err().valid_up_to(), 64);
    }

    // Truncated multi-byte sequence right at the prefix/tail split boundary (exercises fallback).
    invalid_mib[64] = b'x';
    invalid_mib[4089] = 0xe2;
    invalid_mib[4090] = 0x82;
    let (result, allocated) =
        observe(|| strfence::clamp_utf8(black_box(&invalid_mib), black_box(4091)));
    assert!(!allocated, "split-truncated 1 MiB cap 4091");
    let err = result.unwrap_err();
    assert_eq!(err.valid_up_to(), 4089);
    assert_eq!(err.error_len(), Some(2));

    let mut invalid_rustc_mib = rustc_mib;
    invalid_rustc_mib[ONE_MIB - 1] = 0xff;
    for cap in [0, 4096] {
        let (result, allocated) =
            observe(|| strfence::clamp_utf8(black_box(&invalid_rustc_mib), black_box(cap)));
        assert!(!allocated, "invalid rustc diag 1 MiB cap {cap}");
        assert_eq!(result.unwrap_err().valid_up_to(), ONE_MIB - 1);
    }

    invalid_rustc_mib[64] = 0xff;
    for cap in [0, 4091, 4096] {
        let (result, allocated) =
            observe(|| strfence::clamp_utf8(black_box(&invalid_rustc_mib), black_box(cap)));
        assert!(!allocated, "early invalid rustc diag 1 MiB cap {cap}");
        assert_eq!(
            result.unwrap_err(),
            std::str::from_utf8(&invalid_rustc_mib).unwrap_err()
        );
    }
}

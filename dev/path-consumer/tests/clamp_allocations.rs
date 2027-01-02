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

#[test]
fn specialized_no_std_apis_make_no_allocation_request() {
    let text = "error: café \"quote\" \x1b[31m \0 日本語 🦀 \u{202e}tail";
    let bytes = text.as_bytes();
    let mut stream_buf = [0_u8; 32];
    let mut json_buf = [0_u8; 64];
    let mut c_buf = [0_u8; 32];
    let mut san_buf = [0_u8; 32];

    let (boundary, allocated) =
        observe(|| strfence::floor_char_boundary(black_box(text), black_box(10)));
    assert!(!allocated);
    assert!(text.is_char_boundary(boundary));

    let (r_str, allocated) = observe(|| strfence::clamp_str(black_box(text), black_box(16)));
    assert!(!allocated);
    assert!(r_str.was_truncated());

    let (r_suf, allocated) =
        observe(|| strfence::clamp_str_for_suffix(black_box(text), black_box(20), black_box(3)));
    assert!(!allocated);
    assert!(r_suf.was_truncated());

    let (utf8_suffix_res, allocated) =
        observe(|| strfence::clamp_utf8_for_suffix(black_box(bytes), black_box(20), black_box(3)));
    assert!(!allocated);
    assert_eq!(utf8_suffix_res.unwrap(), r_suf);

    let (r_chars, allocated) =
        observe(|| strfence::clamp_str_chars(black_box(text), black_box(12)));
    assert!(!allocated);
    assert_eq!(r_chars.text().chars().count(), 12);

    let (utf8_chars, allocated) =
        observe(|| strfence::clamp_utf8_chars(black_box(bytes), black_box(12)));
    assert!(!allocated);
    assert_eq!(utf8_chars.unwrap(), r_chars);

    let (stream_total, allocated) = observe(|| {
        let mut v = strfence::stream::Utf8StreamValidator::new();
        for chunk in black_box(bytes).chunks(3) {
            v.push(chunk).unwrap();
        }
        v.finish().unwrap()
    });
    assert!(!allocated);
    assert_eq!(stream_total, bytes.len() as u64);

    let (stream_len, allocated) = observe(|| {
        let mut clamper = strfence::stream::StreamClamper::new(black_box(&mut stream_buf));
        for chunk in black_box(bytes).chunks(5) {
            clamper.push(chunk).unwrap();
        }
        let res = clamper.finish().unwrap();
        (res.text().len(), res.original_len())
    });
    assert!(!allocated);
    assert_eq!(stream_len.1, bytes.len() as u64);
    assert!(stream_len.0 <= 32);

    let (json_plan, allocated) = observe(|| {
        strfence::json::clamp_str_json_escaped_for_suffix(
            black_box(text),
            black_box(24),
            black_box(3),
        )
    });
    assert!(!allocated);
    assert!(json_plan.escaped_len() + 3 <= 24);

    let (json_utf8_res, allocated) =
        observe(|| strfence::json::clamp_utf8_json_escaped(black_box(bytes), black_box(24)));
    assert!(!allocated);
    assert!(json_utf8_res.unwrap().escaped_len() <= 24);

    let (json_w, allocated) = observe(|| {
        strfence::json::write_json_escaped_into(black_box(&mut json_buf), black_box(text))
    });
    assert!(!allocated);
    assert!(json_w.written_bytes() <= json_buf.len());

    let (c_res, allocated) =
        observe(|| strfence::cstr::clamp_utf8_until_nul(black_box(bytes), black_box(64)));
    assert!(!allocated);
    assert!(!c_res.unwrap().text().contains('\0'));

    let (c_w, allocated) =
        observe(|| strfence::cstr::write_cstr_prefix(black_box(&mut c_buf), black_box(text)));
    assert!(!allocated);
    assert!(c_w.nul_terminated());

    let (san_plan, allocated) = observe(|| {
        strfence::cstr::clamp_utf8_nul_sanitized_for_suffix(
            black_box(bytes),
            black_box(32),
            black_box(3),
        )
    });
    assert!(!allocated);
    assert!(san_plan.unwrap().sanitized_len() + 3 <= 32);

    let (san_w, allocated) = observe(|| {
        strfence::cstr::write_nul_sanitized(black_box(&mut san_buf), black_box(text), true)
    });
    assert!(!allocated);
    assert!(san_w.nul_terminated());

    let (bidi, allocated) = observe(|| strfence::hygiene::first_bidi_control(black_box(text)));
    assert!(!allocated);
    assert_eq!(bidi.map(|(_, ch)| ch), Some('\u{202e}'));

    let (ctrl, allocated) =
        observe(|| strfence::hygiene::first_unsafe_display_control(black_box(text)));
    assert!(!allocated);
    assert_eq!(ctrl.map(|(_, ch)| ch), Some('\x1b'));
}

#[test]
fn cstr_until_nul_planners_and_suffix_writes_make_no_allocation_request() {
    const CAP: usize = 24;
    const SUFFIX_BYTES: usize = 3;

    // NUL-free and longer than `CAP`, so the byte cap truncates every plan below and the
    // suffix reservation (the re-plan and the suffix-applying write) really runs.
    let text = "error: café \"quote\" \x1b[31m 日本語 🦀 \u{202e}tail";
    let bytes = text.as_bytes();
    assert!(!bytes.contains(&0));
    assert!(bytes.len() > CAP);
    let mut c_buf = [0xAA_u8; CAP + 1];

    // The plain planners, `&str` and bytes alike.
    let (str_plan, allocated) =
        observe(|| strfence::cstr::clamp_str_until_nul_plan(black_box(text), black_box(CAP)));
    assert!(!allocated);
    assert!(str_plan.was_truncated() && !str_plan.stopped_at_nul());
    assert!(str_plan.text().len() <= CAP);
    assert_eq!(str_plan.original_len(), bytes.len());
    assert_eq!(
        str_plan.dropped_bytes(),
        bytes.len() - str_plan.text().len()
    );
    let (utf8_plan, allocated) =
        observe(|| strfence::cstr::clamp_utf8_until_nul_plan(black_box(bytes), black_box(CAP)));
    assert!(!allocated);
    assert_eq!(utf8_plan.unwrap(), str_plan);

    // The suffix planners: a capacity truncation reserves `SUFFIX_BYTES` of the cap.
    let (str_suffix_plan, allocated) = observe(|| {
        strfence::cstr::clamp_str_until_nul_for_suffix(
            black_box(text),
            black_box(CAP),
            black_box(SUFFIX_BYTES),
        )
    });
    assert!(!allocated);
    assert!(str_suffix_plan.was_truncated() && !str_suffix_plan.stopped_at_nul());
    assert!(str_suffix_plan.text().len() + SUFFIX_BYTES <= CAP);
    assert!(str_suffix_plan.text().len() < str_plan.text().len());
    let (utf8_suffix_plan, allocated) = observe(|| {
        strfence::cstr::clamp_utf8_until_nul_for_suffix(
            black_box(bytes),
            black_box(CAP),
            black_box(SUFFIX_BYTES),
        )
    });
    assert!(!allocated);
    assert_eq!(utf8_suffix_plan.unwrap(), str_suffix_plan);

    // The suffix-applying write: the payload cap is `CAP`, so the marker is reserved.
    let (c_suffix_w, allocated) = observe(|| {
        strfence::cstr::write_cstr_prefix_for_suffix(black_box(&mut c_buf), black_box(text), "...")
    });
    assert!(!allocated);
    assert!(c_suffix_w.nul_terminated());
    assert!(c_suffix_w.suffix_applied());
    assert_eq!(
        c_suffix_w.retained_prefix_bytes(),
        str_suffix_plan.text().len()
    );
    assert_eq!(
        c_suffix_w.written_bytes(),
        c_suffix_w.retained_prefix_bytes() + SUFFIX_BYTES
    );
    assert!(c_suffix_w.written_bytes() < c_buf.len());
    assert_eq!(
        c_suffix_w.dropped_bytes(),
        bytes.len() - str_suffix_plan.text().len()
    );
    assert_eq!(
        &c_buf[..c_suffix_w.retained_prefix_bytes()],
        str_suffix_plan.text().as_bytes()
    );
    assert_eq!(
        &c_buf[c_suffix_w.retained_prefix_bytes()..c_suffix_w.written_bytes()],
        b"..."
    );
    assert_eq!(c_buf[c_suffix_w.written_bytes()], 0);

    // The NUL-stop branch: an interior `\0` within the cap keeps the whole NUL-fenced
    // prefix, so no room is reserved, in the planners and in the write alike.
    let nul_text = "error: café \0\"quote\" \x1b[31m 日本語 🦀 \u{202e}tail";
    let (nul_plan, allocated) =
        observe(|| strfence::cstr::clamp_str_until_nul_plan(black_box(nul_text), black_box(CAP)));
    assert!(!allocated);
    assert!(nul_plan.was_truncated() && nul_plan.stopped_at_nul());
    assert_eq!(nul_plan.text(), "error: café ");
    let (nul_suffix_plan, allocated) = observe(|| {
        strfence::cstr::clamp_str_until_nul_for_suffix(
            black_box(nul_text),
            black_box(CAP),
            black_box(SUFFIX_BYTES),
        )
    });
    assert!(!allocated);
    assert_eq!(nul_suffix_plan, nul_plan);
    let (c_nul_w, allocated) = observe(|| {
        strfence::cstr::write_cstr_prefix_for_suffix(
            black_box(&mut c_buf),
            black_box(nul_text),
            "...",
        )
    });
    assert!(!allocated);
    assert!(c_nul_w.nul_terminated() && c_nul_w.truncated_at_nul());
    assert!(!c_nul_w.suffix_applied());
    assert_eq!(c_nul_w.written_bytes(), c_nul_w.retained_prefix_bytes());
    assert_eq!(&c_buf[..c_nul_w.written_bytes()], b"error: caf\xC3\xA9 ");
    assert_eq!(c_buf[c_nul_w.written_bytes()], 0);
}

#[test]
fn cstr_suffix_writers_make_no_allocation_request() {
    use core::fmt::Write as _;

    const ONE_MIB: usize = 1024 * 1024;
    let mib_text = "a".repeat(ONE_MIB);

    // 4c. BoundedCStrWriter::until_nul_with_suffix (multi-call, reservation, 1 MiB feed)
    // Payload cap 23, "..." reserves 3 once the 1 MiB feed overflows: 20 payload bytes
    // ("café tail" + 10 filler) + "...".
    let expected_suf = format!("café tail{}...", "a".repeat(10));
    let mut suf_buf = [0xAA_u8; 24];
    let ((suf_written, suf_retained, suf_orig), allocated) = observe(|| {
        let mut w = strfence::stream_encode::BoundedCStrWriter::until_nul_with_suffix(
            black_box(&mut suf_buf),
            "...",
        );
        write!(w, "café tail").unwrap();
        w.write_str("").unwrap();
        w.write_str(black_box(mib_text.as_str())).unwrap();
        let res = w.finish();
        assert_eq!(res.text(), expected_suf);
        assert_eq!(res.bytes_with_nul(), b"caf\xC3\xA9 tailaaaaaaaaaa...\0");
        assert!(res.nul_terminated());
        assert!(res.was_truncated());
        assert!(res.suffix_applied());
        assert!(!res.had_nul());
        (
            res.written_bytes(),
            res.retained_raw_bytes(),
            res.original_len(),
        )
    });
    assert!(!allocated);
    assert_eq!(suf_written, 23);
    assert_eq!(suf_retained, 20);
    assert_eq!(suf_orig, "café tail".len() + ONE_MIB);

    // 4d. BoundedCStrWriter::nul_sanitized_with_suffix (U+FFFD never split by the
    // reservation): 4 raw bytes become 8 payload bytes, then 12 filler bytes fill the
    // 20 reserved payload bytes before "...".
    let expected_san_suf = format!("a\u{FFFD}\u{FFFD}b{}...", "a".repeat(12));
    let mut san_suf_buf = [0xAA_u8; 24];
    let ((san_suf_written, san_suf_retained), allocated) = observe(|| {
        let mut w = strfence::stream_encode::BoundedCStrWriter::nul_sanitized_with_suffix(
            black_box(&mut san_suf_buf),
            "...",
        );
        write!(w, "a\0\0b").unwrap();
        w.write_str(black_box(mib_text.as_str())).unwrap();
        let res = w.finish();
        assert_eq!(res.text(), expected_san_suf);
        assert!(res.suffix_applied());
        assert!(res.had_nul());
        (res.written_bytes(), res.retained_raw_bytes())
    });
    assert!(!allocated);
    assert_eq!(san_suf_written, 23);
    assert_eq!(san_suf_retained, 16);
}

#[test]
fn char_suffix_and_line_spoofing_hygiene_apis_make_no_allocation_request() {
    let text = "error: café \"quote\" \x1b[31m \0 日本語 🦀 \u{202e}tail";

    let (fit, allocated) = observe(|| {
        strfence::clamp_str_chars_for_suffix(black_box(text), black_box(1024), black_box(3))
    });
    assert!(!allocated);
    assert!(!fit.was_truncated());
    assert_eq!(fit.text(), text);

    let (cut, allocated) = observe(|| {
        strfence::clamp_str_chars_for_suffix(black_box(text), black_box(12), black_box(3))
    });
    assert!(!allocated);
    assert!(cut.was_truncated());
    assert_eq!(cut.text().chars().count(), 9);

    let (over, allocated) = observe(|| {
        strfence::clamp_str_chars_for_suffix(black_box(text), black_box(2), black_box(5))
    });
    assert!(!allocated);
    assert!(over.was_truncated());
    assert_eq!(over.text(), "");

    let spoofed = "café\u{2028}line\rFAKE";
    let (line_sep, allocated) =
        observe(|| strfence::hygiene::first_line_separator_control(black_box(spoofed)));
    assert!(!allocated);
    assert_eq!(line_sep, Some(("café".len(), '\u{2028}')));

    let (has_line_sep, allocated) =
        observe(|| strfence::hygiene::contains_line_separator_control(black_box(spoofed)));
    assert!(!allocated);
    assert!(has_line_sep);

    let (bare_cr, allocated) = observe(|| strfence::hygiene::first_bare_cr(black_box(spoofed)));
    assert!(!allocated);
    assert_eq!(bare_cr, Some("café\u{2028}line".len()));

    let (has_bare_cr, allocated) =
        observe(|| strfence::hygiene::contains_bare_cr(black_box(spoofed)));
    assert!(!allocated);
    assert!(has_bare_cr);
}

#[test]
fn truncation_and_chunking_borrow_or_use_fixed_storage() {
    use strfence::stream::StreamChunker;

    let text = "a🦀éλ中".repeat(100_000);
    let input = black_box(text.as_str());
    let mut buf = [0; 17];
    let (count, allocated) = observe(|| {
        let preview = strfence::truncate_str(input, 7);
        assert_eq!(
            preview,
            strfence::truncate_utf8(input.as_bytes(), 7).unwrap()
        );
        assert_eq!(preview.text().as_ptr(), input.as_ptr());
        let mut chunks = strfence::chunk_str(input, buf.len()).unwrap();
        let mut raw = strfence::chunk_utf8(input.as_bytes(), buf.len()).unwrap();
        let mut stream = StreamChunker::new(&mut buf).unwrap();
        let mut count = 0;
        let mut receive = |part: &str| {
            let from_str = chunks.next().unwrap();
            let from_bytes = raw.next().unwrap();
            assert_eq!(part, from_str);
            assert_eq!(part, from_bytes);
            assert_eq!(from_str.as_ptr(), input[count..].as_ptr());
            assert_eq!(from_bytes.as_ptr(), from_str.as_ptr());
            count += part.len();
        };
        for read in input.as_bytes().chunks(113) {
            stream.push(read, &mut receive).unwrap();
        }
        stream.finish(receive).unwrap();
        assert_eq!(chunks.next(), None);
        assert_eq!(raw.next(), None);
        count
    });
    assert!(!allocated);
    assert_eq!(count, text.len());
}

#[test]
fn chunking_errors_flush_and_recovery_do_not_allocate() {
    use strfence::stream::StreamChunker;

    let ((), allocated) = observe(|| {
        assert!(strfence::chunk_str(black_box("x🦀"), 3).is_err());
        assert!(strfence::chunk_str(black_box(""), 0).is_err());
        assert!(strfence::chunk_utf8(black_box(b"abc\xff"), 2).is_err());
        assert!(StreamChunker::new(&mut [0; 3]).is_err());
        let mut buf = [0; 4];
        let mut stream = StreamChunker::new(&mut buf).unwrap();
        stream
            .push(black_box(b"ab\xc3"), |_| unreachable!())
            .unwrap();
        stream.flush(|part| assert_eq!(part, "ab")).unwrap();
        assert!(
            stream
                .push(black_box(b"\xa9\xff"), |_| unreachable!())
                .is_err()
        );
        assert_eq!(stream.recover(), Some("é"));
        assert_eq!(stream.recover(), None);
    });
    assert!(!allocated);
}

#[test]
fn utf16_apis_make_no_allocation_request() {
    let text = "error: café 日本語 🦀 tail";
    let bytes = text.as_bytes();

    let (units, allocated) = observe(|| strfence::utf16::utf16_len(black_box(text)));
    assert!(!allocated);
    assert_eq!(units, text.encode_utf16().count());

    let (clamped, allocated) =
        observe(|| strfence::utf16::clamp_str_utf16(black_box("a🦀b"), black_box(2)));
    assert!(!allocated);
    assert_eq!(clamped.text(), "a");
    assert_eq!(clamped.utf16_len(), 1);
    assert!(clamped.was_truncated());

    let (cjk, allocated) = observe(|| {
        strfence::utf16::clamp_str_utf16_for_suffix(
            black_box("日本語!"),
            black_box(3),
            black_box(1),
        )
    });
    assert!(!allocated);
    assert_eq!(cjk.text(), "日本");
    assert_eq!(cjk.utf16_len(), 2);
    assert!(cjk.was_truncated());

    let (over_suffix, allocated) = observe(|| {
        strfence::utf16::clamp_str_utf16_for_suffix(black_box(text), black_box(2), black_box(5))
    });
    assert!(!allocated);
    assert_eq!(over_suffix.text(), "");
    assert_eq!(over_suffix.utf16_len(), 0);
    assert!(over_suffix.was_truncated());

    let (utf8_res, allocated) =
        observe(|| strfence::utf16::clamp_utf8_utf16(black_box(bytes), black_box(18)));
    assert!(!allocated);
    let utf8_ok = utf8_res.unwrap();
    assert!(utf8_ok.utf16_len() <= 18);
    assert_eq!(utf8_ok.original_len(), bytes.len());

    let (utf8_suf, allocated) = observe(|| {
        strfence::utf16::clamp_utf8_utf16_for_suffix(black_box(bytes), black_box(18), black_box(3))
    });
    assert!(!allocated);
    let utf8_suf_ok = utf8_suf.unwrap();
    assert!(utf8_suf_ok.was_truncated());
    assert!(utf8_suf_ok.utf16_len() + 3 <= 18);

    let mut invalid = [b'a'; 8192];
    invalid[8191] = 0xff;
    let (utf8_err, allocated) =
        observe(|| strfence::utf16::clamp_utf8_utf16(black_box(&invalid), black_box(16)));
    assert!(!allocated);
    assert_eq!(utf8_err.unwrap_err().valid_up_to(), 8191);
}

#[test]
fn bounded_writer_apis_make_no_allocation_request() {
    use core::fmt::Write as _;

    let mut buf = [0_u8; 7];
    let ((written_bytes, retained, orig, truncated, suffix_applied), allocated) = observe(|| {
        let mut writer = strfence::writer::BoundedWriter::with_suffix(black_box(&mut buf), "...");
        write!(writer, "café").unwrap();
        write!(writer, " world").unwrap();
        let res = writer.finish();
        assert_eq!(res.text(), "caf...");
        (
            res.written_bytes(),
            res.retained_prefix_bytes(),
            res.original_len(),
            res.was_truncated(),
            res.suffix_applied(),
        )
    });
    assert!(!allocated);
    assert_eq!(written_bytes, 6);
    assert_eq!(retained, 3);
    assert_eq!(orig, 11);
    assert!(truncated);
    assert!(suffix_applied);

    let mut exact_buf = [0_u8; 7];
    let (exact_truncated, allocated) = observe(|| {
        let mut writer =
            strfence::writer::BoundedWriter::with_suffix(black_box(&mut exact_buf), "...");
        write!(writer, "aé🦀").unwrap();
        writer.write_str("").unwrap();
        let res = writer.finish();
        assert_eq!(res.text(), "aé🦀");
        assert!(!res.suffix_applied());
        res.was_truncated()
    });
    assert!(!allocated);
    assert!(!exact_truncated);

    let mut tiny_buf = [0_u8; 2];
    let (tiny_len, allocated) = observe(|| {
        let mut writer =
            strfence::writer::BoundedWriter::with_suffix(black_box(&mut tiny_buf), "...");
        write!(writer, "hello").unwrap();
        let res = writer.finish();
        assert_eq!(res.text(), "");
        assert!(res.was_truncated());
        assert!(!res.suffix_applied());
        res.written_bytes()
    });
    assert!(!allocated);
    assert_eq!(tiny_len, 0);

    let mut empty_buf = [0_u8; 0];
    let (empty_orig, allocated) = observe(|| {
        let mut writer = strfence::writer::BoundedWriter::new(black_box(&mut empty_buf));
        write!(writer, "🦀").unwrap();
        let res = writer.finish();
        assert_eq!(res.text(), "");
        assert!(res.was_truncated());
        res.original_len()
    });
    assert!(!allocated);
    assert_eq!(empty_orig, 4);
}

#[test]
fn url_apis_make_no_allocation_request() {
    const ONE_MIB: usize = 1024 * 1024;
    let text = "café 100%~_-. 日本語 🦀";
    let bytes = text.as_bytes();
    let mut dst = [0_u8; 24];
    let mut fmt_buf = [0_u8; 64];

    let (enc_len, allocated) = observe(|| strfence::url::percent_encoded_len(black_box(text)));
    assert!(!allocated);
    assert!(enc_len > text.len());

    let (clamped, allocated) =
        observe(|| strfence::url::clamp_str_percent_encoded(black_box("aé"), black_box(6)));
    assert!(!allocated);
    assert_eq!(clamped.text(), "a");
    assert_eq!(clamped.encoded_len(), 1);
    assert!(clamped.was_truncated());

    let (fit_suf, allocated) = observe(|| {
        strfence::url::clamp_str_percent_encoded_for_suffix(black_box("a b"), black_box(5), 3)
    });
    assert!(!allocated);
    assert_eq!(fit_suf.text(), "a b");
    assert!(!fit_suf.was_truncated());

    let (cut_suf, allocated) = observe(|| {
        strfence::url::clamp_str_percent_encoded_for_suffix(black_box(text), black_box(16), 3)
    });
    assert!(!allocated);
    assert!(cut_suf.was_truncated());
    assert!(cut_suf.encoded_len() + 3 <= 16);

    let (over_suf, allocated) = observe(|| {
        strfence::url::clamp_str_percent_encoded_for_suffix(black_box(text), black_box(2), 5)
    });
    assert!(!allocated);
    assert_eq!(over_suf.text(), "");
    assert!(over_suf.was_truncated());

    let (written_fmt, allocated) = observe(|| {
        let mut w = strfence::writer::BoundedWriter::new(black_box(&mut fmt_buf));
        strfence::url::write_percent_encoded(&mut w, black_box("café 100%")).unwrap();
        let res = w.finish();
        assert_eq!(res.text(), "caf%C3%A9%20100%25");
        res.written_bytes()
    });
    assert!(!allocated);
    assert_eq!(written_fmt, 18);

    let (written_into, allocated) =
        observe(|| strfence::url::write_percent_encoded_into(black_box(&mut dst), black_box(text)));
    assert!(!allocated);
    assert!(written_into.written_bytes() <= dst.len());

    let (empty_into, allocated) =
        observe(|| strfence::url::write_percent_encoded_into(&mut [], black_box(text)));
    assert!(!allocated);
    assert_eq!(empty_into.written_bytes(), 0);
    assert!(empty_into.was_truncated());

    let (utf8_ok, allocated) =
        observe(|| strfence::url::clamp_utf8_percent_encoded(black_box(bytes), black_box(16)));
    assert!(!allocated);
    assert!(utf8_ok.unwrap().encoded_len() <= 16);

    let mut mib = vec![b'a'; ONE_MIB];
    let (valid_mib, allocated) = observe(|| {
        strfence::url::clamp_utf8_percent_encoded_for_suffix(black_box(&mib), black_box(4096), 3)
    });
    assert!(!allocated);
    let valid_mib = valid_mib.unwrap();
    assert_eq!(valid_mib.original_len(), ONE_MIB);
    assert_eq!(valid_mib.encoded_len(), 4093);

    mib[ONE_MIB - 1] = 0xff;
    for cap in [0, 16, 4096] {
        let (err, allocated) =
            observe(|| strfence::url::clamp_utf8_percent_encoded(black_box(&mib), black_box(cap)));
        assert!(!allocated, "url 1 MiB tail invalid cap {cap}");
        assert_eq!(err.unwrap_err().valid_up_to(), ONE_MIB - 1);
    }

    mib[64] = 0xff;
    let (early_err, allocated) = observe(|| {
        strfence::url::clamp_utf8_percent_encoded_for_suffix(black_box(&mib), black_box(4096), 3)
    });
    assert!(!allocated);
    assert_eq!(early_err.unwrap_err().valid_up_to(), 64);
}

#[test]
fn xml_apis_make_no_allocation_request() {
    const ONE_MIB: usize = 1024 * 1024;
    let text = "<tag attr=\"a&'b'\">café 🦀</tag>";
    let bytes = text.as_bytes();
    let mut dst = [0_u8; 24];
    let mut fmt_buf = [0_u8; 96];

    let (esc_len, allocated) = observe(|| strfence::xml::xml_escaped_len(black_box(text)));
    assert!(!allocated);
    assert!(esc_len > text.len());

    let (clamped, allocated) =
        observe(|| strfence::xml::clamp_str_xml_escaped(black_box("a&b"), black_box(5)));
    assert!(!allocated);
    assert_eq!(clamped.text(), "a");
    assert_eq!(clamped.escaped_len(), 1);
    assert!(clamped.was_truncated());

    let (fit_suf, allocated) = observe(|| {
        strfence::xml::clamp_str_xml_escaped_for_suffix(black_box("a<b"), black_box(6), 3)
    });
    assert!(!allocated);
    assert_eq!(fit_suf.text(), "a<b");
    assert!(!fit_suf.was_truncated());

    let (cut_suf, allocated) = observe(|| {
        strfence::xml::clamp_str_xml_escaped_for_suffix(black_box(text), black_box(16), 3)
    });
    assert!(!allocated);
    assert!(cut_suf.was_truncated());
    assert!(cut_suf.escaped_len() + 3 <= 16);

    let (over_suf, allocated) = observe(|| {
        strfence::xml::clamp_str_xml_escaped_for_suffix(black_box(text), black_box(2), 5)
    });
    assert!(!allocated);
    assert_eq!(over_suf.text(), "");
    assert!(over_suf.was_truncated());

    let (written_fmt, allocated) = observe(|| {
        let mut w = strfence::writer::BoundedWriter::new(black_box(&mut fmt_buf));
        strfence::xml::write_xml_escaped(&mut w, black_box("<a&\"'b>")).unwrap();
        let res = w.finish();
        assert_eq!(res.text(), "&lt;a&amp;&quot;&#39;b&gt;");
        res.written_bytes()
    });
    assert!(!allocated);
    assert_eq!(written_fmt, 26);

    let (written_into, allocated) =
        observe(|| strfence::xml::write_xml_escaped_into(black_box(&mut dst), black_box(text)));
    assert!(!allocated);
    assert!(written_into.written_bytes() <= dst.len());

    let (empty_into, allocated) =
        observe(|| strfence::xml::write_xml_escaped_into(&mut [], black_box(text)));
    assert!(!allocated);
    assert_eq!(empty_into.written_bytes(), 0);
    assert!(empty_into.was_truncated());

    let (utf8_ok, allocated) =
        observe(|| strfence::xml::clamp_utf8_xml_escaped(black_box(bytes), black_box(16)));
    assert!(!allocated);
    assert!(utf8_ok.unwrap().escaped_len() <= 16);

    let mut mib = vec![b'a'; ONE_MIB];
    let (valid_mib, allocated) = observe(|| {
        strfence::xml::clamp_utf8_xml_escaped_for_suffix(black_box(&mib), black_box(4096), 3)
    });
    assert!(!allocated);
    let valid_mib = valid_mib.unwrap();
    assert_eq!(valid_mib.original_len(), ONE_MIB);
    assert_eq!(valid_mib.escaped_len(), 4093);

    mib[ONE_MIB - 1] = 0xff;
    for cap in [0, 16, 4096] {
        let (err, allocated) =
            observe(|| strfence::xml::clamp_utf8_xml_escaped(black_box(&mib), black_box(cap)));
        assert!(!allocated, "xml 1 MiB tail invalid cap {cap}");
        assert_eq!(err.unwrap_err().valid_up_to(), ONE_MIB - 1);
    }

    mib[64] = 0xff;
    let (early_err, allocated) = observe(|| {
        strfence::xml::clamp_utf8_xml_escaped_for_suffix(black_box(&mib), black_box(4096), 3)
    });
    assert!(!allocated);
    assert_eq!(early_err.unwrap_err().valid_up_to(), 64);
}

fn check_preview_one_mib_tails() {
    const ONE_MIB: usize = 1024 * 1024;
    let mut mib = vec![b'a'; ONE_MIB];
    mib[4000] = b'\r';
    mib[4001] = b'\n';
    mib[4050] = b' ';

    let (valid_lines, allocated) = observe(|| {
        strfence::preview::clamp_utf8_lines_for_suffix(black_box(&mib), black_box(4096), 3)
    });
    assert!(!allocated);
    let valid_lines = valid_lines.unwrap();
    assert_eq!(valid_lines.original_len(), ONE_MIB);
    assert_eq!(valid_lines.text().len(), 4000);

    let (valid_words, allocated) = observe(|| {
        strfence::preview::clamp_utf8_words_for_suffix(black_box(&mib), black_box(4096), 3)
    });
    assert!(!allocated);
    let valid_words = valid_words.unwrap();
    assert_eq!(valid_words.original_len(), ONE_MIB);
    assert_eq!(valid_words.text().len(), 4050);

    let (valid_max_lines, allocated) = observe(|| {
        strfence::preview::clamp_utf8_max_lines(black_box(&mib), black_box(1), black_box(4096))
    });
    assert!(!allocated);
    assert_eq!(valid_max_lines.unwrap().text().len(), 4000);

    let (valid_max_lines_suf, allocated) = observe(|| {
        strfence::preview::clamp_utf8_max_lines_for_suffix(
            black_box(&mib),
            black_box(2),
            black_box(4096),
            3,
        )
    });
    assert!(!allocated);
    assert_eq!(valid_max_lines_suf.unwrap().text().len(), 4000);

    mib[ONE_MIB - 1] = 0xff;
    for cap in [0, 16, 4096] {
        let (lines_err, allocated) =
            observe(|| strfence::preview::clamp_utf8_lines(black_box(&mib), black_box(cap)));
        assert!(!allocated, "preview lines 1 MiB tail invalid cap {cap}");
        assert_eq!(lines_err.unwrap_err().valid_up_to(), ONE_MIB - 1);

        let (bounded_err, allocated) = observe(|| {
            strfence::preview::clamp_utf8_max_lines(black_box(&mib), black_box(2), black_box(cap))
        });
        assert!(!allocated, "preview max_lines 1 MiB tail invalid cap {cap}");
        assert_eq!(bounded_err.unwrap_err().valid_up_to(), ONE_MIB - 1);

        let (suffix_err, allocated) = observe(|| {
            strfence::preview::clamp_utf8_max_lines_for_suffix(
                black_box(&mib),
                black_box(2),
                black_box(cap),
                3,
            )
        });
        assert!(
            !allocated,
            "preview max_lines suffix 1 MiB tail invalid cap {cap}"
        );
        assert_eq!(suffix_err.unwrap_err().valid_up_to(), ONE_MIB - 1);

        let (words_err, allocated) =
            observe(|| strfence::preview::clamp_utf8_words(black_box(&mib), black_box(cap)));
        assert!(!allocated, "preview words 1 MiB tail invalid cap {cap}");
        assert_eq!(words_err.unwrap_err().valid_up_to(), ONE_MIB - 1);
    }

    mib[64] = 0xff;
    let (early_lines, allocated) = observe(|| {
        strfence::preview::clamp_utf8_lines_for_suffix(black_box(&mib), black_box(4096), 3)
    });
    assert!(!allocated);
    assert_eq!(early_lines.unwrap_err().valid_up_to(), 64);

    let (early_words, allocated) = observe(|| {
        strfence::preview::clamp_utf8_words_for_suffix(black_box(&mib), black_box(4096), 3)
    });
    assert!(!allocated);
    assert_eq!(early_words.unwrap_err().valid_up_to(), 64);
}

fn check_preview_max_lines_for_suffix(text: &str) {
    let (str_res, allocated) = observe(|| {
        strfence::preview::clamp_str_max_lines_for_suffix(
            black_box(text),
            black_box(2),
            black_box(24),
            black_box(3),
        )
    });
    assert!(!allocated);
    assert!(str_res.was_truncated());
    assert!(str_res.text().len() + 3 <= 24);

    let (utf8_res, allocated) = observe(|| {
        strfence::preview::clamp_utf8_max_lines_for_suffix(
            black_box(text.as_bytes()),
            black_box(2),
            black_box(24),
            black_box(3),
        )
    });
    assert!(!allocated);
    assert_eq!(utf8_res.unwrap(), str_res);
}

#[test]
fn preview_apis_make_no_allocation_request() {
    let text = "line one café\r\nline two\u{00A0}日本語 🦀\nline three";
    let bytes = text.as_bytes();

    let (lines, allocated) =
        observe(|| strfence::preview::clamp_str_lines(black_box(text), black_box(20)));
    assert!(!allocated);
    assert_eq!(lines.text(), "line one café");
    assert!(lines.was_truncated());

    let (lines_suf, allocated) = observe(|| {
        strfence::preview::clamp_str_lines_for_suffix(black_box(text), black_box(24), black_box(4))
    });
    assert!(!allocated);
    assert!(lines_suf.was_truncated());
    assert!(lines_suf.text().len() + 4 <= 24);

    let (max_lines, allocated) = observe(|| {
        strfence::preview::clamp_str_max_lines(black_box(text), black_box(2), black_box(128))
    });
    assert!(!allocated);
    assert!(max_lines.was_truncated());
    assert_eq!(max_lines.text().lines().count(), 2);

    let (words, allocated) =
        observe(|| strfence::preview::clamp_str_words(black_box(text), black_box(24)));
    assert!(!allocated);
    assert!(words.was_truncated());
    assert!(words.text().len() <= 24);

    let (words_suf, allocated) = observe(|| {
        strfence::preview::clamp_str_words_for_suffix(black_box(text), black_box(24), black_box(3))
    });
    assert!(!allocated);
    assert!(words_suf.was_truncated());
    assert!(words_suf.text().len() + 3 <= 24);

    let (utf8_lines, allocated) =
        observe(|| strfence::preview::clamp_utf8_lines(black_box(bytes), black_box(20)));
    assert!(!allocated);
    assert_eq!(utf8_lines.unwrap(), lines);

    let (utf8_lines_suf, allocated) = observe(|| {
        strfence::preview::clamp_utf8_lines_for_suffix(
            black_box(bytes),
            black_box(24),
            black_box(4),
        )
    });
    assert!(!allocated);
    assert_eq!(utf8_lines_suf.unwrap(), lines_suf);

    let (utf8_max_lines, allocated) = observe(|| {
        strfence::preview::clamp_utf8_max_lines(black_box(bytes), black_box(2), black_box(128))
    });
    assert!(!allocated);
    assert_eq!(utf8_max_lines.unwrap(), max_lines);

    let (utf8_words, allocated) =
        observe(|| strfence::preview::clamp_utf8_words(black_box(bytes), black_box(24)));
    assert!(!allocated);
    assert_eq!(utf8_words.unwrap(), words);

    let (utf8_words_suf, allocated) = observe(|| {
        strfence::preview::clamp_utf8_words_for_suffix(
            black_box(bytes),
            black_box(24),
            black_box(3),
        )
    });
    assert!(!allocated);
    assert_eq!(utf8_words_suf.unwrap(), words_suf);

    check_preview_max_lines_for_suffix(text);
    check_preview_one_mib_tails();
}

/// Renders every chunk of `input` into `dst`, and returns how many there are.
fn render_markdown_chunks(input: &[u8], dst: &mut [u8]) -> usize {
    let chunks = strfence::markdown::chunk_utf8_markdown(input, dst.len()).unwrap();
    chunks.map(|chunk| chunk.write_into(dst).unwrap()).count()
}

#[test]
fn markdown_apis_make_no_allocation_request() {
    use core::fmt::Write as _;
    use strfence::markdown;

    let text = "Steps:\n\n1. Run this:\n\n   ```sh\n   cargo fmt --check\n   cargo test\n   ```\n\n\
        > ~~~\n> quoted code\n> ~~~\n\nA last paragraph.\n";
    let mut dst = [0_u8; 64];
    let (piece, allocated) = observe(|| {
        let piece =
            markdown::clamp_str_markdown_for_suffix(black_box(text), black_box(64), black_box(4));
        assert!(piece.write_into(&mut dst).is_some());
        piece
    });
    assert!(!allocated);
    assert!(piece.closes_fence());

    let (shown, allocated) = observe(|| {
        let mut w = strfence::writer::BoundedWriter::new(&mut dst);
        for segment in markdown::markdown_segments(black_box(text)) {
            if let markdown::MarkdownSegment::Code(block) = segment {
                black_box(block.language(&[("rust", 1)]));
                black_box(block.lines().map(|line| line.text().len()).sum::<usize>());
            }
        }
        for chunk in markdown::chunk_str_markdown(black_box(text), black_box(64)).unwrap() {
            write!(w, "{chunk}").unwrap();
        }
        w.finish().original_len()
    });
    assert!(!allocated);
    assert!(shown > text.len(), "a split block is closed and reopened");

    let (errors, allocated) = observe(|| {
        [
            markdown::chunk_utf8_markdown(black_box(b"a\xff"), black_box(0)).is_err(),
            markdown::chunk_utf8_markdown(black_box(b"a\xff"), black_box(1)).is_err(),
            markdown::chunk_str_markdown(black_box(text), black_box(8)).is_err(),
        ]
    });
    assert!(!allocated);
    assert_eq!(errors, [true; 3]);

    let mut large = text.repeat(1024 * 1024 / text.len() + 1).into_bytes();
    let (piece, allocated) =
        observe(|| markdown::clamp_utf8_markdown(black_box(&large), black_box(4096)));
    assert!(!allocated);
    assert!(piece.unwrap().rendered_len() > 2048);
    let (count, allocated) = observe(|| render_markdown_chunks(black_box(&large), &mut dst));
    assert!(!allocated);
    assert!(count > large.len() / 64);

    let last = large.len() - 1;
    large[last] = 0xff;
    let (error, allocated) =
        observe(|| markdown::clamp_utf8_markdown(black_box(&large), black_box(64)));
    assert!(!allocated, "a bad last byte");
    assert_eq!(error.unwrap_err().valid_up_to(), last);
}

#[test]
fn csv_apis_make_no_allocation_request() {
    const ONE_MIB: usize = 1024 * 1024;
    let text = "say \"café\", line1\r\n日本語 🦀";
    let bytes = text.as_bytes();
    let mut dst = [0_u8; 24];
    let mut fmt_buf = [0_u8; 96];

    let (needs_q, allocated) = observe(|| strfence::csv::needs_csv_quoting(black_box(text)));
    assert!(!allocated);
    assert!(needs_q);

    let (enc_len, allocated) = observe(|| strfence::csv::csv_field_len(black_box(text)));
    assert!(!allocated);
    assert!(enc_len > text.len());

    let (clamped, allocated) =
        observe(|| strfence::csv::clamp_str_csv_field(black_box("a,b"), black_box(3)));
    assert!(!allocated);
    assert_eq!(clamped.text(), "a");
    assert_eq!(clamped.encoded_len(), 1);
    assert!(!clamped.needs_quoting());
    assert!(clamped.was_truncated());

    let (fit_suf, allocated) = observe(|| {
        strfence::csv::clamp_str_csv_field_for_suffix(black_box("a,b"), black_box(5), 3)
    });
    assert!(!allocated);
    assert_eq!(fit_suf.text(), "a,b");
    assert!(!fit_suf.was_truncated());

    let (cut_suf, allocated) = observe(|| {
        strfence::csv::clamp_str_csv_field_for_suffix(black_box(text), black_box(16), 3)
    });
    assert!(!allocated);
    assert!(cut_suf.was_truncated());
    assert!(cut_suf.encoded_len() + 3 <= 16);

    let (over_suf, allocated) =
        observe(|| strfence::csv::clamp_str_csv_field_for_suffix(black_box(text), black_box(2), 5));
    assert!(!allocated);
    assert_eq!(over_suf.text(), "");
    assert!(over_suf.was_truncated());

    let (written_fmt, allocated) = observe(|| {
        let mut w = strfence::writer::BoundedWriter::new(black_box(&mut fmt_buf));
        strfence::csv::write_csv_field(&mut w, black_box("a,\"b\"")).unwrap();
        let res = w.finish();
        assert_eq!(res.text(), "\"a,\"\"b\"\"\"");
        res.written_bytes()
    });
    assert!(!allocated);
    assert_eq!(written_fmt, 9);

    let (written_into, allocated) =
        observe(|| strfence::csv::write_csv_field_into(black_box(&mut dst), black_box(text)));
    assert!(!allocated);
    assert!(written_into.written_bytes() <= dst.len());

    let (empty_into, allocated) =
        observe(|| strfence::csv::write_csv_field_into(&mut [], black_box(text)));
    assert!(!allocated);
    assert_eq!(empty_into.written_bytes(), 0);
    assert!(empty_into.was_truncated());

    let (utf8_ok, allocated) =
        observe(|| strfence::csv::clamp_utf8_csv_field(black_box(bytes), black_box(16)));
    assert!(!allocated);
    assert!(utf8_ok.unwrap().encoded_len() <= 16);

    let mut mib = vec![b'a'; ONE_MIB];
    let (valid_mib, allocated) = observe(|| {
        strfence::csv::clamp_utf8_csv_field_for_suffix(black_box(&mib), black_box(4096), 3)
    });
    assert!(!allocated);
    let valid_mib = valid_mib.unwrap();
    assert_eq!(valid_mib.original_len(), ONE_MIB);
    assert_eq!(valid_mib.encoded_len(), 4093);

    mib[ONE_MIB - 1] = 0xff;
    for cap in [0, 16, 4096] {
        let (err, allocated) =
            observe(|| strfence::csv::clamp_utf8_csv_field(black_box(&mib), black_box(cap)));
        assert!(!allocated, "csv 1 MiB tail invalid cap {cap}");
        assert_eq!(err.unwrap_err().valid_up_to(), ONE_MIB - 1);
    }

    mib[64] = 0xff;
    let (early_err, allocated) = observe(|| {
        strfence::csv::clamp_utf8_csv_field_for_suffix(black_box(&mib), black_box(4096), 3)
    });
    assert!(!allocated);
    assert_eq!(early_err.unwrap_err().valid_up_to(), 64);
}

#[test]
fn stream_encode_apis_make_no_allocation_request() {
    use core::fmt::Write as _;

    const ONE_MIB: usize = 1024 * 1024;
    let mib_text = "a".repeat(ONE_MIB);

    // 1. BoundedJsonWriter (multi-call + exact capacity empty write + 1 MiB feed)
    let mut json_buf = [0_u8; 24];
    let ((json_written, json_orig), allocated) = observe(|| {
        let mut w = strfence::stream_encode::BoundedJsonWriter::new(black_box(&mut json_buf));
        write!(w, "msg=\"café\"").unwrap();
        w.write_str("").unwrap();
        write!(w, "\0{}", black_box(mib_text.as_str())).unwrap();
        let res = w.finish();
        assert!(res.was_truncated());
        assert!(res.written_bytes() <= 24);
        (res.written_bytes(), res.original_len())
    });
    assert!(!allocated);
    assert!(json_written > 0);
    assert_eq!(json_orig, "msg=\"café\"\0".len() + ONE_MIB);

    // 2. BoundedUrlWriter (multi-call + 1 MiB feed)
    let mut url_buf = [0_u8; 24];
    let ((url_written, url_orig), allocated) = observe(|| {
        let mut w = strfence::stream_encode::BoundedUrlWriter::new(black_box(&mut url_buf));
        write!(w, "café 100%").unwrap();
        w.write_str("").unwrap();
        w.write_str(black_box(mib_text.as_str())).unwrap();
        let res = w.finish();
        assert!(res.was_truncated());
        assert!(res.written_bytes() <= 24);
        (res.written_bytes(), res.original_len())
    });
    assert!(!allocated);
    assert!(url_written > 0);
    assert_eq!(url_orig, "café 100%".len() + ONE_MIB);

    // 3. BoundedXmlWriter (multi-call + 1 MiB feed)
    let mut xml_buf = [0_u8; 24];
    let ((xml_written, xml_orig), allocated) = observe(|| {
        let mut w = strfence::stream_encode::BoundedXmlWriter::new(black_box(&mut xml_buf));
        write!(w, "<a&'\"b>").unwrap();
        w.write_str("").unwrap();
        w.write_str(black_box(mib_text.as_str())).unwrap();
        let res = w.finish();
        assert!(res.was_truncated());
        assert!(res.written_bytes() <= 24);
        (res.written_bytes(), res.original_len())
    });
    assert!(!allocated);
    assert!(xml_written > 0);
    assert_eq!(xml_orig, "<a&'\"b>".len() + ONE_MIB);

    // 4a. BoundedCStrWriter::until_nul (multi-call + 1 MiB feed)
    let mut cstr_buf = [0xAA_u8; 24];
    let ((cstr_written, cstr_had_nul, cstr_orig), allocated) = observe(|| {
        let mut w = strfence::stream_encode::BoundedCStrWriter::until_nul(black_box(&mut cstr_buf));
        write!(w, "café\0tail").unwrap();
        w.write_str(black_box(mib_text.as_str())).unwrap();
        let res = w.finish();
        assert_eq!(res.text(), "café");
        assert_eq!(res.bytes_with_nul(), "café\0".as_bytes());
        assert!(res.nul_terminated());
        assert!(res.was_truncated());
        (res.written_bytes(), res.had_nul(), res.original_len())
    });
    assert!(!allocated);
    assert_eq!(cstr_written, 5);
    assert!(cstr_had_nul);
    assert_eq!(cstr_orig, "café\0tail".len() + ONE_MIB);

    // 4b. BoundedCStrWriter::nul_sanitized (multi-call + 1 MiB feed)
    let mut san_buf = [0xAA_u8; 24];
    let ((san_written, san_had_nul, san_orig), allocated) = observe(|| {
        let mut w =
            strfence::stream_encode::BoundedCStrWriter::nul_sanitized(black_box(&mut san_buf));
        write!(w, "café\0🦀").unwrap();
        w.write_str(black_box(mib_text.as_str())).unwrap();
        let res = w.finish();
        assert!(res.nul_terminated());
        assert!(res.was_truncated());
        assert!(res.written_bytes() <= 23);
        (res.written_bytes(), res.had_nul(), res.original_len())
    });
    assert!(!allocated);
    assert!(san_written >= 8);
    assert!(san_had_nul);
    assert_eq!(san_orig, "café\0🦀".len() + ONE_MIB);

    // Zero-length buffer edge cases across all 4 writers.
    let ((), allocated) = observe(|| {
        let mut j = strfence::stream_encode::BoundedJsonWriter::new(&mut []);
        j.write_str("🦀").unwrap();
        assert!(j.finish().was_truncated());

        let mut u = strfence::stream_encode::BoundedUrlWriter::new(&mut []);
        u.write_str("🦀").unwrap();
        assert!(u.finish().was_truncated());

        let mut x = strfence::stream_encode::BoundedXmlWriter::new(&mut []);
        x.write_str("🦀").unwrap();
        assert!(x.finish().was_truncated());

        let mut c = strfence::stream_encode::BoundedCStrWriter::until_nul(&mut []);
        c.write_str("🦀").unwrap();
        let cr = c.finish();
        assert!(!cr.nul_terminated());
        assert!(cr.was_truncated());
        assert_eq!(cr.bytes_with_nul(), &[]);
    });
    assert!(!allocated);
}

#[test]
fn encoded_suffix_writers_make_no_allocation_request() {
    use core::fmt::Write as _;
    use strfence::stream_encode::{BoundedJsonWriter, BoundedUrlWriter, BoundedXmlWriter};

    const ONE_MIB: usize = 1024 * 1024;
    let mib_text = "a".repeat(ONE_MIB);
    let mib_text = mib_text.as_str();

    // Each escape ends past the 21 bytes the suffix leaves, so the back-off drops it whole
    // after the 1 MiB write overflows the buffer.
    let mut json_buf = [0_u8; 24];
    let ((json_retained, json_orig), allocated) = observe(|| {
        let mut w = BoundedJsonWriter::with_suffix(black_box(&mut json_buf), "...");
        write!(w, "twenty plain bytes..\"").unwrap();
        w.write_str("").unwrap();
        w.write_str(black_box(mib_text)).unwrap();
        let res = w.finish();
        assert_eq!(res.text(), "twenty plain bytes.....");
        assert!(res.was_truncated() && res.suffix_applied());
        (res.raw_prefix_len(), res.original_len())
    });
    assert!(!allocated);
    assert_eq!((json_retained, json_orig), (20, 21 + ONE_MIB));

    let mut url_buf = [0_u8; 24];
    let ((url_retained, url_orig), allocated) = observe(|| {
        let mut w = BoundedUrlWriter::with_suffix(black_box(&mut url_buf), "...");
        write!(w, "sixteen-letters.é").unwrap();
        w.write_str(black_box(mib_text)).unwrap();
        let res = w.finish();
        assert_eq!(res.text(), "sixteen-letters....");
        assert!(res.was_truncated() && res.suffix_applied());
        (res.raw_prefix_len(), res.original_len())
    });
    assert!(!allocated);
    assert_eq!((url_retained, url_orig), (16, 18 + ONE_MIB));

    let mut xml_buf = [0_u8; 24];
    let ((xml_retained, xml_orig), allocated) = observe(|| {
        let mut w = BoundedXmlWriter::with_suffix(black_box(&mut xml_buf), "...");
        write!(w, "eighteen letters..&").unwrap();
        w.write_str(black_box(mib_text)).unwrap();
        let res = w.finish();
        assert_eq!(res.text(), "eighteen letters.....");
        assert!(res.was_truncated() && res.suffix_applied());
        (res.raw_prefix_len(), res.original_len())
    });
    assert!(!allocated);
    assert_eq!((xml_retained, xml_orig), (18, 19 + ONE_MIB));
}

#[test]
fn stream_clamper_with_suffix_makes_no_allocation_request() {
    const ONE_MIB: usize = 1024 * 1024;
    let mib = vec![b'a'; ONE_MIB];

    let mut buf = [0_u8; 16];
    let ((retained, original_len), allocated) = observe(|| {
        let mut clamper = strfence::stream::StreamClamper::with_suffix(black_box(&mut buf), "...");
        // "é" straddles the 13 bytes the suffix leaves.
        clamper.push("twelve bytesé".as_bytes()).unwrap();
        for chunk in black_box(mib.as_slice()).chunks(4096) {
            clamper.push(chunk).unwrap();
        }
        let res = clamper.finish().unwrap();
        assert_eq!(res.text(), "twelve bytes...");
        assert!(res.was_truncated() && res.suffix_applied());
        (res.retained_prefix_bytes(), res.original_len())
    });
    assert!(!allocated);
    assert_eq!(retained, 12);
    assert_eq!(original_len, 14 + ONE_MIB as u64);
}

#[test]
fn utf8_char_clamps_make_no_allocation_request_on_one_mib_inputs() {
    const ONE_MIB: usize = 1024 * 1024;
    let mut mib = "aé€🦀".repeat(ONE_MIB / 10 + 1).into_bytes();

    for cap in [0, 1, 100, usize::MAX] {
        let (plain, allocated) =
            observe(|| strfence::clamp_utf8_chars(black_box(&mib), black_box(cap)));
        assert!(!allocated, "chars cap {cap}");
        assert_eq!(plain.unwrap().was_truncated(), cap != usize::MAX);

        let (suffixed, allocated) = observe(|| {
            strfence::clamp_utf8_chars_for_suffix(black_box(&mib), black_box(cap), black_box(1))
        });
        assert!(!allocated, "chars suffix cap {cap}");
        assert_eq!(suffixed.unwrap().was_truncated(), cap != usize::MAX);
    }

    let last = mib.len() - 1;
    mib[last] = 0xff;
    let (err, allocated) = observe(|| strfence::clamp_utf8_chars(black_box(&mib), black_box(100)));
    assert!(!allocated, "chars with an invalid tail");
    assert_eq!(err, Err(std::str::from_utf8(&mib).unwrap_err()));
}

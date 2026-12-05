use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use strfence::{ClampResult, clamp_utf8};

#[test]
fn accepts_empty_input_at_any_cap() {
    for cap in [0, 1, usize::MAX] {
        let result = clamp_utf8(b"", cap).unwrap();

        assert_eq!(result.text(), "");
        assert_eq!(result.original_len(), 0);
        assert!(!result.was_truncated());
    }
}

#[test]
fn applies_arbitrary_byte_caps_to_ascii() {
    let input = [b'a'; 257];

    for cap in [0, 1, 15, 16, 31, 32, 255, 256, 257, 258, usize::MAX] {
        let result = clamp_utf8(&input, cap).unwrap();
        let expected_len = cap.min(input.len());

        assert_eq!(result.text().as_bytes(), &input[..expected_len]);
        assert_eq!(result.original_len(), input.len());
        assert_eq!(result.was_truncated(), expected_len < input.len());
    }
}

#[test]
fn backs_up_to_a_scalar_boundary_for_each_cap() {
    for input in [
        "Aé€🦀z",
        "\u{0080}\u{07ff}\u{0800}\u{ffff}\u{10000}\u{10ffff}",
    ] {
        for cap in 0..=input.len() + 1 {
            let expected_end = input
                .char_indices()
                .map(|(start, scalar)| start + scalar.len_utf8())
                .take_while(|&end| end <= cap)
                .last()
                .unwrap_or(0);
            let result = clamp_utf8(input.as_bytes(), cap).unwrap();

            assert_eq!(result.text(), &input[..expected_end], "cap {cap}");
            assert_eq!(result.original_len(), input.len(), "cap {cap}");
            assert_eq!(result.was_truncated(), cap < input.len(), "cap {cap}");
        }
    }
}

#[test]
fn permits_a_cap_between_scalars_in_one_grapheme() {
    let input = "e\u{0301}";

    assert_eq!(clamp_utf8(input.as_bytes(), 1).unwrap().text(), "e");
    assert_eq!(clamp_utf8(input.as_bytes(), 2).unwrap().text(), "e");
    assert_eq!(clamp_utf8(input.as_bytes(), 3).unwrap().text(), input);
}

#[test]
fn preserves_valid_control_and_bidi_characters() {
    let input = "\0\u{0001}\t\n\r\u{0085}\u{200f}\u{202e}\u{10ffff}z";
    let cap = input.len() - 1;
    let result = clamp_utf8(input.as_bytes(), cap).unwrap();

    assert_eq!(result.text().as_bytes(), &input.as_bytes()[..cap]);
    assert!(result.was_truncated());
}

#[test]
fn returns_a_view_into_the_supplied_slice() {
    let storage = *b"\xfftext\xff";
    let input = &storage[1..5];
    let result = clamp_utf8(input, 2).unwrap();

    assert_eq!(result.text(), "te");
    assert_eq!(result.text().as_ptr(), input.as_ptr());
}

#[test]
fn reports_malformed_utf8_even_beyond_the_cap() {
    let malformed: &[&[u8]] = &[
        b"okay\x80",
        b"okay\xc0\xaf",
        b"okay\xed\xa0\x80",
        b"okay\xf4\x90\x80\x80",
        b"okay\xf0\x9f\xa6",
    ];

    for &input in malformed {
        let expected = std::str::from_utf8(input).unwrap_err();

        for cap in [0, 2, 4, input.len(), usize::MAX] {
            let error = clamp_utf8(input, cap).unwrap_err();

            assert_eq!(error, expected, "input {input:?}, cap {cap}");
        }
    }
}

#[test]
fn caps_smaller_than_leading_multibyte_scalar_return_empty() {
    for scalar in ["é", "€", "🦀"] {
        let bytes = scalar.as_bytes();
        for cap in 0..bytes.len() {
            let result = clamp_utf8(bytes, cap).unwrap();

            assert_eq!(result.text(), "", "scalar {scalar:?}, cap {cap}");
            assert_eq!(result.text().as_ptr(), bytes.as_ptr());
            assert_eq!(result.original_len(), bytes.len());
            assert!(result.was_truncated(), "scalar {scalar:?}, cap {cap}");
        }

        for cap in [bytes.len(), bytes.len() + 1, usize::MAX] {
            let result = clamp_utf8(bytes, cap).unwrap();

            assert_eq!(result.text(), scalar, "scalar {scalar:?}, cap {cap}");
            assert_eq!(result.text().as_ptr(), bytes.as_ptr());
            assert_eq!(result.original_len(), bytes.len());
            assert!(!result.was_truncated(), "scalar {scalar:?}, cap {cap}");
        }
    }
}

#[test]
fn backs_up_across_zwj_and_regional_indicator_clusters() {
    for input in ["👨‍👩‍👧‍👦", "🇺🇸", "a\u{0301}\u{0327}b"] {
        let bytes = input.as_bytes();
        for cap in 0..=bytes.len() + 1 {
            let expected_end = input
                .char_indices()
                .map(|(start, ch)| start + ch.len_utf8())
                .take_while(|&end| end <= cap)
                .last()
                .unwrap_or(0);
            let result = clamp_utf8(bytes, cap).unwrap();

            assert_eq!(result.text(), &input[..expected_end], "cap {cap}");
            assert_eq!(result.text().as_ptr(), bytes.as_ptr(), "cap {cap}");
            assert_eq!(result.original_len(), bytes.len(), "cap {cap}");
            assert_eq!(
                result.was_truncated(),
                result.text().len() < bytes.len(),
                "cap {cap}"
            );
        }
    }
}

#[test]
fn reports_invalid_utf8_at_before_straddling_and_after_cap() {
    let adversarial: &[&[u8]] = &[
        // Offset 0: lone continuation, overlongs, UTF-16 surrogates, out-of-range, truncated leads.
        b"\x80",
        b"\xc0\xaf",
        b"\xe0\x80\xaf",
        b"\xf0\x80\x80\xaf",
        b"\xed\xa0\x80",
        b"\xed\xbf\xbf",
        b"\xf4\x90\x80\x80",
        b"\xf5\x80\x80\x80",
        b"\xfe",
        b"\xff",
        b"\xc2",
        b"\xe2\x82",
        b"\xf0\x9f\xa6",
        // Straddling small caps (2/3/4-byte sequences broken at various positions).
        b"aa\xc3",
        b"aa\xe2\x82",
        b"aa\xe2\x82X",
        b"aa\xf0\x9f",
        b"aa\xf0\x9f\xa6",
        b"aa\xf0\x9f\xa6X",
        b"\xe2\x82\xac\xed\xa0\x80ok",
    ];

    for &input in adversarial {
        let expected = std::str::from_utf8(input).unwrap_err();
        for cap in (0..=input.len() + 1).chain(std::iter::once(usize::MAX)) {
            let error = clamp_utf8(input, cap).unwrap_err();
            assert_eq!(error, expected, "input {input:?}, cap {cap}");
            assert_eq!(error.valid_up_to(), expected.valid_up_to());
            assert_eq!(error.error_len(), expected.error_len());
        }
    }

    // Late invalid byte at the end of a 64 KiB slice.
    let mut late = vec![b'x'; 65_536];
    late[65_535] = 0x80;
    let expected = std::str::from_utf8(&late).unwrap_err();
    for cap in [0, 1, 4096, 65_534, 65_535, 65_536, usize::MAX] {
        let error = clamp_utf8(&late, cap).unwrap_err();
        assert_eq!(error, expected, "late invalid cap {cap}");
    }
}

#[test]
fn handles_large_multibyte_inputs_at_one_mib_boundary() {
    const ONE_MIB: usize = 1024 * 1024;
    let text = "🦀".repeat(ONE_MIB / 4);
    let bytes = text.as_bytes();
    assert_eq!(bytes.len(), ONE_MIB);

    for cap in [
        0,
        1,
        2,
        3,
        4,
        4095,
        4096,
        ONE_MIB - 3,
        ONE_MIB - 1,
        ONE_MIB,
        ONE_MIB + 1,
        usize::MAX,
    ] {
        let result = clamp_utf8(bytes, cap).unwrap();
        let expected_len = cap.min(ONE_MIB) & !3;

        assert_eq!(result.text().len(), expected_len, "cap {cap}");
        assert_eq!(result.text().as_ptr(), bytes.as_ptr(), "cap {cap}");
        assert_eq!(result.original_len(), ONE_MIB, "cap {cap}");
        assert_eq!(result.was_truncated(), expected_len < ONE_MIB, "cap {cap}");
    }
}

const fn unpack_const<'a>(result: &ClampResult<'a>) -> (&'a str, usize, bool) {
    (result.text(), result.original_len(), result.was_truncated())
}

#[test]
fn clamp_result_preserves_equality_copy_and_const_accessors() {
    let input = "a🦀".as_bytes();
    let backed_off = clamp_utf8(input, 4).unwrap();
    let exact_one = clamp_utf8(input, 1).unwrap();
    let copied = backed_off;

    assert_eq!(backed_off, copied);
    assert_eq!(backed_off, exact_one);
    assert_eq!(unpack_const(&backed_off), ("a", 5, true));

    let full = clamp_utf8(input, 5).unwrap();
    assert_ne!(backed_off, full);
    assert_eq!(unpack_const(&full), ("a🦀", 5, false));
}

#[test]
fn clamp_result_hash_is_consistent_with_equality() {
    fn hash_of(value: impl Hash) -> u64 {
        let mut hasher = DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    }

    let input = "a🦀".as_bytes();
    let backed_off = clamp_utf8(input, 4).unwrap();
    let exact_one = clamp_utf8(input, 1).unwrap();
    let full = clamp_utf8(input, 5).unwrap();
    let shorter = clamp_utf8(b"a", 1).unwrap();

    assert_eq!(backed_off, exact_one);
    assert_eq!(hash_of(backed_off), hash_of(exact_one));
    assert_ne!(backed_off, full);
    assert_ne!(backed_off, shorter);

    let mut set = HashSet::new();
    assert!(set.insert(backed_off));
    assert!(!set.insert(exact_one));
    assert!(set.insert(full));
    assert!(set.insert(shorter));
    assert_eq!(set.len(), 3);
}

fn assert_matches_std(input: &[u8], cap: usize) {
    match std::str::from_utf8(input) {
        Ok(expected_text) => {
            let mut expected_end = cap.min(expected_text.len());
            while !expected_text.is_char_boundary(expected_end) {
                expected_end -= 1;
            }
            let result = clamp_utf8(input, cap).unwrap_or_else(|err| {
                panic!(
                    "expected Ok for len={}, cap={cap}, got {err:?}",
                    input.len()
                )
            });
            assert_eq!(result.text(), &expected_text[..expected_end], "cap {cap}");
            assert_eq!(result.text().as_ptr(), input.as_ptr(), "cap {cap}");
            assert_eq!(result.original_len(), input.len(), "cap {cap}");
            assert_eq!(
                result.was_truncated(),
                expected_end < input.len(),
                "cap {cap}"
            );
        }
        Err(expected_err) => {
            let actual_err = clamp_utf8(input, cap).unwrap_err();
            assert_eq!(actual_err, expected_err, "cap {cap}, len {}", input.len());
            assert_eq!(
                actual_err.valid_up_to(),
                expected_err.valid_up_to(),
                "valid_up_to mismatch cap {cap}"
            );
            assert_eq!(
                actual_err.error_len(),
                expected_err.error_len(),
                "error_len mismatch cap {cap}"
            );
        }
    }
}

#[test]
fn validates_every_valid_unicode_scalar_value() {
    let mut all_scalars = Vec::with_capacity(4_400_000);
    let mut buf = [0_u8; 4];

    for code in 0..=0x10_FFFF_u32 {
        let Some(ch) = char::from_u32(code) else {
            continue;
        };
        let encoded = ch.encode_utf8(&mut buf).as_bytes();
        all_scalars.extend_from_slice(encoded);

        // Verify individual scalar clamping at 0, mid-scalar, and full length.
        let r0 = clamp_utf8(encoded, 0).unwrap();
        assert_eq!(r0.text(), "");
        assert_eq!(r0.text().as_ptr(), encoded.as_ptr());
        assert_eq!(r0.original_len(), encoded.len());
        assert!(r0.was_truncated());

        let rfull = clamp_utf8(encoded, encoded.len()).unwrap();
        assert_eq!(rfull.text().as_bytes(), encoded);
        assert_eq!(rfull.text().as_ptr(), encoded.as_ptr());
        assert!(!rfull.was_truncated());
    }

    // Validate the full ~4.3 MiB buffer containing all 1,112,064 scalars across
    // zero, small, chunk-boundary, mid, tail, and full caps.
    let total = all_scalars.len();
    for cap in [
        0,
        1,
        2,
        3,
        4,
        15,
        16,
        17,
        31,
        32,
        63,
        64,
        65,
        127,
        128,
        4095,
        4096,
        65_536,
        total / 2,
        total - 4,
        total - 3,
        total - 2,
        total - 1,
        total,
        usize::MAX,
    ] {
        assert_matches_std(&all_scalars, cap);
    }

    // Also validate shifted alignments (0..16 ASCII bytes) on boundary scalar ranges.
    let mut boundary_scalars = Vec::new();
    for range in [
        0x0000_u32..=0x00FF,
        0x07F0..=0x0810,
        0xD7F0..=0xD7FF,
        0xE000..=0xE010,
        0xFFF0..=0x1_0010,
        0x3_FFF0..=0x4_0010,
        0xF_FFF0..=0x10_0010,
        0x10_FFF0..=0x10_FFFF,
    ] {
        for code in range {
            if let Some(ch) = char::from_u32(code) {
                boundary_scalars.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    for pad in 0..=16 {
        let mut shifted = vec![b'a'; pad];
        shifted.extend_from_slice(&boundary_scalars);
        for cap in [0, pad, pad + 1, 16, 64, shifted.len() - 1, shifted.len()] {
            assert_matches_std(&shifted, cap);
        }
    }
}

#[test]
fn matches_std_on_all_1byte_and_2byte_sequences() {
    for b0 in 0_u8..=255 {
        let one = [b0];
        for cap in [0, 1, 2] {
            assert_matches_std(&one, cap);
        }
        for b1 in 0_u8..=255 {
            let two = [b0, b1];
            assert_matches_std(&two, 0);
            assert_matches_std(&two, 1);
            assert_matches_std(&two, 2);
        }
    }
}

#[test]
fn rejects_all_overlongs_surrogates_out_of_range_and_truncated_tails_with_exact_error() {
    // Prefix of 64 valid bytes forces tail-validation fast paths when cap == 0 or cap == 16.
    let mut scratch = vec![b'a'; 64];

    // 1. All overlong 2-byte sequences: C0 80..=BF and C1 80..=BF.
    for b0 in 0xC0_u8..=0xC1 {
        for b1 in 0x80_u8..=0xBF {
            let seq = [b0, b1];
            assert_matches_std(&seq, 0);
            assert_matches_std(&seq, 2);
            scratch.truncate(64);
            scratch.extend_from_slice(&seq);
            assert_matches_std(&scratch, 0);
            assert_matches_std(&scratch, 16);
        }
    }

    // 2. All overlong 3-byte sequences: E0 80..=9F 80..=BF (all 2,048).
    for b1 in 0x80_u8..=0x9F {
        for b2 in 0x80_u8..=0xBF {
            let seq = [0xE0, b1, b2];
            assert_matches_std(&seq, 0);
            assert_matches_std(&seq, 3);
            scratch.truncate(64);
            scratch.extend_from_slice(&seq);
            assert_matches_std(&scratch, 0);
        }
    }

    // 3. All UTF-16 surrogates: ED A0..=BF 80..=BF (all 2,048).
    for b1 in 0xA0_u8..=0xBF {
        for b2 in 0x80_u8..=0xBF {
            let seq = [0xED, b1, b2];
            assert_matches_std(&seq, 0);
            assert_matches_std(&seq, 3);
            scratch.truncate(64);
            scratch.extend_from_slice(&seq);
            assert_matches_std(&scratch, 0);
        }
    }

    // 4. All overlong 4-byte sequences: F0 80..=8F 80..=BF 80..=BF (all 65,536).
    for b1 in 0x80_u8..=0x8F {
        for b2 in 0x80_u8..=0xBF {
            for b3 in 0x80_u8..=0xBF {
                let seq = [0xF0, b1, b2, b3];
                assert_matches_std(&seq, 0);
                if b3 == 0x80 || b3 == 0xBF {
                    scratch.truncate(64);
                    scratch.extend_from_slice(&seq);
                    assert_matches_std(&scratch, 0);
                }
            }
        }
    }

    // 5. Out-of-range 4-byte sequences: F4 90..=BF 80..=BF 80..=BF and F5..=FF.
    for b1 in 0x90_u8..=0xBF {
        for b2 in 0x80_u8..=0xBF {
            for b3 in [0x80_u8, 0x9F, 0xBF] {
                let seq = [0xF4, b1, b2, b3];
                assert_matches_std(&seq, 0);
                scratch.truncate(64);
                scratch.extend_from_slice(&seq);
                assert_matches_std(&scratch, 0);
            }
        }
    }
    for b0 in 0xF5_u8..=0xFF {
        for b1 in [0x00_u8, 0x80, 0x90, 0xBF, 0xFF] {
            let seq = [b0, b1, 0x80, 0x80];
            assert_matches_std(&seq, 0);
            scratch.truncate(64);
            scratch.extend_from_slice(&seq);
            assert_matches_std(&scratch, 0);
        }
    }

    // 6. Truncated 1/2/3-byte tails (valid prefixes cut off at EOF).
    for b0 in 0xC2_u8..=0xF4 {
        scratch.truncate(64);
        scratch.push(b0);
        assert_matches_std(&scratch, 0);
        assert_matches_std(&scratch, 64);
    }
    for (b0_range, b1_range) in [
        (0xE0_u8..=0xE0, 0xA0_u8..=0xBF),
        (0xE1..=0xEC, 0x80..=0xBF),
        (0xED..=0xED, 0x80..=0x9F),
        (0xEE..=0xEF, 0x80..=0xBF),
        (0xF0..=0xF0, 0x90..=0xBF),
        (0xF1..=0xF3, 0x80..=0xBF),
        (0xF4..=0xF4, 0x80..=0x8F),
    ] {
        for b0 in b0_range {
            for b1 in b1_range.clone() {
                scratch.truncate(64);
                scratch.extend_from_slice(&[b0, b1]);
                assert_matches_std(&scratch, 0);
                if b0 >= 0xF0 {
                    for b2 in [0x80_u8, 0x9F, 0xBF] {
                        scratch.truncate(64);
                        scratch.extend_from_slice(&[b0, b1, b2]);
                        assert_matches_std(&scratch, 0);
                    }
                }
            }
        }
    }
}

#[test]
fn matches_std_invalid_utf8_across_chunk_boundaries_and_caps() {
    let invalid_patterns: &[&[u8]] = &[
        b"\x80",
        b"\xBF",
        b"\x80\x80\x80\x80",
        b"\xC0\x80",
        b"\xC1\xBF",
        b"\xE0\x80\x80",
        b"\xE0\x9F\xBF",
        b"\xED\xA0\x80",
        b"\xED\xBF\xBF",
        b"\xF0\x80\x80\x80",
        b"\xF0\x8F\xBF\xBF",
        b"\xF4\x90\x80\x80",
        b"\xF5\x80\x80\x80",
        b"\xFE",
        b"\xFF",
        b"\xC2",
        b"\xC2X",
        b"\xE2\x82",
        b"\xE2\x82X",
        b"\xF0\x9F\xA6",
        b"\xF0\x9F\xA6X",
        b"\xC3\xA9\x80",
        b"\xE2\x82\xAC\x80",
        b"\xF0\x9F\xA6\x80\x80",
    ];

    // Sweep every offset 0..=72 across 16-, 32-, and 64-byte boundaries with
    // both ASCII prefixes and dense multi-byte prefixes, plus varied tails.
    let mb_base = "é€🦀│".repeat(24);
    let mb_bytes = mb_base.as_bytes();
    let mut input = Vec::with_capacity(256);

    for &bad in invalid_patterns {
        for offset in 0..=72 {
            for suffix_len in [0_usize, 1, 3, 16, 65] {
                input.clear();
                input.resize(offset, b'a');
                input.extend_from_slice(bad);
                input.resize(input.len() + suffix_len, b'z');

                let total = input.len();
                for cap in [
                    0,
                    offset.saturating_sub(1),
                    offset,
                    (offset + 1).min(total),
                    (offset + bad.len()).min(total),
                    total,
                ] {
                    assert_matches_std(&input, cap);
                }
            }
        }

        // Dense multi-byte prefix sweep at valid scalar boundaries up to ~72 bytes.
        for (start, ch) in mb_base.char_indices() {
            let offset = start + ch.len_utf8();
            if offset > 72 {
                break;
            }
            input.clear();
            input.extend_from_slice(&mb_bytes[..offset]);
            input.extend_from_slice(bad);
            input.extend_from_slice("│🦀".as_bytes());
            let total = input.len();
            for cap in [
                0,
                offset.saturating_sub(2),
                offset,
                (offset + 2).min(total),
                total,
            ] {
                assert_matches_std(&input, cap);
            }
        }
    }
}

#[test]
fn clamps_realistic_rustc_box_drawing_diagnostics_across_boundaries() {
    let block = concat!(
        "error[E0308]: mismatched types in `render_café` (日本語 🦀)\n",
        "  ╭─[src/renderer/utf8_preview.rs:142:17]\n",
        "  │\n",
        "142 │     let preview: &str = clamp_utf8(input, 4096)?; // 境界: 雪 € β\n",
        "  │                  ────   ^^^^^^^^^^^^^^^^^^^^^^^ expected `&str`, found `ClampResult<'_>`\n",
        "  │\n",
        "  ├─ help: call `.text()` to borrow the bounded UTF-8 slice\n",
        "  ╰─ note: diagnostic spans include box-drawing (│─╭╰) and emoji (🦀)\n",
    );
    let diag = block.repeat(32);
    let bytes = diag.as_bytes();
    assert!(bytes.len() > 10_000);

    for cap in (0..=512)
        .chain(4080..=4112)
        .chain([bytes.len() - 4, bytes.len(), usize::MAX])
    {
        assert_matches_std(bytes, cap);
    }

    for corrupt_at in [
        0,
        1,
        15,
        16,
        63,
        64,
        2047,
        2048,
        2049,
        4094,
        4095,
        4096,
        4097,
        bytes.len() - 1,
    ] {
        let mut corrupted = bytes.to_vec();
        corrupted[corrupt_at] = 0xFF;
        for cap in [0, 2039, 4096, bytes.len()] {
            assert_matches_std(&corrupted, cap);
        }
    }
}

#[test]
fn matches_std_invalid_bytes_at_every_offset_0_to_256_and_stride_boundaries() {
    let patterns: &[&[u8]] = &[
        b"\x80",
        b"\xC0\xAF",
        b"\xE0\x80\x80",
        b"\xED\xA0\x80",
        b"\xF0\x80\x80\x80",
        b"\xF4\x90\x80\x80",
        b"\xF5\x80\x80\x80",
        b"\xFF",
        b"\xC2",
        b"\xE2\x82",
        b"\xF0\x9F\xA6",
    ];

    // Sweep EVERY offset 0..=256 (covering 16 +/- 4, 19 +/- 4, 64 +/- 4, 128 +/- 4, 256)
    // with EOF and non-empty ASCII/UTF-8 tails, plus boundary caps 0, 1, 2, 3, offset, usize::MAX.
    let mut buf = Vec::with_capacity(320);
    for offset in 0..=256_usize {
        for &bad in patterns {
            for suffix in [&b""[..], &b"z"[..], "🦀".as_bytes()] {
                buf.clear();
                buf.resize(offset, b'a');
                buf.extend_from_slice(bad);
                buf.extend_from_slice(suffix);
                for cap in [0, 1, 2, 3, offset, offset + 1, buf.len(), usize::MAX] {
                    assert_matches_std(&buf, cap);
                }
            }
        }
    }

    // Sweep every stride boundary (2048 +/- 4, 4096 +/- 4) and 19 +/- 4 / 64 +/- 4 on a
    // 68 KiB mixed UTF-8 buffer (above the 64 KiB prefix-first threshold) with invalid
    // sequences placed both at scalar boundaries and overwriting continuation bytes.
    let unit = "aé€🦀"; // 1 + 2 + 3 + 4 = 10 bytes
    let base_text = unit.repeat(6800); // 68,000 bytes > 65,536
    let base = base_text.as_bytes();
    let mut target_offsets = Vec::new();
    for center in [16_usize, 19, 64, 2048, 4096, 65_536] {
        for off in center.saturating_sub(4)..=(center + 4).min(base.len() - 4) {
            target_offsets.push(off);
        }
    }
    target_offsets.extend([0, 1, 2, 3, base.len() - 4, base.len() - 3, base.len() - 1]);
    target_offsets.sort_unstable();
    target_offsets.dedup();

    let mut work = base.to_vec();
    for &off in &target_offsets {
        for &bad in &[
            &b"\x80"[..],
            b"\xC0\x80",
            b"\xED\xA0\x80",
            b"\xF4\x90\x80\x80",
            b"\xFF",
        ] {
            let take = bad.len().min(work.len() - off);
            let saved = work[off..off + take].to_vec();
            work[off..off + take].copy_from_slice(&bad[..take]);
            for cap in [0, 1, 2, 3, 19, 64, 2048, 4095, 4096, 4097, off, usize::MAX] {
                assert_matches_std(&work, cap);
            }
            work[off..off + take].copy_from_slice(&saved);
        }
    }
}

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % (bound as u64)).unwrap_or(0)
    }
}

const VALID_FUZZ_ATOMS: &[&[u8]] = &[
    b"a",
    b"0123456789abcdef",
    b"\0\x1b\n",
    "é".as_bytes(),
    "β".as_bytes(),
    "€".as_bytes(),
    "│".as_bytes(),
    "雪".as_bytes(),
    "\u{0301}".as_bytes(),
    "\u{D7FF}".as_bytes(),
    "\u{E000}".as_bytes(),
    "🦀".as_bytes(),
    "\u{10FFFF}".as_bytes(),
];

const BAD_FUZZ_ATOMS: &[&[u8]] = &[
    b"\x80",
    b"\xBF",
    b"\xC0\x80",
    b"\xC1\xBF",
    b"\xE0\x80\x80",
    b"\xED\xA0\x80",
    b"\xED\xBF\xBF",
    b"\xF0\x80\x80\x80",
    b"\xF4\x90\x80\x80",
    b"\xF5\x80\x80\x80",
    b"\xFE",
    b"\xFF",
    b"\xC2",
    b"\xE2\x82",
    b"\xF0\x9F\xA6",
];

fn fill_fuzz_buffer(rng: &mut XorShift64, buf: &mut Vec<u8>, target_len: usize, mode: usize) {
    buf.clear();
    if mode == 0 {
        // Pure pseudo-random bytes covering arbitrary invalid & valid UTF-8 runs.
        while buf.len() < target_len {
            buf.push((rng.next() & 0xFF) as u8);
        }
        return;
    }
    while buf.len() < target_len {
        let atom = VALID_FUZZ_ATOMS[rng.next_usize(VALID_FUZZ_ATOMS.len())];
        if buf.len() + atom.len() > target_len {
            buf.push(b'x');
        } else {
            buf.extend_from_slice(atom);
        }
    }
    if mode != 1 && !buf.is_empty() {
        let mutations = 1 + rng.next_usize(3);
        for _ in 0..mutations {
            let pos = rng.next_usize(buf.len());
            let bad = BAD_FUZZ_ATOMS[rng.next_usize(BAD_FUZZ_ATOMS.len())];
            let take = bad.len().min(buf.len() - pos);
            buf[pos..pos + take].copy_from_slice(&bad[..take]);
        }
    }
}

#[test]
fn deterministic_adversarial_fuzz_matches_std_exact_ok_and_err() {
    let mut rng = XorShift64(0x57F3_CACE_2026_1204);
    let mut buf = Vec::with_capacity(5000);

    // 1. 1,200 mixed valid/mutated/random slices spanning 0..=4200 bytes.
    for case_idx in 0..1200_usize {
        let target_len = match case_idx % 6 {
            0 => rng.next_usize(24),
            1 => 15 + rng.next_usize(60),
            2 => rng.next_usize(300),
            3 => 2040 + rng.next_usize(24),
            4 => 4088 + rng.next_usize(24),
            _ => rng.next_usize(2500),
        };
        fill_fuzz_buffer(&mut rng, &mut buf, target_len, case_idx % 5);

        let len = buf.len();
        let rand_cap = if len == 0 { 0 } else { rng.next_usize(len + 1) };
        for cap in [0, 1, 2, 3, rand_cap, len.saturating_sub(1), len, usize::MAX] {
            assert_matches_std(&buf, cap);
        }
    }

    // 2. Large-slice fuzzing right across the 64 KiB prefix-first threshold.
    let mut large = vec![b'a'; 66_000];
    for case_idx in 0..40_usize {
        let len = 65_530 + rng.next_usize(64);
        large.resize(len, b'a');
        large.fill(b'a');
        for _ in 0..32 {
            let pos = rng.next_usize(len - 4);
            let atom = VALID_FUZZ_ATOMS[3 + rng.next_usize(VALID_FUZZ_ATOMS.len() - 3)];
            large[pos..pos + atom.len()].copy_from_slice(atom);
        }
        if case_idx % 4 != 0 {
            let bad = BAD_FUZZ_ATOMS[rng.next_usize(BAD_FUZZ_ATOMS.len())];
            let pos = match case_idx % 4 {
                1 => rng.next_usize(4096),
                2 => 4090 + rng.next_usize(16),
                _ => 4096 + rng.next_usize(len - 4096 - bad.len()),
            };
            large[pos..pos + bad.len()].copy_from_slice(bad);
        }
        for cap in [0, 1, 3, 4091, 4095, 4096, 4097, len, usize::MAX] {
            assert_matches_std(&large[..len], cap);
        }
    }
}

#[test]
fn seeded_property_fuzz_5000_cases_matches_std() {
    let mut rng = XorShift64(0x2026_1204_F022_5000);
    let mut buf = Vec::with_capacity(4200);

    for case_idx in 0..5000_usize {
        let target_len = match case_idx % 8 {
            0 => rng.next_usize(16),
            1 => 15 + rng.next_usize(9),
            2 => 60 + rng.next_usize(12),
            3 => 16 + rng.next_usize(120),
            4 => rng.next_usize(320),
            5 => 2044 + rng.next_usize(12),
            6 => 4090 + rng.next_usize(12),
            _ => rng.next_usize(96),
        };
        fill_fuzz_buffer(&mut rng, &mut buf, target_len, case_idx % 5);

        let len = buf.len();
        let cap = match case_idx % 5 {
            0 => 0,
            1 => len,
            2 => usize::MAX,
            3 => {
                if len == 0 {
                    0
                } else {
                    rng.next_usize(len.min(4) + 1)
                }
            }
            _ => {
                if len == 0 {
                    0
                } else {
                    rng.next_usize(len + 1)
                }
            }
        };
        assert_matches_std(&buf, cap);
    }
}

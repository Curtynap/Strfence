use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use strfence::utf16::{
    Utf16ClampResult, clamp_str_utf16, clamp_str_utf16_for_suffix, clamp_utf8_utf16,
    clamp_utf8_utf16_for_suffix, utf16_len,
};

const fn check_result_const_accessors(r: &Utf16ClampResult<'_>) -> (usize, usize, bool, usize) {
    (
        r.utf16_len(),
        r.original_len(),
        r.was_truncated(),
        r.dropped_bytes(),
    )
}

fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn clone_value<T: Clone>(value: &T) -> T {
    value.clone()
}

#[test]
fn utf16_len_matches_std_across_all_unicode_scalars() {
    let mut buf = [0_u8; 4];
    for code in 0_u32..=0x10_FFFF {
        let Some(ch) = char::from_u32(code) else {
            continue;
        };
        let s = ch.encode_utf8(&mut buf);
        assert_eq!(utf16_len(s), ch.len_utf16(), "U+{code:04X}");
    }
}

#[test]
fn utf16_len_handles_ascii_and_chunk_boundary_straddling() {
    assert_eq!(utf16_len(""), 0);

    for len in [0, 1, 15, 16, 31, 32, 63, 64, 65, 127, 128, 129, 257] {
        let ascii = "a".repeat(len);
        assert_eq!(utf16_len(&ascii), len, "ascii len={len}");
    }

    // Place 2-byte, 3-byte, and 4-byte scalars at every byte offset across the
    // 64-byte chunk boundary (offsets 56..=68) to verify per-byte chunk accumulation.
    for scalar in ["é", "日", "🦀"] {
        let expected_scalar_units = scalar.encode_utf16().count();
        for prefix_len in 56..=68 {
            for suffix_len in [0, 1, 3, 64, 70] {
                let mut text = "a".repeat(prefix_len);
                text.push_str(scalar);
                text.push_str(&"b".repeat(suffix_len));
                assert_eq!(
                    utf16_len(&text),
                    prefix_len + expected_scalar_units + suffix_len,
                    "scalar={scalar:?}, prefix_len={prefix_len}, suffix_len={suffix_len}"
                );
            }
        }
    }

    let dense_cjk = "日本語".repeat(40);
    assert_eq!(utf16_len(&dense_cjk), dense_cjk.encode_utf16().count());
    assert_eq!(utf16_len(&dense_cjk), 120);

    let dense_emoji = "🦀🎉".repeat(40);
    assert_eq!(utf16_len(&dense_emoji), dense_emoji.encode_utf16().count());
    assert_eq!(utf16_len(&dense_emoji), 160);
}

#[test]
fn clamp_utf16_is_exact_tight_and_never_splits_surrogate_pairs() {
    let long_ascii = "x".repeat(130);
    let long_ascii_then_emoji = format!("{}🦀tail", "x".repeat(80));
    let long_cjk = "日本語".repeat(25);
    let long_emoji = "🦀".repeat(25);

    let samples = [
        "",
        "a",
        "hello",
        "café",
        "日本語",
        "🦀",
        "a🦀",
        "a🦀b",
        "a🦀bc",
        "ab🦀",
        "abé",
        "🦀a",
        "aé€🦀z",
        "🦀🦀🦀",
        "e\u{0301}👨‍👩‍👧‍👦🇺🇸",
        "\u{0000}\u{007f}\u{0080}\u{07ff}\u{0800}\u{d7ff}\u{e000}\u{ffff}\u{10000}\u{10ffff}",
        long_ascii.as_str(),
        long_ascii_then_emoji.as_str(),
        long_cjk.as_str(),
        long_emoji.as_str(),
    ];

    for sample in samples {
        let total_units = sample.encode_utf16().count();
        assert_eq!(utf16_len(sample), total_units);

        let caps: Vec<usize> = if total_units <= 40 {
            (0..=total_units + 2)
                .chain([
                    usize::MAX / 3,
                    usize::MAX / 3 + 1,
                    usize::MAX - 1,
                    usize::MAX,
                ])
                .collect()
        } else {
            vec![
                0,
                1,
                2,
                3,
                15,
                16,
                63,
                64,
                65,
                total_units - 2,
                total_units - 1,
                total_units,
                total_units + 1,
                usize::MAX / 3,
                usize::MAX / 3 + 1,
                usize::MAX,
            ]
        };

        for cap in caps {
            let s_res = clamp_str_utf16(sample, cap);
            let b_res = clamp_utf8_utf16(sample.as_bytes(), cap).unwrap();
            assert_eq!(s_res, b_res, "sample_len={}, cap={cap}", sample.len());

            assert_eq!(s_res.text().as_ptr(), sample.as_ptr());
            assert_eq!(s_res.utf16_len(), s_res.text().encode_utf16().count());
            assert!(s_res.utf16_len() <= cap);
            assert_eq!(s_res.original_len(), sample.len());
            assert_eq!(s_res.was_truncated(), s_res.text().len() < sample.len());
            assert_eq!(s_res.was_truncated(), total_units > cap);
            assert_eq!(s_res.dropped_bytes(), sample.len() - s_res.text().len());

            if s_res.was_truncated() {
                let next_ch = sample[s_res.text().len()..].chars().next().unwrap();
                assert!(
                    s_res.utf16_len() + next_ch.len_utf16() > cap,
                    "not tight for cap={cap}: retained={} next={next_ch:?}",
                    s_res.utf16_len()
                );
            } else {
                assert_eq!(s_res.text(), sample);
                assert_eq!(s_res.utf16_len(), total_units);
                assert_eq!(s_res.dropped_bytes(), 0);
            }
        }
    }
}

#[test]
fn clamp_utf16_cjk_three_byte_ratio_is_not_truncated_prematurely() {
    // Each 3-byte CJK scalar is 1 UTF-16 code unit (3 UTF-8 bytes per UTF-16 unit).
    // Verify `clamp_utf8_utf16` retains all `max_units` CJK chars (3 * max_units bytes).
    let cjk = "日本語漢字仮名".repeat(100); // 700 chars = 2100 UTF-8 bytes = 700 UTF-16 units
    assert_eq!(cjk.len(), 2100);
    assert_eq!(utf16_len(&cjk), 700);

    for cap in [0, 1, 2, 3, 10, 100, 699, 700, 701, usize::MAX] {
        let s_res = clamp_str_utf16(&cjk, cap);
        let b_res = clamp_utf8_utf16(cjk.as_bytes(), cap).unwrap();
        assert_eq!(s_res, b_res, "cap={cap}");

        let expected_chars = cap.min(700);
        assert_eq!(b_res.utf16_len(), expected_chars);
        assert_eq!(b_res.text().len(), expected_chars * 3);
        assert_eq!(b_res.was_truncated(), cap < 700);
    }

    // Exact boundary: 3 * max_units bytes of 3-byte CJK followed by a 4-byte emoji.
    let cjk_then_emoji = format!("{}🦀", "日".repeat(10));
    let fit_3_ratio = clamp_utf8_utf16(cjk_then_emoji.as_bytes(), 10).unwrap();
    assert_eq!(fit_3_ratio.text(), "日".repeat(10));
    assert_eq!(fit_3_ratio.utf16_len(), 10);
    assert_eq!(fit_3_ratio.original_len(), 34);
    assert!(fit_3_ratio.was_truncated());

    let spare_one_unit = clamp_utf8_utf16(cjk_then_emoji.as_bytes(), 11).unwrap();
    assert_eq!(spare_one_unit.text(), "日".repeat(10));
    assert_eq!(spare_one_unit.utf16_len(), 10);
    assert!(spare_one_unit.was_truncated());

    let fits_all = clamp_utf8_utf16(cjk_then_emoji.as_bytes(), 12).unwrap();
    assert_eq!(fits_all.text(), cjk_then_emoji);
    assert_eq!(fits_all.utf16_len(), 12);
    assert!(!fits_all.was_truncated());
}

#[test]
fn clamp_utf16_for_suffix_reserves_units_only_on_truncation() {
    let ascii_long = "abcdefghij".repeat(5);
    let cjk_long = "日本語".repeat(5);
    let samples = [
        "",
        "a",
        "hello",
        "café",
        "日本語",
        "日本語!",
        "🦀",
        "🦀a",
        "a🦀b",
        "a🦀bc",
        "ab🦀",
        "abé",
        "aé€🦀z",
        "€🦀",
        "🦀🦀🦀",
        ascii_long.as_str(),
        cjk_long.as_str(),
    ];

    for sample in samples {
        let total_units = utf16_len(sample);
        let max_values: Vec<usize> = if total_units <= 20 {
            (0..=total_units + 2)
                .chain([usize::MAX / 3, usize::MAX / 3 + 1, usize::MAX])
                .collect()
        } else {
            vec![
                0,
                1,
                2,
                3,
                10,
                total_units - 2,
                total_units - 1,
                total_units,
                total_units + 1,
                usize::MAX,
            ]
        };

        for max_units in max_values {
            for suffix_units in [0, 1, 2, 3, 4, 8, 64, usize::MAX] {
                let s_res = clamp_str_utf16_for_suffix(sample, max_units, suffix_units);
                let b_res = clamp_utf8_utf16_for_suffix(sample.as_bytes(), max_units, suffix_units)
                    .expect("valid UTF-8");
                assert_eq!(
                    s_res, b_res,
                    "sample={sample:?}, max_units={max_units}, suffix_units={suffix_units}"
                );
                assert_eq!(s_res.text().as_ptr(), sample.as_ptr());
                assert_eq!(s_res.original_len(), sample.len());
                assert_eq!(s_res.utf16_len(), s_res.text().encode_utf16().count());

                if suffix_units == 0 {
                    assert_eq!(s_res, clamp_str_utf16(sample, max_units));
                }

                if total_units <= max_units {
                    assert_eq!(s_res.text(), sample);
                    assert_eq!(s_res.utf16_len(), total_units);
                    assert!(!s_res.was_truncated());
                    assert_eq!(s_res.dropped_bytes(), 0);
                } else {
                    assert!(s_res.was_truncated());
                    let expected = clamp_str_utf16(sample, max_units.saturating_sub(suffix_units));
                    assert_eq!(s_res.text(), expected.text());
                    assert_eq!(s_res.utf16_len(), expected.utf16_len());
                    assert_eq!(s_res.dropped_bytes(), sample.len() - expected.text().len());
                    if suffix_units <= max_units {
                        assert!(s_res.utf16_len() + suffix_units <= max_units);
                    } else {
                        assert_eq!(s_res.text(), "");
                        assert_eq!(s_res.utf16_len(), 0);
                    }
                }
            }
        }
    }
}

#[test]
fn clamp_utf8_utf16_matches_std_utf8_errors_small_and_adversarial() {
    let adversarial: &[&[u8]] = &[
        b"\x80",
        b"\xff",
        b"\xc0\xaf",
        b"\xe0\x80\xaf",
        b"\xf0\x80\x80\xaf",
        b"\xed\xa0\x80",
        b"\xed\xbf\xbf",
        b"\xf4\x90\x80\x80",
        b"\xc2",
        b"\xe2\x82",
        b"\xf0\x9f\xa6",
        b"okay\xff",
        b"a\xed\xa0\x80tail",
        b"caf\xc3",
        b"\xe6\x97\xa5\xe6\x9c\xac\xff",
        b"\xe6\x97\xa5\xe6\x9c\xac\xe8\xaa",
        b"\xf0\x9f\xa6\x80\xf0\x9f\xa6",
        b"\xf0\x9f\xa6\x80ok\x80tail",
    ];

    for &bad in adversarial {
        let expected = std::str::from_utf8(bad).unwrap_err();
        for cap in [0, 1, 2, 3, 4, 8, bad.len(), usize::MAX / 3, usize::MAX] {
            let err = clamp_utf8_utf16(bad, cap).unwrap_err();
            assert_eq!(err, expected, "bad={bad:?}, cap={cap}");
            assert_eq!(err.valid_up_to(), expected.valid_up_to());
            assert_eq!(err.error_len(), expected.error_len());

            for suffix in [0, 1, 3, 16, usize::MAX] {
                let s_err = clamp_utf8_utf16_for_suffix(bad, cap, suffix).unwrap_err();
                assert_eq!(s_err, expected, "bad={bad:?}, cap={cap}, suffix={suffix}");
            }
        }
    }
}

#[test]
fn clamp_utf8_utf16_huge_valid_and_invalid_inputs_match_std_exactly() {
    // Exceed `PREFIX_FIRST_MIN_INPUT_BYTES` (64 KiB) to exercise both prefix-first
    // and SIMD tail validation paths in `crate::clamp_utf8`.
    let huge_ascii = vec![b'a'; 70_000];
    let huge_cjk: Vec<u8> = "日本語".as_bytes().repeat(24_000); // 216_000 bytes, 72_000 units
    let huge_emoji: Vec<u8> = "🦀".as_bytes().repeat(20_000); // 80_000 bytes, 40_000 units

    for (label, data) in [
        ("ascii", huge_ascii.as_slice()),
        ("cjk", huge_cjk.as_slice()),
        ("emoji", huge_emoji.as_slice()),
    ] {
        let as_str = std::str::from_utf8(data).unwrap();
        for cap in [0, 1, 10, 500, 1365, 1366, 5000, 100_000, usize::MAX] {
            let s_res = clamp_str_utf16(as_str, cap);
            let b_res = clamp_utf8_utf16(data, cap).unwrap();
            assert_eq!(s_res, b_res, "label={label}, cap={cap}");

            let s_suf = clamp_str_utf16_for_suffix(as_str, cap, 3);
            let b_suf = clamp_utf8_utf16_for_suffix(data, cap, 3).unwrap();
            assert_eq!(s_suf, b_suf, "label={label} suffix, cap={cap}");
        }
    }

    // Inject invalid UTF-8 at start, straddling 3 * max_units, middle, and tail of huge buffers.
    let cap = 500_usize; // raw_cap = 1500
    for (label, base) in [
        ("ascii", &huge_ascii),
        ("cjk", &huge_cjk),
        ("emoji", &huge_emoji),
    ] {
        let len = base.len();
        let error_positions = [
            0,
            1,
            12,
            cap * 3 - 2,
            cap * 3 - 1,
            cap * 3,
            cap * 3 + 1,
            35_000,
            len - 4,
            len - 1,
        ];
        for pos in error_positions {
            let mut corrupted = base.clone();
            corrupted[pos] = 0xFF;
            let expected = std::str::from_utf8(&corrupted).unwrap_err();

            for test_cap in [0, 1, cap, 5000, usize::MAX] {
                let err = clamp_utf8_utf16(&corrupted, test_cap).unwrap_err();
                assert_eq!(
                    err, expected,
                    "label={label}, pos={pos}, test_cap={test_cap}"
                );
                let s_err = clamp_utf8_utf16_for_suffix(&corrupted, test_cap, 3).unwrap_err();
                assert_eq!(
                    s_err, expected,
                    "label={label} suffix, pos={pos}, test_cap={test_cap}"
                );
            }
        }

        // Also test non-0xFF invalid sequences (surrogates, overlongs, out-of-range,
        // lone continuations) past the cap in huge buffers.
        for bad_seq in [
            &b"\xed\xa0\x80"[..],
            &b"\xc0\xaf"[..],
            &b"\xf4\x90\x80\x80"[..],
            &b"\x80"[..],
        ] {
            let mut corrupted_tail = base.clone();
            corrupted_tail.extend_from_slice(bad_seq);
            corrupted_tail.extend_from_slice(b"tail");
            let expected_seq = std::str::from_utf8(&corrupted_tail).unwrap_err();
            for test_cap in [0, 10, cap, usize::MAX] {
                assert_eq!(
                    clamp_utf8_utf16(&corrupted_tail, test_cap).unwrap_err(),
                    expected_seq
                );
                assert_eq!(
                    clamp_utf8_utf16_for_suffix(&corrupted_tail, test_cap, 2).unwrap_err(),
                    expected_seq
                );
            }
        }

        // Also test truncated multi-byte sequence at the very end of a huge buffer.
        let mut truncated_end = base.clone();
        truncated_end.extend_from_slice(&[0xF0, 0x9F, 0xA6]);
        let expected_eof = std::str::from_utf8(&truncated_end).unwrap_err();
        assert_eq!(expected_eof.error_len(), None);
        for test_cap in [0, 10, cap, usize::MAX] {
            assert_eq!(
                clamp_utf8_utf16(&truncated_end, test_cap).unwrap_err(),
                expected_eof
            );
            assert_eq!(
                clamp_utf8_utf16_for_suffix(&truncated_end, test_cap, 2).unwrap_err(),
                expected_eof
            );
        }
    }
}

#[test]
fn result_traits_const_accessors_and_metadata_only_debug() {
    let secret = "opaque-payload-token-9f3a🦀";
    let res = clamp_str_utf16(secret, 26);
    assert_eq!(res.text(), "opaque-payload-token-9f3a");
    assert_eq!(
        check_result_const_accessors(&res),
        (25, secret.len(), true, 4)
    );

    // AsRef<str>, AsRef<[u8]>, Display
    let as_str: &str = res.as_ref();
    let as_bytes: &[u8] = res.as_ref();
    assert_eq!(as_str, res.text());
    assert_eq!(as_bytes, res.text().as_bytes());
    assert_eq!(format!("{res}"), res.text());

    // Clone, Copy, PartialEq, Eq, Hash
    let copied = res;
    let cloned = clone_value(&res);
    assert_eq!(res, copied);
    assert_eq!(res, cloned);
    assert_eq!(hash_of(&res), hash_of(&copied));
    assert_eq!(hash_of(&res), hash_of(&cloned));

    let same_prefix_diff_original = clamp_str_utf16("opaque-payload-token-9f3a", 26);
    assert_eq!(res.text(), same_prefix_diff_original.text());
    assert_ne!(res, same_prefix_diff_original);

    let mut set = HashSet::new();
    assert!(set.insert(res));
    assert!(!set.insert(copied));
    assert!(set.insert(same_prefix_diff_original));
    assert_eq!(set.len(), 2);

    // Metadata-only Debug: NEVER leaks borrowed text, includes metadata and `..`.
    for rendered in [format!("{res:?}"), format!("{res:#?}")] {
        assert!(!rendered.contains("opaque"));
        assert!(!rendered.contains("payload"));
        assert!(!rendered.contains("token"));
        assert!(!rendered.contains("9f3a"));
        assert!(!rendered.contains('🦀'));
        assert!(rendered.contains("Utf16ClampResult"));
        assert!(rendered.contains("retained_bytes"));
        assert!(rendered.contains("utf16_len"));
        assert!(rendered.contains("original_len"));
        assert!(rendered.contains(".."));
    }
}

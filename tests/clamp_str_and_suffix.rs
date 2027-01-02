use strfence::{
    ClampResult, clamp_str, clamp_str_chars, clamp_str_chars_for_suffix, clamp_str_for_suffix,
    clamp_utf8, clamp_utf8_chars, clamp_utf8_chars_for_suffix, clamp_utf8_for_suffix,
    floor_char_boundary, floor_char_boundary_utf8, truncate_str_chars,
    truncate_str_chars_for_suffix, truncate_str_for_suffix, truncate_utf8_chars,
    truncate_utf8_chars_for_suffix, truncate_utf8_for_suffix,
};

const CONST_BOUNDARY_CHECK: usize = floor_char_boundary("café", 4);
const CONST_BOUNDARY_CHECK_UTF8: usize = floor_char_boundary_utf8(b"caf\xC3\xA9", 4);

#[test]
fn floor_char_boundary_matches_is_char_boundary_and_works_in_const() {
    assert_eq!(CONST_BOUNDARY_CHECK, 3);
    assert_eq!(CONST_BOUNDARY_CHECK_UTF8, 3);

    for input in [
        "",
        "a",
        "ascii-only-1234",
        "é",
        "€",
        "🦀",
        "Aé€🦀z",
        "e\u{0301}👨‍👩‍👧‍👦🇺🇸",
        "\u{0080}\u{07ff}\u{0800}\u{ffff}\u{10000}\u{10ffff}",
    ] {
        for idx in (0..=input.len() + 2).chain([usize::MAX]) {
            let mut expected = idx.min(input.len());
            while !input.is_char_boundary(expected) {
                expected -= 1;
            }
            assert_eq!(
                floor_char_boundary(input, idx),
                expected,
                "input={input:?}, idx={idx}"
            );
            assert_eq!(
                floor_char_boundary_utf8(input.as_bytes(), idx),
                expected,
                "input={input:?}, idx={idx}"
            );
        }
    }
}

#[test]
fn floor_char_boundary_utf8_is_total_on_malformed_bytes() {
    for bytes in [
        &b""[..],
        b"\x80",
        b"\x80\x80\x80\x80\x80\x80",
        b"a\x80\x80\x80\x80\x80b",
        b"\xff\xfe",
        b"caf\xc3",
    ] {
        for idx in (0..=bytes.len() + 2).chain([usize::MAX]) {
            let end = floor_char_boundary_utf8(bytes, idx);
            assert!(end <= idx.min(bytes.len()), "bytes={bytes:?}, idx={idx}");
        }
    }
}

const fn check_dropped_const(r: &ClampResult<'_>) -> usize {
    r.dropped_bytes()
}

#[test]
fn clamp_str_matches_clamp_utf8_and_trait_impls() {
    for input in ["", "hello", "café", "Aé€🦀z", "e\u{0301}\0\x1b\u{202e}"] {
        for cap in (0..=input.len() + 2).chain([usize::MAX]) {
            let from_str = clamp_str(input, cap);
            let from_bytes = clamp_utf8(input.as_bytes(), cap).unwrap();

            assert_eq!(from_str, from_bytes, "input={input:?}, cap={cap}");
            assert_eq!(from_str.text().as_ptr(), input.as_ptr());
            assert_eq!(
                from_str.dropped_bytes(),
                input.len() - from_str.text().len()
            );
            assert_eq!(from_str.as_ref() as &str, from_str.text());
            assert_eq!(from_str.as_ref() as &[u8], from_str.text().as_bytes());
            assert_eq!(format!("{from_str}"), from_str.text());
        }
    }

    let res = clamp_str("a🦀", 4);
    assert_eq!(check_dropped_const(&res), 4);
}

#[test]
fn clamp_for_suffix_reserves_budget_only_when_truncated() {
    let inputs = ["", "a", "hello", "café", "café world", "🦀🦀🦀"];

    for input in inputs {
        for max_bytes in (0..=input.len() + 2).chain([usize::MAX]) {
            for suffix_bytes in [0, 1, 2, 3, 4, 8, 32, usize::MAX] {
                let s_res = clamp_str_for_suffix(input, max_bytes, suffix_bytes);
                let b_res = clamp_utf8_for_suffix(input.as_bytes(), max_bytes, suffix_bytes)
                    .expect("valid UTF-8");
                assert_eq!(s_res, b_res);
                assert_eq!(s_res.original_len(), input.len());

                if input.len() <= max_bytes {
                    assert_eq!(s_res.text(), input);
                    assert!(!s_res.was_truncated());
                    assert_eq!(s_res.dropped_bytes(), 0);
                } else {
                    assert!(s_res.was_truncated());
                    let prefix_cap = max_bytes.saturating_sub(suffix_bytes);
                    assert_eq!(s_res.text(), clamp_str(input, prefix_cap).text());
                    if suffix_bytes <= max_bytes {
                        assert!(s_res.text().len() + suffix_bytes <= max_bytes);
                    } else {
                        assert_eq!(s_res.text(), "");
                    }
                }
            }
        }
    }

    // Invalid UTF-8 anywhere in the slice must still fail identically to std::str::from_utf8.
    for &bad in &[
        &b"\xff"[..],
        b"ok\xff",
        b"abcdef\xed\xa0\x80tail",
        b"ab\xf0\x9f",
    ] {
        let expected = std::str::from_utf8(bad).unwrap_err();
        for max_bytes in [0, 1, 2, 4, bad.len(), usize::MAX] {
            for suffix_bytes in [0, 3, 64] {
                let err = clamp_utf8_for_suffix(bad, max_bytes, suffix_bytes).unwrap_err();
                assert_eq!(err, expected);
            }
        }
    }
}

#[test]
fn clamp_str_chars_bounds_scalar_count_in_single_pass() {
    for input in ["", "a", "hello", "aé€🦀z", "👨‍👩‍👧‍👦", "\0\x1b\u{202e}é"]
    {
        let total_chars = input.chars().count();
        for max_chars in (0..=total_chars + 2).chain([usize::MAX]) {
            let res = clamp_str_chars(input, max_chars);
            let expected: String = input.chars().take(max_chars).collect();

            assert_eq!(
                res.text(),
                expected,
                "input={input:?}, max_chars={max_chars}"
            );
            assert_eq!(res.text().as_ptr(), input.as_ptr());
            assert_eq!(res.original_len(), input.len());
            assert_eq!(res.was_truncated(), max_chars < total_chars);
            assert_eq!(res.dropped_bytes(), input.len() - expected.len());
        }
    }
}

#[test]
fn clamp_str_chars_for_suffix_reserves_scalars_only_when_truncated() {
    for input in ["", "a", "ab", "hello", "aé€🦀z", "👨‍👩‍👧‍👦", "\0\x1b\u{202e}é"]
    {
        let total_chars = input.chars().count();
        for max_chars in (0..=total_chars + 2).chain([usize::MAX]) {
            for suffix_chars in [0, 1, 2, 3, 4, 8, usize::MAX] {
                let res = clamp_str_chars_for_suffix(input, max_chars, suffix_chars);
                assert_eq!(res.text().as_ptr(), input.as_ptr());
                assert_eq!(res.original_len(), input.len());

                if suffix_chars == 0 {
                    assert_eq!(res, clamp_str_chars(input, max_chars));
                }

                if total_chars <= max_chars {
                    assert_eq!(
                        res.text(),
                        input,
                        "input={input:?}, max_chars={max_chars}, suffix_chars={suffix_chars}"
                    );
                    assert!(!res.was_truncated());
                    assert_eq!(res.dropped_bytes(), 0);
                } else {
                    assert!(res.was_truncated());
                    let expected_chars = max_chars.saturating_sub(suffix_chars);
                    let expected: String = input.chars().take(expected_chars).collect();
                    assert_eq!(
                        res.text(),
                        expected,
                        "input={input:?}, max_chars={max_chars}, suffix_chars={suffix_chars}"
                    );
                    assert_eq!(res.dropped_bytes(), input.len() - expected.len());
                    if suffix_chars <= max_chars {
                        assert_eq!(res.text().chars().count() + suffix_chars, max_chars);
                    } else {
                        assert_eq!(res.text(), "");
                    }
                }
            }
        }
    }
}

const CHAR_SAMPLES: [&str; 7] = [
    "",
    "hello",
    "caf\u{e9}",
    "a\u{e9}\u{20ac}\u{1f980}z",
    "\u{1f980}\u{1f980}\u{1f980}",
    "e\u{301}\0\x1b\u{202e}",
    "\u{65e5}\u{672c}\u{8a9e} and a longer ascii tail",
];

#[test]
fn clamp_utf8_chars_matches_the_str_form_for_every_cap() {
    for input in CHAR_SAMPLES {
        let bytes = input.as_bytes();
        let scalars = input.chars().count();
        // `usize::MAX / 4 + 1` scalars would need more bytes than a `usize` can count.
        let huge_caps = [usize::MAX / 4, usize::MAX / 4 + 1, usize::MAX];
        for cap in (0..=scalars + 2).chain(huge_caps) {
            let clamped = clamp_utf8_chars(bytes, cap).unwrap();
            assert_eq!(clamped, clamp_str_chars(input, cap), "{input:?}, cap={cap}");
            assert_eq!(clamped.text().as_ptr(), bytes.as_ptr());
            for suffix in [0, 1, 3, scalars, usize::MAX] {
                let clamped = clamp_utf8_chars_for_suffix(bytes, cap, suffix).unwrap();
                assert_eq!(
                    clamped,
                    clamp_str_chars_for_suffix(input, cap, suffix),
                    "{input:?}, cap={cap}, suffix={suffix}"
                );
                assert_eq!(clamped.text().as_ptr(), bytes.as_ptr());
            }
        }
    }

    // One MiB, where the cap is found in a prefix and the rest is only validated.
    let huge = "a\u{e9}\u{20ac}\u{1f980}".repeat(1_048_576 / 10 + 1);
    for cap in [0, 1, 4, 100, 4096, huge.chars().count(), usize::MAX] {
        assert_eq!(
            clamp_utf8_chars(huge.as_bytes(), cap).unwrap(),
            clamp_str_chars(&huge, cap)
        );
        assert_eq!(
            clamp_utf8_chars_for_suffix(huge.as_bytes(), cap, 3).unwrap(),
            clamp_str_chars_for_suffix(&huge, cap, 3)
        );
    }
}

#[test]
fn clamp_utf8_chars_reports_the_exact_utf8_error_anywhere_in_the_input() {
    let mut late = b"ok ".repeat(50_000);
    late.extend_from_slice(b"\xed\xa0\x80tail");
    for bad in [
        &b"\xff"[..],
        b"ok\xff",
        b"caf\xc3",
        b"caf\xc3tail",
        b"\xf0\x9f\xa6",
        &late,
    ] {
        let expected = std::str::from_utf8(bad).unwrap_err();
        for cap in [0, 1, 2, 3, 100, usize::MAX] {
            assert_eq!(clamp_utf8_chars(bad, cap).unwrap_err(), expected);
            for suffix in [0, 3, usize::MAX] {
                assert_eq!(
                    clamp_utf8_chars_for_suffix(bad, cap, suffix).unwrap_err(),
                    expected
                );
            }
        }
    }
}

#[test]
fn truncate_suffix_and_char_names_match_the_clamp_names() {
    for (input, cap, suffix) in [
        ("hello", 5, 3),
        ("caf\u{e9} world", 7, 3),
        ("a\u{e9}\u{20ac}\u{1f980}z", 5, 3),
        ("a\u{e9}\u{20ac}\u{1f980}z", 4, 3),
        ("hello", 2, 5),
    ] {
        let bytes = input.as_bytes();
        let by_bytes = clamp_str_for_suffix(input, cap, suffix);
        assert_eq!(truncate_str_for_suffix(input, cap, suffix), by_bytes);
        assert_eq!(truncate_utf8_for_suffix(bytes, cap, suffix), Ok(by_bytes));
        let by_chars = clamp_str_chars(input, cap);
        assert_eq!(truncate_str_chars(input, cap), by_chars);
        assert_eq!(truncate_utf8_chars(bytes, cap), Ok(by_chars));
        let by_chars = clamp_str_chars_for_suffix(input, cap, suffix);
        assert_eq!(truncate_str_chars_for_suffix(input, cap, suffix), by_chars);
        assert_eq!(
            truncate_utf8_chars_for_suffix(bytes, cap, suffix),
            Ok(by_chars)
        );
    }

    let mixed = "a\u{e9}\u{20ac}\u{1f980}z";
    assert_eq!(truncate_str_chars(mixed, 3).text(), "a\u{e9}\u{20ac}");
    assert_eq!(truncate_str_chars_for_suffix(mixed, 4, 3).text(), "a");

    for bad in [&b"ok\xff"[..], b"caf\xc3"] {
        let expected = std::str::from_utf8(bad).unwrap_err();
        assert_eq!(truncate_utf8_for_suffix(bad, 1, 3), Err(expected));
        assert_eq!(truncate_utf8_chars(bad, 1), Err(expected));
        assert_eq!(truncate_utf8_chars_for_suffix(bad, 1, 3), Err(expected));
    }
}

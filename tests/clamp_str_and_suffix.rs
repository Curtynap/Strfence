use strfence::{
    ClampResult, clamp_str, clamp_str_chars, clamp_str_chars_for_suffix, clamp_str_for_suffix,
    clamp_utf8, clamp_utf8_for_suffix, floor_char_boundary,
};

const CONST_BOUNDARY_CHECK: usize = floor_char_boundary("café", 4);

#[test]
fn floor_char_boundary_matches_is_char_boundary_and_works_in_const() {
    assert_eq!(CONST_BOUNDARY_CHECK, 3);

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

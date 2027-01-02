use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use strfence::ClampResult;
use strfence::hygiene::{
    contains_bare_cr, contains_line_separator_control, contains_unsafe_display_control,
};
use strfence::preview::{
    clamp_str_lines, clamp_str_lines_for_suffix, clamp_str_max_lines,
    clamp_str_max_lines_for_suffix, clamp_str_words, clamp_str_words_for_suffix, clamp_utf8_lines,
    clamp_utf8_lines_for_suffix, clamp_utf8_max_lines, clamp_utf8_max_lines_for_suffix,
    clamp_utf8_words, clamp_utf8_words_for_suffix,
};

const fn check_result_const_accessors(r: &ClampResult<'_>) -> (usize, usize, bool, usize) {
    (
        r.text().len(),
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

fn has_orphan_cr(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes
        .iter()
        .enumerate()
        .any(|(i, &b)| b == b'\r' && bytes.get(i + 1) != Some(&b'\n'))
}

#[test]
fn clamp_lines_lf_and_crlf_step_by_step_with_zero_orphan_cr() {
    // LF multi-line input: "abc\ndef\nghi" (11 bytes)
    let lf = "abc\ndef\nghi";
    let expected_lf: &[(usize, &str)] = &[
        (0, ""),
        (1, "a"),
        (2, "ab"),
        (3, "abc"),
        (4, "abc"),
        (5, "abc"),
        (6, "abc"),
        (7, "abc\ndef"),
        (8, "abc\ndef"),
        (9, "abc\ndef"),
        (10, "abc\ndef"),
        (11, "abc\ndef\nghi"),
        (12, "abc\ndef\nghi"),
    ];
    for &(cap, want) in expected_lf {
        let s = clamp_str_lines(lf, cap);
        let b = clamp_utf8_lines(lf.as_bytes(), cap).unwrap();
        assert_eq!(s, b, "lf cap={cap}");
        assert_eq!(s.text(), want, "lf cap={cap}");
        assert_eq!(s.text().as_ptr(), lf.as_ptr());
        assert_eq!(s.original_len(), lf.len());
        assert_eq!(s.was_truncated(), cap < lf.len());
        assert_eq!(s.dropped_bytes(), lf.len() - want.len());
    }

    // CRLF multi-line input: "abc\r\ndef\r\nghi" (13 bytes)
    // Byte 4 lands directly between `\r` (3) and `\n` (4); byte 9 lands directly
    // between `\r` (8) and `\n` (9). Neither may leave an orphan `\r`.
    let crlf = "abc\r\ndef\r\nghi";
    let expected_crlf: &[(usize, &str)] = &[
        (0, ""),
        (1, "a"),
        (2, "ab"),
        (3, "abc"),
        (4, "abc"),
        (5, "abc"),
        (6, "abc"),
        (7, "abc"),
        (8, "abc\r\ndef"),
        (9, "abc\r\ndef"),
        (10, "abc\r\ndef"),
        (11, "abc\r\ndef"),
        (12, "abc\r\ndef"),
        (13, "abc\r\ndef\r\nghi"),
        (14, "abc\r\ndef\r\nghi"),
    ];
    for &(cap, want) in expected_crlf {
        let s = clamp_str_lines(crlf, cap);
        let b = clamp_utf8_lines(crlf.as_bytes(), cap).unwrap();
        assert_eq!(s, b, "crlf cap={cap}");
        assert_eq!(s.text(), want, "crlf cap={cap}");
        assert!(
            !has_orphan_cr(s.text()),
            "orphan CR at cap={cap}: {:?}",
            s.text()
        );
        assert_eq!(s.text().as_ptr(), crlf.as_ptr());
        assert_eq!(s.original_len(), crlf.len());
        assert_eq!(s.was_truncated(), cap < crlf.len());
        assert_eq!(s.dropped_bytes(), crlf.len() - want.len());
    }

    // Multi-byte UTF-8 immediately adjacent to CRLF boundaries.
    let mb_crlf = "café\r\n🦀\r\n日";
    assert!(!has_orphan_cr(mb_crlf));
    for cap in (0..=mb_crlf.len() + 2).chain([usize::MAX]) {
        let s = clamp_str_lines(mb_crlf, cap);
        let b = clamp_utf8_lines(mb_crlf.as_bytes(), cap).unwrap();
        assert_eq!(s, b, "mb_crlf cap={cap}");
        assert!(s.text().len() <= cap);
        assert!(
            !has_orphan_cr(s.text()),
            "orphan CR at cap={cap}: {:?}",
            s.text()
        );
        assert_eq!(s.text().as_ptr(), mb_crlf.as_ptr());
    }
    // "café" (5 bytes) + "\r\n" (2 bytes): cap 5 is before `\r\n`, cap 6 splits `\r\n`.
    assert_eq!(clamp_str_lines(mb_crlf, 5).text(), "café");
    assert_eq!(clamp_str_lines(mb_crlf, 6).text(), "café");
    assert_eq!(clamp_str_lines(mb_crlf, 7).text(), "café");
    // "café\r\n🦀" = 11 bytes; cap 11 is before 2nd `\r\n`, cap 12 splits 2nd `\r\n`.
    assert_eq!(clamp_str_lines(mb_crlf, 11).text(), "café\r\n🦀");
    assert_eq!(clamp_str_lines(mb_crlf, 12).text(), "café\r\n🦀");
    assert_eq!(clamp_str_lines(mb_crlf, 13).text(), "café\r\n🦀");
}

#[test]
fn clamp_lines_exact_fits_oversized_first_line_and_leading_newlines() {
    // Empty input
    for cap in [0, 1, 16, usize::MAX] {
        let s = clamp_str_lines("", cap);
        let b = clamp_utf8_lines(b"", cap).unwrap();
        assert_eq!(s, b);
        assert_eq!(s.text(), "");
        assert_eq!(s.original_len(), 0);
        assert!(!s.was_truncated());
        assert_eq!(s.dropped_bytes(), 0);
    }

    // Trailing terminator exact fit vs 1 byte short
    assert_eq!(clamp_str_lines("abc\n", 3).text(), "abc");
    assert!(clamp_str_lines("abc\n", 3).was_truncated());
    assert_eq!(clamp_str_lines("abc\n", 4).text(), "abc\n");
    assert!(!clamp_str_lines("abc\n", 4).was_truncated());

    assert_eq!(clamp_str_lines("abc\r\n", 3).text(), "abc");
    assert_eq!(clamp_str_lines("abc\r\n", 4).text(), "abc");
    assert!(!has_orphan_cr(clamp_str_lines("abc\r\n", 4).text()));
    assert_eq!(clamp_str_lines("abc\r\n", 5).text(), "abc\r\n");
    assert!(!clamp_str_lines("abc\r\n", 5).was_truncated());

    // Oversized first line falls back to scalar boundary (including multi-byte scalars)
    assert_eq!(clamp_str_lines("café-overflow\nsecond", 4).text(), "caf");
    assert_eq!(clamp_str_lines("🦀\nsecond", 0).text(), "");
    assert_eq!(clamp_str_lines("🦀\nsecond", 1).text(), "");
    assert_eq!(clamp_str_lines("🦀\nsecond", 2).text(), "");
    assert_eq!(clamp_str_lines("🦀\nsecond", 3).text(), "");
    assert_eq!(clamp_str_lines("🦀\nsecond", 4).text(), "🦀");

    // Leading LF edge cases: when `line_end == 0` and `limit > 0`, falls back to scalar boundary.
    assert_eq!(clamp_str_lines("\nabcdef", 0).text(), "");
    assert_eq!(clamp_str_lines("\nabcdef", 1).text(), "\n");
    assert_eq!(clamp_str_lines("\nabcdef", 4).text(), "\nabc");
    assert_eq!(clamp_str_lines("\nabcdef", 7).text(), "\nabcdef");
    assert!(!clamp_str_lines("\nabcdef", 7).was_truncated());

    // Double leading LF has a non-empty boundary at byte 1 (`"\n"`).
    assert_eq!(clamp_str_lines("\n\nabcdef", 1).text(), "\n");
    assert_eq!(clamp_str_lines("\n\nabcdef", 2).text(), "\n");
    assert_eq!(clamp_str_lines("\n\nabcdef", 4).text(), "\n");

    // Leading CRLF: cap 1 splits `\r\n`, so backing up avoids an orphan `\r`.
    assert_eq!(clamp_str_lines("\r\nabcdef", 0).text(), "");
    assert_eq!(clamp_str_lines("\r\nabcdef", 1).text(), "");
    assert!(!has_orphan_cr(clamp_str_lines("\r\nabcdef", 1).text()));
    assert_eq!(clamp_str_lines("\r\nabcdef", 2).text(), "\r\n");
    assert_eq!(clamp_str_lines("\r\nabcdef", 4).text(), "\r\nab");
    assert_eq!(clamp_str_lines("\r\nabcdef", 8).text(), "\r\nabcdef");

    // Double leading CRLF: zero orphan CR at every single byte cap.
    let dbl_crlf = "\r\n\r\nabc";
    for cap in (0..=dbl_crlf.len() + 1).chain([usize::MAX]) {
        let s = clamp_str_lines(dbl_crlf, cap);
        let b = clamp_utf8_lines(dbl_crlf.as_bytes(), cap).unwrap();
        assert_eq!(s, b, "dbl_crlf cap={cap}");
        assert!(
            !has_orphan_cr(s.text()),
            "orphan CR at cap={cap}: {:?}",
            s.text()
        );
    }
    assert_eq!(clamp_str_lines(dbl_crlf, 1).text(), "");
    assert_eq!(clamp_str_lines(dbl_crlf, 2).text(), "\r\n");
    assert_eq!(clamp_str_lines(dbl_crlf, 3).text(), "\r\n");
    assert_eq!(clamp_str_lines(dbl_crlf, 5).text(), "\r\n");

    // Content `\r` immediately before `\r\n`: strips only the `\r` of `\r\n`.
    assert_eq!(clamp_str_lines("abc\r\r\ndef", 4).text(), "abc\r");
    assert_eq!(clamp_str_lines("abc\r\r\ndef", 5).text(), "abc\r");
    assert_eq!(clamp_str_lines("abc\r\r\ndef", 6).text(), "abc\r");

    // Bare `\r` without `\n` is not treated as a CRLF sequence.
    assert_eq!(clamp_str_lines("a\rb", 2).text(), "a\r");
}

#[test]
fn clamp_max_lines_bounds_both_lines_and_bytes() {
    // Line cap wins vs byte cap wins
    let text = "alpha\nbeta\ngamma\ndelta";
    assert_eq!(clamp_str_max_lines(text, 0, 100).text(), "");
    assert!(clamp_str_max_lines(text, 0, 100).was_truncated());
    assert_eq!(clamp_str_max_lines(text, 10, 0).text(), "");
    assert!(clamp_str_max_lines(text, 10, 0).was_truncated());

    // Line cap wins
    assert_eq!(clamp_str_max_lines(text, 1, 100).text(), "alpha");
    assert_eq!(clamp_str_max_lines(text, 2, 100).text(), "alpha\nbeta");
    assert_eq!(
        clamp_str_max_lines(text, 3, 100).text(),
        "alpha\nbeta\ngamma"
    );
    assert_eq!(clamp_str_max_lines(text, 4, 100).text(), text);
    assert!(!clamp_str_max_lines(text, 4, 100).was_truncated());

    // Byte cap wins
    assert_eq!(clamp_str_max_lines(text, 10, 8).text(), "alpha");
    assert_eq!(clamp_str_max_lines(text, 10, 10).text(), "alpha\nbeta");
    assert_eq!(clamp_str_max_lines(text, 10, 3).text(), "alp");

    // CRLF line cap and byte cap interaction
    let crlf = "alpha\r\nbeta\r\ngamma";
    assert_eq!(clamp_str_max_lines(crlf, 1, 100).text(), "alpha");
    assert_eq!(clamp_str_max_lines(crlf, 2, 100).text(), "alpha\r\nbeta");
    assert_eq!(clamp_str_max_lines(crlf, 3, 100).text(), crlf);
    assert!(!clamp_str_max_lines(crlf, 3, 100).was_truncated());
    // Byte cap lands between `\r` and `\n` of line 1 (byte 6) or line 2 (byte 12)
    assert_eq!(clamp_str_max_lines(crlf, 5, 6).text(), "alpha");
    assert_eq!(clamp_str_max_lines(crlf, 5, 12).text(), "alpha\r\nbeta");

    // Trailing newline counts as terminating the last line, matching `str::lines().count()`.
    assert_eq!(clamp_str_max_lines("a\nb\n", 2, 10).text(), "a\nb\n");
    assert!(!clamp_str_max_lines("a\nb\n", 2, 10).was_truncated());
    assert_eq!(clamp_str_max_lines("a\nb\n", 1, 10).text(), "a");
    assert!(clamp_str_max_lines("a\nb\n", 1, 10).was_truncated());
    assert_eq!(
        clamp_str_max_lines("a\r\nb\r\n", 2, 10).text(),
        "a\r\nb\r\n"
    );
    assert!(!clamp_str_max_lines("a\r\nb\r\n", 2, 10).was_truncated());
    assert_eq!(clamp_str_max_lines("a\r\nb\r\n", 1, 10).text(), "a");

    // Leading empty line with `max_lines = 1` strictly enforces `<= 1` line.
    assert_eq!(clamp_str_max_lines("\nabcdef", 1, 100).text(), "");
    assert_eq!(clamp_str_max_lines("\nabcdef", 1, 4).text(), "");
    assert_eq!(clamp_str_max_lines("\r\nabcdef", 1, 100).text(), "");
    assert_eq!(clamp_str_max_lines("\r\nabcdef", 1, 4).text(), "");
    assert_eq!(clamp_str_max_lines("\nabcdef", 2, 4).text(), "\nabc");

    // Exhaustive invariant sweep across LF, CRLF, leading/trailing newlines, and multi-byte UTF-8.
    let samples = [
        "",
        "x",
        "\n",
        "\r\n",
        "\n\n",
        "\r\n\r\n",
        "a\n",
        "a\r\n",
        "a\nb\n",
        "a\r\nb\r\n",
        "a\nb\nc",
        "a\r\nb\r\nc",
        "\nabcdef",
        "\r\nabcdef",
        "café\r\n🦀\r\n日\r\n",
        "🦀\nfoo\nbar",
    ];
    for sample in samples {
        let total_lines = sample.lines().count();
        let clean_crlf = !has_orphan_cr(sample);
        for max_lines in (0..=total_lines + 2).chain([usize::MAX]) {
            for max_bytes in (0..=sample.len() + 2).chain([usize::MAX]) {
                let s = clamp_str_max_lines(sample, max_lines, max_bytes);
                let b = clamp_utf8_max_lines(sample.as_bytes(), max_lines, max_bytes).unwrap();
                assert_eq!(
                    s, b,
                    "sample={sample:?}, max_lines={max_lines}, max_bytes={max_bytes}"
                );
                assert_eq!(s.text().as_ptr(), sample.as_ptr());
                assert_eq!(s.original_len(), sample.len());
                assert!(s.text().len() <= max_bytes);
                assert!(
                    s.text().lines().count() <= max_lines,
                    "exceeded max_lines={max_lines} on {sample:?} (cap={max_bytes}): got {:?}",
                    s.text()
                );
                if clean_crlf {
                    assert!(
                        !has_orphan_cr(s.text()),
                        "orphan CR on {sample:?} (max_lines={max_lines}, max_bytes={max_bytes}): {:?}",
                        s.text()
                    );
                }
                let fits_all = sample.len() <= max_bytes && total_lines <= max_lines;
                assert_eq!(
                    !s.was_truncated(),
                    fits_all,
                    "sample={sample:?}, max_lines={max_lines}, max_bytes={max_bytes}, got={:?}",
                    s.text()
                );
                assert_eq!(s.dropped_bytes(), sample.len() - s.text().len());
            }
        }
    }
}

#[test]
fn clamp_words_ascii_unicode_whitespace_and_fallbacks() {
    // Standard ASCII multi-word preview
    let sentence = "hello   world\tfoo\nbar";
    let expected: &[(usize, &str)] = &[
        (0, ""),
        (1, "h"),
        (4, "hell"),
        (5, "hello"),
        (6, "hello"),
        (7, "hello"),
        (8, "hello"),
        (9, "hello"),
        (12, "hello"),
        (13, "hello   world"),
        (14, "hello   world"),
        (16, "hello   world"),
        (17, "hello   world\tfoo"),
        (18, "hello   world\tfoo"),
        (20, "hello   world\tfoo"),
        (21, sentence),
        (22, sentence),
    ];
    for &(cap, want) in expected {
        let s = clamp_str_words(sentence, cap);
        let b = clamp_utf8_words(sentence.as_bytes(), cap).unwrap();
        assert_eq!(s, b, "sentence cap={cap}");
        assert_eq!(s.text(), want, "sentence cap={cap}");
        assert_eq!(s.text().as_ptr(), sentence.as_ptr());
        assert_eq!(s.original_len(), sentence.len());
        assert_eq!(s.was_truncated(), cap < sentence.len());
    }

    // Unicode whitespace: NBSP (U+00A0, 2 bytes) and ideographic space (U+3000, 3 bytes)
    let nbsp = "alpha\u{00A0}beta";
    assert_eq!(clamp_str_words(nbsp, 5).text(), "alpha");
    assert_eq!(clamp_str_words(nbsp, 6).text(), "alpha");
    assert_eq!(clamp_str_words(nbsp, 7).text(), "alpha");
    assert_eq!(clamp_str_words(nbsp, 9).text(), "alpha");
    assert_eq!(clamp_str_words(nbsp, nbsp.len()).text(), nbsp);

    let cjk_space = "日本\u{3000}語";
    assert_eq!(clamp_str_words(cjk_space, 6).text(), "日本");
    assert_eq!(clamp_str_words(cjk_space, 7).text(), "日本");
    assert_eq!(clamp_str_words(cjk_space, 8).text(), "日本");
    assert_eq!(clamp_str_words(cjk_space, 9).text(), "日本");
    assert_eq!(clamp_str_words(cjk_space, 11).text(), "日本");
    assert_eq!(
        clamp_str_words(cjk_space, cjk_space.len()).text(),
        cjk_space
    );

    // Mixed ASCII and Unicode whitespace run
    let mixed = "café \t\u{00A0}\u{3000}\u{2003}\r\nlatte";
    for cap in 5..mixed.len() {
        let s = clamp_str_words(mixed, cap);
        let b = clamp_utf8_words(mixed.as_bytes(), cap).unwrap();
        assert_eq!(s, b, "mixed cap={cap}");
        assert_eq!(s.text(), "café", "mixed cap={cap}");
    }

    // Leading whitespace preserved when a complete first word fits; falls back when not.
    let indented = "   hello world";
    assert_eq!(clamp_str_words(indented, 2).text(), "  ");
    assert_eq!(clamp_str_words(indented, 3).text(), "   ");
    assert_eq!(clamp_str_words(indented, 6).text(), "   hel");
    assert_eq!(clamp_str_words(indented, 8).text(), "   hello");
    assert_eq!(clamp_str_words(indented, 10).text(), "   hello");
    assert_eq!(clamp_str_words(indented, indented.len()).text(), indented);

    // Single long token (ASCII and multi-byte) falls back to Unicode scalar boundary.
    assert_eq!(clamp_str_words("supercalifragilistic", 5).text(), "super");
    assert_eq!(clamp_str_words("café-token", 4).text(), "caf");
    assert_eq!(clamp_str_words("🦀token", 0).text(), "");
    assert_eq!(clamp_str_words("🦀token", 2).text(), "");
    assert_eq!(clamp_str_words("🦀token", 4).text(), "🦀");

    // Exhaustive `str` vs `utf8` parity sweep across diverse inputs.
    let samples = [
        "",
        " ",
        "   ",
        "word",
        "hello world",
        "hello   world",
        "   hello world",
        "café\u{00A0}latte\u{3000}🦀",
        "a 🦀b",
        "🦀 ",
        "foo\r\nbar\tbaz",
        "a\u{2028}b\u{2029}c",
    ];
    for sample in samples {
        for cap in (0..=sample.len() + 2).chain([usize::MAX]) {
            let s = clamp_str_words(sample, cap);
            let b = clamp_utf8_words(sample.as_bytes(), cap).unwrap();
            assert_eq!(s, b, "sample={sample:?}, cap={cap}");
            assert_eq!(s.text().as_ptr(), sample.as_ptr());
            assert!(s.text().len() <= cap);
            assert_eq!(s.original_len(), sample.len());
            assert_eq!(s.was_truncated(), cap < sample.len());
            assert_eq!(s.dropped_bytes(), sample.len() - s.text().len());
        }
    }
}

#[test]
fn suffix_variants_reserve_only_when_truncated() {
    let line_samples = [
        "",
        "a",
        "one\ntwo",
        "one\r\ntwo\r\nthree",
        "café\r\n🦀\r\nend",
        "\r\nabcdef",
    ];
    for sample in line_samples {
        let clean_crlf = !has_orphan_cr(sample);
        for max_bytes in (0..=sample.len() + 2).chain([usize::MAX]) {
            for suffix_bytes in [0, 1, 3, 4, 8, 64, usize::MAX] {
                let s = clamp_str_lines_for_suffix(sample, max_bytes, suffix_bytes);
                let b = clamp_utf8_lines_for_suffix(sample.as_bytes(), max_bytes, suffix_bytes)
                    .unwrap();
                assert_eq!(
                    s, b,
                    "lines suffix sample={sample:?}, max={max_bytes}, suf={suffix_bytes}"
                );
                assert_eq!(s.text().as_ptr(), sample.as_ptr());
                assert_eq!(s.original_len(), sample.len());
                if clean_crlf {
                    assert!(!has_orphan_cr(s.text()));
                }
                if suffix_bytes == 0 {
                    assert_eq!(s, clamp_str_lines(sample, max_bytes));
                }
                if sample.len() <= max_bytes {
                    assert_eq!(s.text(), sample);
                    assert!(!s.was_truncated());
                    assert_eq!(s.dropped_bytes(), 0);
                } else {
                    assert!(s.was_truncated());
                    let expected = clamp_str_lines(sample, max_bytes.saturating_sub(suffix_bytes));
                    assert_eq!(s, expected);
                    if suffix_bytes <= max_bytes {
                        assert!(s.text().len() + suffix_bytes <= max_bytes);
                    } else {
                        assert_eq!(s.text(), "");
                    }
                }
            }
        }
    }

    let word_samples = [
        "",
        "a",
        "hello world",
        "hello   world!",
        "café\u{00A0}latte\u{3000}🦀",
        "   indented word",
        "oversizedtoken",
    ];
    for sample in word_samples {
        for max_bytes in (0..=sample.len() + 2).chain([usize::MAX]) {
            for suffix_bytes in [0, 1, 3, 4, 8, 64, usize::MAX] {
                let s = clamp_str_words_for_suffix(sample, max_bytes, suffix_bytes);
                let b = clamp_utf8_words_for_suffix(sample.as_bytes(), max_bytes, suffix_bytes)
                    .unwrap();
                assert_eq!(
                    s, b,
                    "words suffix sample={sample:?}, max={max_bytes}, suf={suffix_bytes}"
                );
                assert_eq!(s.text().as_ptr(), sample.as_ptr());
                assert_eq!(s.original_len(), sample.len());
                if suffix_bytes == 0 {
                    assert_eq!(s, clamp_str_words(sample, max_bytes));
                }
                if sample.len() <= max_bytes {
                    assert_eq!(s.text(), sample);
                    assert!(!s.was_truncated());
                    assert_eq!(s.dropped_bytes(), 0);
                } else {
                    assert!(s.was_truncated());
                    let expected = clamp_str_words(sample, max_bytes.saturating_sub(suffix_bytes));
                    assert_eq!(s, expected);
                    if suffix_bytes <= max_bytes {
                        assert!(s.text().len() + suffix_bytes <= max_bytes);
                    } else {
                        assert_eq!(s.text(), "");
                    }
                }
            }
        }
    }
}

#[test]
fn max_lines_suffix_variant_reserves_only_when_truncated() {
    let samples = [
        "",
        "a",
        "\n",
        "one\ntwo",
        "one\ntwo\n",
        "one\r\ntwo\r\nthree",
        "caf\u{e9}\r\n\u{1f980}\r\nend",
        "\r\nabcdef",
        "line one\nline two\nline three\nline four",
    ];
    for sample in samples {
        for max_lines in [0, 1, 2, 3, 4, usize::MAX] {
            for max_bytes in (0..=sample.len() + 2).chain([usize::MAX]) {
                let plain = clamp_str_max_lines(sample, max_lines, max_bytes);
                for suffix_bytes in [0, 1, 3, 4, 8, 64, usize::MAX] {
                    let ctx = format!(
                        "sample={sample:?}, lines={max_lines}, max={max_bytes}, suf={suffix_bytes}"
                    );
                    let s =
                        clamp_str_max_lines_for_suffix(sample, max_lines, max_bytes, suffix_bytes);
                    let b = clamp_utf8_max_lines_for_suffix(
                        sample.as_bytes(),
                        max_lines,
                        max_bytes,
                        suffix_bytes,
                    )
                    .unwrap();
                    assert_eq!(s, b, "{ctx}");
                    assert_eq!(s.text().as_ptr(), sample.as_ptr(), "{ctx}");
                    assert_eq!(s.original_len(), sample.len(), "{ctx}");
                    assert!(s.text().lines().count() <= max_lines, "{ctx}");
                    if plain.was_truncated() {
                        // Cut by the line cap, the byte cap, or both: room is reserved.
                        let reserved = max_bytes.saturating_sub(suffix_bytes);
                        assert!(s.was_truncated(), "{ctx}");
                        assert_eq!(s, clamp_str_max_lines(sample, max_lines, reserved), "{ctx}");
                        assert!(s.text().len() <= reserved, "{ctx}");
                    } else {
                        assert_eq!(s, plain, "{ctx}");
                        assert_eq!(s.text(), sample, "{ctx}");
                    }
                }
            }
        }
    }

    // The line cap alone cuts this, and the two kept lines fit beside the suffix.
    let cut = clamp_str_max_lines_for_suffix("one\ntwo\nthree", 2, 10, 3);
    assert_eq!((cut.text(), cut.was_truncated()), ("one\ntwo", true));
    // Without room for both lines and the suffix, the second line gives way.
    let cut = clamp_str_max_lines_for_suffix("one\ntwo\nthree", 2, 9, 3);
    assert_eq!((cut.text(), cut.was_truncated()), ("one", true));
    // Everything fits both caps, so nothing is reserved.
    let whole = clamp_str_max_lines_for_suffix("one\ntwo", 2, 7, 3);
    assert_eq!((whole.text(), whole.was_truncated()), ("one\ntwo", false));
}

#[test]
fn clamp_lines_recognize_only_lf_and_crlf_separators() {
    type Predicate = fn(&str) -> bool;

    // Each with the hygiene predicate that flags it in a preview.
    let separators: [(&str, Predicate); 4] = [
        ("a\u{2028}b", contains_line_separator_control),
        ("a\u{2029}b", contains_line_separator_control),
        ("a\u{85}b", contains_unsafe_display_control),
        ("a\rb", contains_bare_cr),
    ];
    for (spoofed, flags) in separators {
        let clamped = clamp_str_max_lines(spoofed, 1, 100);
        assert_eq!(clamped.text(), spoofed);
        assert!(!clamped.was_truncated());
        assert_eq!(
            clamp_utf8_max_lines(spoofed.as_bytes(), 1, 100).unwrap(),
            clamped
        );
        assert_eq!(clamp_str_max_lines_for_suffix(spoofed, 1, 100, 3), clamped);
        assert!(flags(clamped.text()), "{spoofed:?}");
    }
    assert_eq!(clamp_str_lines("a\u{2028}bcdef", 5).text(), "a\u{2028}b");
    assert_eq!(clamp_str_lines("a\rbcdef", 5).text(), "a\rbcd");
}

#[test]
fn clamp_utf8_preview_matches_std_utf8_errors_small_and_adversarial() {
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
        b"line1\nline2\xff",
        b"line1\r\nline2\xed\xa0\x80tail",
        b"hello world\xf0\x9f\xa6",
        b"caf\xc3\nsecond",
        b"alpha\xc2\xa0beta\x80",
    ];

    for &bad in adversarial {
        let expected = std::str::from_utf8(bad).unwrap_err();
        for cap in [0, 1, 2, 4, 8, bad.len(), usize::MAX] {
            assert_eq!(clamp_utf8_lines(bad, cap).unwrap_err(), expected);
            assert_eq!(clamp_utf8_words(bad, cap).unwrap_err(), expected);
            for suffix in [0, 3, 16, usize::MAX] {
                assert_eq!(
                    clamp_utf8_lines_for_suffix(bad, cap, suffix).unwrap_err(),
                    expected
                );
                assert_eq!(
                    clamp_utf8_words_for_suffix(bad, cap, suffix).unwrap_err(),
                    expected
                );
            }
            for max_lines in [0, 1, 2, 10, usize::MAX] {
                assert_eq!(
                    clamp_utf8_max_lines(bad, max_lines, cap).unwrap_err(),
                    expected
                );
                for suffix in [0, 3, usize::MAX] {
                    assert_eq!(
                        clamp_utf8_max_lines_for_suffix(bad, max_lines, cap, suffix).unwrap_err(),
                        expected
                    );
                }
            }
        }
    }
}

#[test]
fn clamp_utf8_preview_matches_std_utf8_errors_across_one_mib_tail() {
    // 1 MiB multi-line + multi-word valid buffer to exercise SIMD tail validation.
    let chunk = "alpha beta café\r\n日本\u{3000}語 🦀\r\n";
    let repeats = (1_048_576 / chunk.len()) + 1;
    let huge_str = chunk.repeat(repeats);
    let huge = huge_str.as_bytes();
    assert!(huge.len() >= 1_048_576);

    for cap in [0, 1, 10, 16, 17, 18, 64, 512, 4096, 100_000, usize::MAX] {
        assert_eq!(
            clamp_utf8_lines(huge, cap).unwrap(),
            clamp_str_lines(&huge_str, cap)
        );
        assert_eq!(
            clamp_utf8_lines_for_suffix(huge, cap, 3).unwrap(),
            clamp_str_lines_for_suffix(&huge_str, cap, 3)
        );
        assert_eq!(
            clamp_utf8_words(huge, cap).unwrap(),
            clamp_str_words(&huge_str, cap)
        );
        assert_eq!(
            clamp_utf8_words_for_suffix(huge, cap, 3).unwrap(),
            clamp_str_words_for_suffix(&huge_str, cap, 3)
        );
        for max_lines in [0, 1, 2, 5, 100] {
            assert_eq!(
                clamp_utf8_max_lines(huge, max_lines, cap).unwrap(),
                clamp_str_max_lines(&huge_str, max_lines, cap)
            );
            assert_eq!(
                clamp_utf8_max_lines_for_suffix(huge, max_lines, cap, 3).unwrap(),
                clamp_str_max_lines_for_suffix(&huge_str, max_lines, cap, 3)
            );
        }
    }

    // Inject invalid UTF-8 at start, near cap boundary, middle, and 1 MiB tail.
    let error_positions = [
        0,
        1,
        16,
        64,
        65,
        68,
        524_288,
        huge.len() - 4,
        huge.len() - 1,
    ];
    for pos in error_positions {
        let mut corrupted = huge.to_vec();
        corrupted[pos] = 0xFF;
        let expected = std::str::from_utf8(&corrupted).unwrap_err();
        for cap in [0, 16, 64, 4096, usize::MAX] {
            assert_eq!(clamp_utf8_lines(&corrupted, cap).unwrap_err(), expected);
            assert_eq!(
                clamp_utf8_lines_for_suffix(&corrupted, cap, 3).unwrap_err(),
                expected
            );
            assert_eq!(
                clamp_utf8_max_lines(&corrupted, 2, cap).unwrap_err(),
                expected
            );
            assert_eq!(
                clamp_utf8_max_lines(&corrupted, 0, cap).unwrap_err(),
                expected
            );
            assert_eq!(
                clamp_utf8_max_lines_for_suffix(&corrupted, 2, cap, 3).unwrap_err(),
                expected
            );
            assert_eq!(clamp_utf8_words(&corrupted, cap).unwrap_err(), expected);
            assert_eq!(
                clamp_utf8_words_for_suffix(&corrupted, cap, 3).unwrap_err(),
                expected
            );
        }
    }
}

#[test]
fn clamp_utf8_preview_matches_std_non_ff_and_eof_errors_at_one_mib_tail() {
    let chunk = "alpha beta café\r\n日本\u{3000}語 🦀\r\n";
    let repeats = (1_048_576 / chunk.len()) + 1;
    let huge = chunk.repeat(repeats).into_bytes();
    assert!(huge.len() >= 1_048_576);

    // Non-0xFF invalid UTF-8 sequences (surrogate, overlong, >U+10FFFF, lone continuation)
    // appended past the 1 MiB boundary to exercise SIMD non-ASCII tail validation.
    for bad_seq in [
        &b"\xed\xa0\x80"[..],
        &b"\xc0\xaf"[..],
        &b"\xf4\x90\x80\x80"[..],
        &b"\x80"[..],
    ] {
        let mut bad_tail = huge.clone();
        bad_tail.extend_from_slice(bad_seq);
        bad_tail.extend_from_slice(b"tail");
        let expected_seq = std::str::from_utf8(&bad_tail).unwrap_err();
        for cap in [0, 32, 4096, usize::MAX] {
            assert_eq!(clamp_utf8_lines(&bad_tail, cap).unwrap_err(), expected_seq);
            assert_eq!(
                clamp_utf8_lines_for_suffix(&bad_tail, cap, 4).unwrap_err(),
                expected_seq
            );
            assert_eq!(
                clamp_utf8_max_lines(&bad_tail, 2, cap).unwrap_err(),
                expected_seq
            );
            assert_eq!(
                clamp_utf8_max_lines_for_suffix(&bad_tail, 2, cap, 4).unwrap_err(),
                expected_seq
            );
            assert_eq!(clamp_utf8_words(&bad_tail, cap).unwrap_err(), expected_seq);
            assert_eq!(
                clamp_utf8_words_for_suffix(&bad_tail, cap, 4).unwrap_err(),
                expected_seq
            );
        }
    }

    // Truncated multi-byte scalar at the very end of the 1 MiB tail (`error_len() == None`).
    let mut eof_tail = huge;
    eof_tail.extend_from_slice(&[0xF0, 0x9F, 0xA6]);
    let expected_eof = std::str::from_utf8(&eof_tail).unwrap_err();
    assert_eq!(expected_eof.error_len(), None);
    for cap in [0, 32, 4096, usize::MAX] {
        assert_eq!(clamp_utf8_lines(&eof_tail, cap).unwrap_err(), expected_eof);
        assert_eq!(
            clamp_utf8_lines_for_suffix(&eof_tail, cap, 4).unwrap_err(),
            expected_eof
        );
        assert_eq!(
            clamp_utf8_max_lines(&eof_tail, 1, cap).unwrap_err(),
            expected_eof
        );
        assert_eq!(
            clamp_utf8_max_lines_for_suffix(&eof_tail, 1, cap, 4).unwrap_err(),
            expected_eof
        );
        assert_eq!(clamp_utf8_words(&eof_tail, cap).unwrap_err(), expected_eof);
        assert_eq!(
            clamp_utf8_words_for_suffix(&eof_tail, cap, 4).unwrap_err(),
            expected_eof
        );
    }
}

#[test]
fn clamp_result_traits_and_metadata_only_debug() {
    let secret = "opaque-secret-line-1\r\nopaque-secret-line-2";
    let res = clamp_str_lines(secret, 25);
    assert_eq!(res.text(), "opaque-secret-line-1");
    assert_eq!(
        check_result_const_accessors(&res),
        (20, secret.len(), true, secret.len() - 20)
    );

    let as_str: &str = res.as_ref();
    let as_bytes: &[u8] = res.as_ref();
    assert_eq!(as_str, res.text());
    assert_eq!(as_bytes, res.text().as_bytes());
    assert_eq!(format!("{res}"), res.text());

    let copied = res;
    let cloned = clone_value(&res);
    assert_eq!(res, copied);
    assert_eq!(res, cloned);
    assert_eq!(hash_of(&res), hash_of(&copied));
    assert_eq!(hash_of(&res), hash_of(&cloned));

    let word_res = clamp_str_words(secret, 25);
    assert_eq!(word_res, res);

    let mut set = HashSet::new();
    assert!(set.insert(res));
    assert!(!set.insert(word_res));
    assert_eq!(set.len(), 1);

    for rendered in [format!("{res:?}"), format!("{res:#?}")] {
        assert!(!rendered.contains("opaque"));
        assert!(!rendered.contains("secret"));
        assert!(!rendered.contains("line"));
        assert!(rendered.contains("ClampResult"));
        assert!(rendered.contains("retained_bytes"));
        assert!(rendered.contains("original_len"));
        assert!(rendered.contains(".."));
    }
}

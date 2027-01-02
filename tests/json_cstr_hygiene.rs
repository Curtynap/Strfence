use std::fmt::Write as _;

use strfence::cstr::{
    clamp_str_nul_sanitized, clamp_str_nul_sanitized_for_suffix, clamp_str_until_nul,
    clamp_str_until_nul_for_suffix, clamp_str_until_nul_plan, clamp_utf8_nul_sanitized,
    clamp_utf8_nul_sanitized_for_suffix, clamp_utf8_until_nul, clamp_utf8_until_nul_for_suffix,
    clamp_utf8_until_nul_plan, write_cstr_prefix, write_cstr_prefix_for_suffix,
    write_nul_sanitized, write_nul_sanitized_fmt,
};
use strfence::hygiene::{
    BIDI_CONTROLS, LINE_SEPARATOR_CONTROLS, contains_bare_cr, contains_bidi_control,
    contains_line_separator_control, contains_unsafe_display_control, first_bare_cr,
    first_bidi_control, first_line_separator_control, first_unsafe_display_control,
    is_bidi_control, is_line_separator_control, is_unsafe_display_control,
};
use strfence::json::{
    clamp_str_json_escaped, clamp_str_json_escaped_for_suffix, clamp_utf8_json_escaped,
    clamp_utf8_json_escaped_for_suffix, json_escaped_len, write_json_escaped,
    write_json_escaped_into,
};

#[test]
fn debug_hides_raw_text_in_formatting_plans() {
    let input = "example\0text";
    let c_plan = clamp_str_nul_sanitized(input, 32);
    let json_plan = clamp_str_json_escaped(input, 32);
    assert_eq!(c_plan.text(), input);
    assert_eq!(json_plan.text(), input);
    for output in [
        format!("{c_plan:?}"),
        format!("{c_plan:#?}"),
        format!("{json_plan:?}"),
        format!("{json_plan:#?}"),
    ] {
        assert!(!output.contains("example"));
    }
}

#[test]
fn formatting_plans_expose_their_raw_prefix_as_str_bytes_and_display() {
    for (input, cap) in [("ab\0c", 3), ("ab\0c", 32), ("caf\u{e9}\"\0", 5), ("", 0)] {
        let json_plan = clamp_str_json_escaped(input, cap);
        assert_eq!(json_plan.as_ref() as &str, json_plan.text());
        assert_eq!(json_plan.as_ref() as &[u8], json_plan.text().as_bytes());
        assert_eq!(format!("{json_plan}"), json_plan.text());

        let c_plan = clamp_str_nul_sanitized(input, cap);
        assert_eq!(c_plan.as_ref() as &str, c_plan.text());
        assert_eq!(c_plan.as_ref() as &[u8], c_plan.text().as_bytes());
        assert_eq!(format!("{c_plan}"), c_plan.text());
    }

    // The raw prefix is emitted as it is: unescaped, and with its interior `\0`.
    assert_eq!(clamp_str_json_escaped("ab\0c", 3).to_string(), "ab");
    assert_eq!(clamp_str_json_escaped("a\"b", 4).to_string(), "a\"b");
    assert_eq!(clamp_str_nul_sanitized("ab\0c", 5).to_string(), "ab\0");
}

struct FailingWriter;

impl std::fmt::Write for FailingWriter {
    fn write_str(&mut self, _s: &str) -> std::fmt::Result {
        Err(std::fmt::Error)
    }
}

fn std_utf8_err(bytes: &[u8]) -> std::str::Utf8Error {
    std::str::from_utf8(bytes).unwrap_err()
}

fn reference_json_escape(input: &str) -> String {
    let mut out = String::new();
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{000C}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            other => out.push(other),
        }
    }
    out
}

#[test]
fn json_escaping_and_clamping_are_exact_and_tight_across_all_ascii_and_multibyte() {
    // Verify all 128 ASCII bytes + multi-byte scalars individually and combined.
    let mut all_ascii = String::new();
    for b in 0_u8..=127 {
        all_ascii.push(char::from(b));
    }
    let samples = [
        "",
        "plain ascii",
        all_ascii.as_str(),
        "\x00\x01\x08\t\n\x0b\x0c\r\x1f\"\\/\x7f",
        "a\"b\\c\nd\x00é€🦀",
        "🦀\x00🦀\n\"\\",
    ];

    for sample in samples {
        let ref_escaped = reference_json_escape(sample);
        assert_eq!(json_escaped_len(sample), ref_escaped.len());

        let mut actual_escaped = String::new();
        write_json_escaped(&mut actual_escaped, sample).unwrap();
        assert_eq!(actual_escaped, ref_escaped);

        for cap in (0..=ref_escaped.len() + 2).chain([usize::MAX]) {
            let s_res = clamp_str_json_escaped(sample, cap);
            let b_res = clamp_utf8_json_escaped(sample.as_bytes(), cap).unwrap();
            assert_eq!(s_res, b_res);

            let rendered = reference_json_escape(s_res.text());
            assert_eq!(rendered.len(), s_res.escaped_len());
            assert!(s_res.escaped_len() <= cap);
            assert_eq!(s_res.original_len(), sample.len());
            assert_eq!(s_res.was_truncated(), s_res.text().len() < sample.len());
            assert_eq!(s_res.dropped_bytes(), sample.len() - s_res.text().len());

            // Tightness invariant: if truncated, adding the next scalar MUST exceed `cap`.
            if s_res.was_truncated() {
                let next_ch = sample[s_res.text().len()..].chars().next().unwrap();
                let next_cost = reference_json_escape(&next_ch.to_string()).len();
                assert!(
                    s_res.escaped_len() + next_cost > cap,
                    "not tight for sample={sample:?}, cap={cap}"
                );
            }

            // Fixed-buffer write_json_escaped_into matches exactly (skip usize::MAX allocation).
            if cap <= ref_escaped.len() + 2 {
                let mut buf = vec![0xCC_u8; cap];
                let w = write_json_escaped_into(&mut buf, sample);
                assert_eq!(&buf[..w.written_bytes()], rendered.as_bytes());
                assert_eq!(w.raw_prefix_len(), s_res.text().len());
                assert_eq!(w.original_len(), sample.len());
                assert_eq!(w.was_truncated(), s_res.was_truncated());
                assert_eq!(w.dropped_bytes(), s_res.dropped_bytes());
            }
        }
    }
}

#[test]
fn json_suffix_reservation_and_invalid_utf8_parity() {
    let sample = "a\"b\x00é🦀";
    let full_esc = json_escaped_len(sample);

    for max_esc in 0..=full_esc + 2 {
        for suffix_esc in [0, 1, 3, 6, 12, usize::MAX] {
            let s_res = clamp_str_json_escaped_for_suffix(sample, max_esc, suffix_esc);
            let b_res =
                clamp_utf8_json_escaped_for_suffix(sample.as_bytes(), max_esc, suffix_esc).unwrap();
            assert_eq!(s_res, b_res);
            if full_esc <= max_esc {
                assert_eq!(s_res.text(), sample);
                assert_eq!(s_res.escaped_len(), full_esc);
                assert!(!s_res.was_truncated());
            } else {
                assert!(s_res.was_truncated());
                let expected = clamp_str_json_escaped(sample, max_esc.saturating_sub(suffix_esc));
                assert_eq!(s_res.text(), expected.text());
                assert_eq!(s_res.escaped_len(), expected.escaped_len());
                if suffix_esc <= max_esc {
                    assert!(s_res.escaped_len() + suffix_esc <= max_esc);
                }
            }
        }
    }

    // Full-slice invalid UTF-8 parity.
    for &bad in &[&b"\xff"[..], b"a\"b\xff", b"ok\xed\xa0\x80", b"ok\xf0\x9f"] {
        let expected = std::str::from_utf8(bad).unwrap_err();
        for cap in [0, 1, 2, 16, usize::MAX] {
            assert_eq!(clamp_utf8_json_escaped(bad, cap).unwrap_err(), expected);
            assert_eq!(
                clamp_utf8_json_escaped_for_suffix(bad, cap, 3).unwrap_err(),
                expected
            );
        }
    }

    // Propagates fmt::Write error.
    assert!(write_json_escaped(&mut FailingWriter, "a\"b").is_err());
}

#[test]
fn cstr_until_nul_and_write_cstr_prefix_enforce_nul_and_scalar_bounds() {
    let samples = ["", "\0", "abc", "a\0b", "café\0tail", "🦀\0\0x", "aé€🦀"];

    for sample in samples {
        let first_nul = sample.find('\0').unwrap_or(sample.len());

        for cap in (0..=sample.len() + 2).chain([usize::MAX]) {
            let s_res = clamp_str_until_nul(sample, cap);
            let b_res = clamp_utf8_until_nul(sample.as_bytes(), cap).unwrap();
            assert_eq!(s_res, b_res);
            assert!(!s_res.text().contains('\0'));
            assert!(s_res.text().len() <= cap.min(first_nul));
            assert_eq!(s_res.original_len(), sample.len());
            assert_eq!(s_res.was_truncated(), s_res.text().len() < sample.len());

            // The plan carries the same prefix plus the stop reason.
            let plan = clamp_str_until_nul_plan(sample, cap);
            assert_eq!(
                plan,
                clamp_utf8_until_nul_plan(sample.as_bytes(), cap).unwrap()
            );
            assert_eq!(plan.text(), s_res.text());
            assert_eq!(
                plan.stopped_at_nul(),
                sample
                    .find('\0')
                    .is_some_and(|pos| pos == plan.text().len())
                    && sample.as_bytes().get(plan.text().len()) == Some(&0)
            );
        }

        // Fixed buffer write_cstr_prefix across sizes 0..=len+2.
        for dst_len in 0..=sample.len() + 2 {
            let mut buf = vec![0xAA_u8; dst_len];
            let res = write_cstr_prefix(&mut buf, sample);
            assert_eq!(res.original_len(), sample.len());
            if dst_len == 0 {
                assert!(!res.nul_terminated());
                assert_eq!(res.written_bytes(), 0);
                assert!(!res.truncated_at_nul());
                assert_eq!(res.was_truncated(), !sample.is_empty());
            } else {
                assert!(res.nul_terminated());
                let written = res.written_bytes();
                assert!(written < dst_len);
                assert_eq!(buf[written], 0);
                let payload = std::str::from_utf8(&buf[..written]).expect("valid UTF-8");
                assert!(!payload.contains('\0'));
                assert_eq!(payload, clamp_str_until_nul(sample, dst_len - 1).text());
                assert_eq!(
                    res.truncated_at_nul(),
                    sample.as_bytes().get(written) == Some(&0)
                );
                assert_eq!(res.dropped_bytes(), sample.len() - written);
                // Sentinel bytes past NUL terminator remain untouched.
                for &sentinel in &buf[written + 1..] {
                    assert_eq!(sentinel, 0xAA);
                }
            }
        }
    }

    // Invalid UTF-8 AFTER an interior NUL is still rejected by clamp_utf8_until_nul and
    // by the planners, with the exact `core::str::from_utf8` error for the whole slice.
    let bad_after_nul = b"ok\0bad\xff";
    let expected = std_utf8_err(bad_after_nul);
    for cap in [0, 1, 2, 16, usize::MAX] {
        assert_eq!(
            clamp_utf8_until_nul(bad_after_nul, cap).unwrap_err(),
            expected
        );
        assert_eq!(
            clamp_utf8_until_nul_plan(bad_after_nul, cap).unwrap_err(),
            expected
        );
        for suffix_bytes in [0, 3, usize::MAX] {
            assert_eq!(
                clamp_utf8_until_nul_for_suffix(bad_after_nul, cap, suffix_bytes).unwrap_err(),
                expected
            );
        }
    }
    let bad_tail = b"ok\xff";
    let expected = std_utf8_err(bad_tail);
    assert_eq!(expected.valid_up_to(), 2);
    assert_eq!(
        clamp_utf8_until_nul_plan(bad_tail, 1).unwrap_err(),
        expected
    );
    assert_eq!(
        clamp_utf8_until_nul_for_suffix(bad_tail, 1, 3).unwrap_err(),
        expected
    );
    assert_eq!(
        clamp_utf8_until_nul_for_suffix(bad_tail, 0, 3).unwrap_err(),
        expected
    );
    // A malformed byte past the cap is rejected even when the prefix would stop earlier.
    let incomplete = b"ab\xc3";
    let expected = std_utf8_err(incomplete);
    assert_eq!(
        clamp_utf8_until_nul_plan(incomplete, 1).unwrap_err(),
        expected
    );
    assert_eq!(
        clamp_utf8_until_nul_for_suffix(incomplete, 2, 1).unwrap_err(),
        expected
    );
}

/// `(input, dst_len, suffix, expected buffer through the NUL, retained prefix bytes,
/// suffix applied, stopped at NUL)`.
type SuffixWriteCase<'a> = (&'a str, usize, &'a str, &'a [u8], usize, bool, bool);

#[test]
fn cstr_until_nul_suffix_writes_reserve_only_for_capacity_truncation() {
    // (input, dst_len, suffix, expected written bytes incl. NUL, retained, suffix_applied,
    //  truncated_at_nul)
    let cases: [SuffixWriteCase<'_>; 9] = [
        // The 5-byte suffix cannot fit the 4-byte payload cap: only the NUL is written.
        ("abcdef", 5, ".....", b"\0", 0, false, false),
        // A 4-byte suffix fills the 4-byte payload cap: empty prefix, suffix applied.
        ("abcdef", 5, "....", b"....\0", 0, true, false),
        // dst_len 1: only the NUL.
        ("abcdef", 1, "...", b"\0", 0, false, false),
        // A NUL exactly at the payload boundary is a NUL stop: no suffix.
        ("abcd\0ef", 5, "...", b"abcd\0", 4, false, true),
        // An interior NUL that fits is a NUL stop: no suffix.
        ("ab\0cd", 8, "...", b"ab\0", 2, false, true),
        // An interior NUL beyond the payload cap is a capacity stop: suffix applied.
        ("abcdef\0gh", 5, "...", b"a...\0", 1, true, false),
        // A 4-byte scalar that cannot fit is never split.
        ("a\u{1f980}b", 5, "...", b"a...\0", 1, true, false),
        // Fits exactly: no suffix.
        (
            "caf\u{e9}",
            6,
            "...",
            "caf\u{e9}\0".as_bytes(),
            5,
            false,
            false,
        ),
        // A 3-byte suffix that does not fit the 1-byte payload cap is omitted.
        ("abcdef", 2, "...", b"\0", 0, false, false),
    ];

    for (input, dst_len, suffix, expected, retained, suffix_applied, truncated_at_nul) in cases {
        let mut dst = vec![0xAA_u8; dst_len];
        let res = write_cstr_prefix_for_suffix(&mut dst, input, suffix);
        assert_eq!(
            &dst[..=res.written_bytes()],
            expected,
            "input={input:?} dst_len={dst_len} suffix={suffix:?}"
        );
        assert_eq!(res.written_bytes(), expected.len() - 1);
        assert_eq!(res.retained_prefix_bytes(), retained);
        assert_eq!(res.original_len(), input.len());
        assert_eq!(res.suffix_applied(), suffix_applied);
        assert_eq!(res.truncated_at_nul(), truncated_at_nul);
        assert!(res.nul_terminated());
        assert_eq!(
            res.was_truncated(),
            retained < input.len(),
            "input={input:?} dst_len={dst_len} suffix={suffix:?}"
        );
        assert_eq!(res.dropped_bytes(), input.len() - retained);
        assert!(dst[res.written_bytes() + 1..].iter().all(|&b| b == 0xAA));
    }

    // dst_len 0: nothing is written, no terminator, no suffix.
    let mut dst: Vec<u8> = Vec::new();
    let res = write_cstr_prefix_for_suffix(&mut dst, "abcdef", "...");
    assert!(!res.nul_terminated());
    assert!(!res.suffix_applied());
    assert!(!res.truncated_at_nul());
    assert_eq!(res.written_bytes(), 0);
    assert_eq!(res.retained_prefix_bytes(), 0);
    assert_eq!(res.original_len(), 6);
    assert_eq!(res.dropped_bytes(), 6);
    assert!(res.was_truncated());
}

#[test]
fn cstr_until_nul_suffix_write_matches_its_plan_across_dst_sizes() {
    // Every write equals its plan; an empty suffix equals the plain writer byte for byte.
    let samples = [
        "",
        "a",
        "abc",
        "ab\0c",
        "abcd\0ef",
        "abcdef\0gh",
        "caf\u{e9}",
        "a\u{1f980}b",
        "a\u{e9}\u{20ac}\u{1f980}z",
    ];
    for sample in samples {
        for dst_len in 0..=sample.len() + 2 {
            for suffix in ["", ".", "..", "...", "....", ".....", "\u{2026}"] {
                let mut dst = vec![0xAA_u8; dst_len];
                let res = write_cstr_prefix_for_suffix(&mut dst, sample, suffix);
                let mut plain_dst = vec![0xAA_u8; dst_len];
                let plain_write = write_cstr_prefix(&mut plain_dst, sample);
                if suffix.is_empty() {
                    assert_eq!(res, plain_write, "sample={sample:?} dst_len={dst_len}");
                    assert_eq!(dst, plain_dst);
                }
                if dst_len == 0 {
                    assert_eq!((res.written_bytes(), res.nul_terminated()), (0, false));
                    continue;
                }
                let payload_cap = dst_len - 1;
                let plan = clamp_str_until_nul_for_suffix(sample, payload_cap, suffix.len());
                let expect_suffix = plan.was_truncated()
                    && !plan.stopped_at_nul()
                    && !suffix.is_empty()
                    && suffix.len() <= payload_cap;
                assert_eq!(res.suffix_applied(), expect_suffix);
                assert_eq!(res.retained_prefix_bytes(), plan.text().len());
                assert_eq!(res.raw_prefix_len(), plan.text().len());
                assert_eq!(res.truncated_at_nul(), plan.stopped_at_nul());
                assert_eq!(&dst[..res.retained_prefix_bytes()], plan.text().as_bytes());
                assert_eq!(
                    &dst[res.retained_prefix_bytes()..res.written_bytes()],
                    if expect_suffix {
                        suffix.as_bytes()
                    } else {
                        &b""[..]
                    }
                );
                assert_eq!(dst[res.written_bytes()], 0);
                assert!(res.written_bytes() <= payload_cap);
                // A NUL stop never gains a suffix, whatever its length.
                if plain_write.truncated_at_nul() {
                    assert_eq!(res.retained_prefix_bytes(), plain_write.written_bytes());
                    assert!(!res.suffix_applied());
                }
                let utf8_plan =
                    clamp_utf8_until_nul_for_suffix(sample.as_bytes(), payload_cap, suffix.len())
                        .unwrap();
                assert_eq!(utf8_plan, plan);
            }
        }
    }
}

#[test]
fn cstr_nul_sanitized_replaces_nul_with_ufffd_within_strict_byte_bounds() {
    let samples = ["", "\0", "\0\0", "a\0b", "a\0é\0🦀", "plain"];

    for sample in samples {
        let full_sanitized = sample.replace('\0', "\u{FFFD}");

        let mut fmt_out = String::new();
        write_nul_sanitized_fmt(&mut fmt_out, sample).unwrap();
        assert_eq!(fmt_out, full_sanitized);

        for cap in (0..=full_sanitized.len() + 2).chain([usize::MAX]) {
            let s_plan = clamp_str_nul_sanitized(sample, cap);
            let b_plan = clamp_utf8_nul_sanitized(sample.as_bytes(), cap).unwrap();
            assert_eq!(s_plan, b_plan);

            let rendered = s_plan.text().replace('\0', "\u{FFFD}");
            assert_eq!(rendered.len(), s_plan.sanitized_len());
            assert!(s_plan.sanitized_len() <= cap);
            assert_eq!(s_plan.had_nul(), s_plan.text().contains('\0'));
            assert_eq!(s_plan.original_len(), sample.len());
            assert_eq!(s_plan.dropped_bytes(), sample.len() - s_plan.text().len());

            if s_plan.was_truncated() {
                let next_ch = sample[s_plan.text().len()..].chars().next().unwrap();
                let next_cost = if next_ch == '\0' {
                    3
                } else {
                    next_ch.len_utf8()
                };
                assert!(s_plan.sanitized_len() + next_cost > cap);
            }
        }

        // Suffix reservation parity.
        for max_bytes in 0..=full_sanitized.len() + 2 {
            for suffix_bytes in [0, 3, 10, usize::MAX] {
                let s_plan = clamp_str_nul_sanitized_for_suffix(sample, max_bytes, suffix_bytes);
                let b_plan =
                    clamp_utf8_nul_sanitized_for_suffix(sample.as_bytes(), max_bytes, suffix_bytes)
                        .unwrap();
                assert_eq!(s_plan, b_plan);
                if full_sanitized.len() <= max_bytes {
                    assert_eq!(s_plan.text(), sample);
                    assert!(!s_plan.was_truncated());
                } else {
                    assert!(s_plan.was_truncated());
                    if suffix_bytes <= max_bytes {
                        assert!(s_plan.sanitized_len() + suffix_bytes <= max_bytes);
                    }
                }
            }
        }

        // Fixed buffer writes (both NUL-terminated and non-terminated).
        for dst_len in 0..=full_sanitized.len() + 3 {
            for nul_terminate in [false, true] {
                let mut buf = vec![0xBB_u8; dst_len];
                let res = write_nul_sanitized(&mut buf, sample, nul_terminate);
                assert_eq!(res.original_len(), sample.len());
                if nul_terminate && dst_len == 0 {
                    assert!(!res.nul_terminated());
                    assert_eq!(res.written_bytes(), 0);
                } else {
                    assert_eq!(res.nul_terminated(), nul_terminate);
                    let payload = std::str::from_utf8(&buf[..res.written_bytes()]).unwrap();
                    assert!(!payload.contains('\0'));
                    let cap = if nul_terminate { dst_len - 1 } else { dst_len };
                    let expected = clamp_str_nul_sanitized(sample, cap);
                    assert_eq!(payload, expected.text().replace('\0', "\u{FFFD}"));
                    assert_eq!(res.raw_prefix_len(), expected.text().len());
                    assert_eq!(res.had_nul(), expected.had_nul());
                    assert_eq!(res.was_truncated(), expected.was_truncated());
                    assert_eq!(res.dropped_bytes(), expected.dropped_bytes());
                    if nul_terminate {
                        assert_eq!(buf[res.written_bytes()], 0);
                    }
                }
            }
        }
    }

    // Invalid UTF-8 rejected identically by byte-slice variants.
    let bad = b"a\0b\xff";
    let expected = std_utf8_err(bad);
    assert_eq!(clamp_utf8_nul_sanitized(bad, 2).unwrap_err(), expected);
    assert_eq!(
        clamp_utf8_nul_sanitized_for_suffix(bad, 2, 1).unwrap_err(),
        expected
    );
}

#[test]
fn hygiene_exhaustively_classifies_all_unicode_scalars() {
    let mut bidi_found = Vec::new();
    let mut line_sep_found = Vec::new();
    for code in 0_u32..=0x10_FFFF {
        let Some(ch) = char::from_u32(code) else {
            continue;
        };
        let expected_bidi = BIDI_CONTROLS.contains(&ch);
        assert_eq!(is_bidi_control(ch), expected_bidi, "U+{code:04X}");
        if expected_bidi {
            bidi_found.push(ch);
        }

        let expected_line_sep = matches!(code, 0x2028 | 0x2029);
        assert_eq!(
            is_line_separator_control(ch),
            expected_line_sep,
            "U+{code:04X}"
        );
        if expected_line_sep {
            line_sep_found.push(ch);
        }

        let expected_unsafe = expected_bidi
            || (code <= 0x1F && !matches!(ch, '\t' | '\n' | '\r'))
            || (0x7F..=0x9F).contains(&code);
        assert_eq!(
            is_unsafe_display_control(ch),
            expected_unsafe,
            "U+{code:04X}"
        );
    }
    assert_eq!(bidi_found.as_slice(), &BIDI_CONTROLS);
    assert_eq!(line_sep_found.as_slice(), &LINE_SEPARATOR_CONTROLS);

    assert_eq!(first_bidi_control(""), None);
    assert_eq!(first_bidi_control("plain ascii\t\n\r"), None);
    assert_eq!(first_bidi_control("café 日本語 🦀"), None);
    assert!(!contains_bidi_control("café 日本語 🦀"));

    for &bidi in &BIDI_CONTROLS {
        let text = format!("café{bidi}tail");
        assert_eq!(first_bidi_control(&text), Some(("café".len(), bidi)));
        assert!(contains_bidi_control(&text));
        assert_eq!(
            first_unsafe_display_control(&text),
            Some(("café".len(), bidi))
        );
        assert!(contains_unsafe_display_control(&text));
    }

    assert!(!contains_unsafe_display_control("ok\t\n\r café 🦀"));
    assert_eq!(
        first_unsafe_display_control("ok\x1b[31m"),
        Some((2, '\x1b'))
    );
    assert_eq!(
        first_unsafe_display_control("café\u{0085}next"),
        Some(("café".len(), '\u{0085}'))
    );
    assert_eq!(first_unsafe_display_control("a\0b"), Some((1, '\0')));
    assert_eq!(first_unsafe_display_control("a\x7fb"), Some((1, '\x7f')));
}

#[test]
fn hygiene_detects_line_separators_and_bare_cr_compatibly() {
    // Existing display-control predicate remains backwards-compatible on U+2028/U+2029 and '\r'.
    assert!(!contains_unsafe_display_control("ok\r\u{2028}\u{2029}"));

    assert_eq!(first_line_separator_control(""), None);
    assert_eq!(first_line_separator_control("plain ascii\r\n\r\t"), None);
    assert_eq!(first_line_separator_control("café 日本語 🦀\n"), None);
    assert!(!contains_line_separator_control("café 日本語 🦀\n"));

    for &sep in &LINE_SEPARATOR_CONTROLS {
        let text = format!("café{sep}spoof");
        assert_eq!(
            first_line_separator_control(&text),
            Some(("café".len(), sep))
        );
        assert!(contains_line_separator_control(&text));
    }

    // Bare carriage return ('\r' not immediately followed by '\n').
    for clean in [
        "",
        "plain",
        "line 1\nline 2\n",
        "\r\n",
        "line 1\r\nline 2\r\n",
        "café\r\n🦀\n",
    ] {
        assert_eq!(first_bare_cr(clean), None, "clean={clean:?}");
        assert!(!contains_bare_cr(clean), "clean={clean:?}");
    }

    for (spoofed, expected_offset) in [
        ("\r", 0),
        ("ok\rFAKE", 2),
        ("trailing\r", 8),
        ("double\r\r\n", 6),
        ("ok\r\nsecond\rspoof", 10),
        ("\r\n\r", 2),
        ("café\r🦀", "café".len()),
    ] {
        assert_eq!(
            first_bare_cr(spoofed),
            Some(expected_offset),
            "spoofed={spoofed:?}"
        );
        assert!(contains_bare_cr(spoofed), "spoofed={spoofed:?}");
    }
}

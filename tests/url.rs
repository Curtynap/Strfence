use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};

use strfence::url::{
    UrlClampResult, UrlWriteResult, clamp_str_percent_encoded,
    clamp_str_percent_encoded_for_suffix, clamp_utf8_percent_encoded,
    clamp_utf8_percent_encoded_for_suffix, percent_encoded_len, write_percent_encoded,
    write_percent_encoded_into,
};

const fn check_clamp_const_accessors(r: &UrlClampResult<'_>) -> (usize, usize, bool, usize) {
    (
        r.encoded_len(),
        r.original_len(),
        r.was_truncated(),
        r.dropped_bytes(),
    )
}

const fn check_write_const_accessors(r: &UrlWriteResult) -> (usize, usize, usize, bool, usize) {
    (
        r.written_bytes(),
        r.raw_prefix_len(),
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

fn reference_is_unreserved(byte: u8) -> bool {
    matches!(
        byte,
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~'
    )
}

fn reference_percent_encode(input: &str) -> String {
    let mut out = String::new();
    for &b in input.as_bytes() {
        if reference_is_unreserved(b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

struct CountingWriter {
    out: String,
    calls: usize,
    fail_after: Option<usize>,
}

impl CountingWriter {
    fn new() -> Self {
        Self {
            out: String::new(),
            calls: 0,
            fail_after: None,
        }
    }

    fn failing_after(calls: usize) -> Self {
        Self {
            out: String::new(),
            calls: 0,
            fail_after: Some(calls),
        }
    }
}

impl std::fmt::Write for CountingWriter {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        if self.fail_after == Some(self.calls) {
            return Err(std::fmt::Error);
        }
        self.calls += 1;
        self.out.push_str(s);
        Ok(())
    }
}

fn assert_tight_clamp_and_write(sample: &str, cap: usize) {
    let s_res = clamp_str_percent_encoded(sample, cap);
    let b_res = clamp_utf8_percent_encoded(sample.as_bytes(), cap).expect("valid UTF-8");
    assert_eq!(s_res, b_res, "sample={sample:?}, cap={cap}");
    assert_eq!(s_res.text().as_ptr(), sample.as_ptr());

    let expected_encoded = reference_percent_encode(s_res.text());
    assert_eq!(s_res.encoded_len(), expected_encoded.len());
    assert_eq!(percent_encoded_len(s_res.text()), expected_encoded.len());
    assert!(s_res.encoded_len() <= cap);
    assert_eq!(s_res.original_len(), sample.len());
    assert_eq!(s_res.was_truncated(), s_res.text().len() < sample.len());
    assert_eq!(s_res.dropped_bytes(), sample.len() - s_res.text().len());

    let mut streamed = String::new();
    write_percent_encoded(&mut streamed, s_res.text()).unwrap();
    assert_eq!(streamed, expected_encoded);

    if s_res.was_truncated() {
        let next_ch = sample[s_res.text().len()..].chars().next().unwrap();
        let mut ch_buf = [0_u8; 4];
        let next_cost = reference_percent_encode(next_ch.encode_utf8(&mut ch_buf)).len();
        assert!(
            s_res.encoded_len() + next_cost > cap,
            "not tight for sample={sample:?}, cap={cap}, retained={}, next={next_ch:?} (cost {next_cost})",
            s_res.encoded_len()
        );
    } else {
        assert_eq!(s_res.text(), sample);
        assert_eq!(s_res.dropped_bytes(), 0);
    }

    if cap <= 4096 {
        let mut buf = vec![0xCC_u8; cap];
        let w = write_percent_encoded_into(&mut buf, sample);
        assert_eq!(w.written_bytes(), expected_encoded.len());
        assert_eq!(&buf[..w.written_bytes()], expected_encoded.as_bytes());
        assert!(buf[..w.written_bytes()].is_ascii());
        assert_eq!(w.raw_prefix_len(), s_res.text().len());
        assert_eq!(w.original_len(), sample.len());
        assert_eq!(w.was_truncated(), s_res.was_truncated());
        assert_eq!(w.dropped_bytes(), s_res.dropped_bytes());
        for &sentinel in &buf[w.written_bytes()..] {
            assert_eq!(sentinel, 0xCC);
        }
    }
}

#[test]
fn every_ascii_byte_matches_rfc3986_unreserved_or_uppercase_percent_hex() {
    let mut unreserved_count = 0_usize;
    let mut encoded_count = 0_usize;
    let mut all_ascii = String::with_capacity(128);

    for byte in 0_u8..=0x7F {
        let ch = char::from(byte);
        all_ascii.push(ch);
        let mut s_buf = [0_u8; 4];
        let s = ch.encode_utf8(&mut s_buf);
        let expected = if reference_is_unreserved(byte) {
            unreserved_count += 1;
            s.to_owned()
        } else {
            encoded_count += 1;
            format!("%{byte:02X}")
        };

        assert_eq!(percent_encoded_len(s), expected.len(), "byte=0x{byte:02X}");

        let mut out = String::new();
        write_percent_encoded(&mut out, s).unwrap();
        assert_eq!(out, expected, "byte=0x{byte:02X}");
        assert!(
            !out.bytes()
                .any(|b| matches!(b, b'a'..=b'f') && !reference_is_unreserved(byte)),
            "lowercase hex emitted for 0x{byte:02X}: {out}"
        );

        for cap in 0..=4 {
            assert_tight_clamp_and_write(s, cap);
        }
    }

    // RFC 3986 §2.3: 26 uppercase + 26 lowercase + 10 digits + 4 ('-', '.', '_', '~') = 66.
    assert_eq!(unreserved_count, 66);
    assert_eq!(encoded_count, 62);
    assert_eq!(percent_encoded_len(&all_ascii), 66 + 62 * 3);

    let mut all_out = String::new();
    write_percent_encoded(&mut all_out, &all_ascii).unwrap();
    assert_eq!(all_out, reference_percent_encode(&all_ascii));
    assert_eq!(all_out.len(), 66 + 62 * 3);

    for cap in (0..=all_out.len() + 2).chain([usize::MAX]) {
        assert_tight_clamp_and_write(&all_ascii, cap);
    }
}

#[test]
fn multibyte_scalars_never_split_across_caps_0_through_16() {
    // 2-byte ('é' = 6 B), 3-byte ('€' = 9 B), 4-byte ('🦀' = 12 B).
    assert_eq!(percent_encoded_len("é"), 6);
    assert_eq!(percent_encoded_len("€"), 9);
    assert_eq!(percent_encoded_len("🦀"), 12);

    let mut out = String::new();
    write_percent_encoded(&mut out, "é€🦀").unwrap();
    assert_eq!(out, "%C3%A9%E2%82%AC%F0%9F%A6%80");

    let cases: &[(&str, usize)] = &[("é", 6), ("€", 9), ("🦀", 12)];
    for &(scalar, exact_cost) in cases {
        for cap in 0..=16 {
            let res = clamp_str_percent_encoded(scalar, cap);
            let b_res = clamp_utf8_percent_encoded(scalar.as_bytes(), cap).unwrap();
            assert_eq!(res, b_res);
            if cap < exact_cost {
                assert_eq!(res.text(), "", "scalar={scalar:?}, cap={cap}");
                assert_eq!(res.encoded_len(), 0);
                assert!(res.was_truncated());
                assert_eq!(res.dropped_bytes(), scalar.len());
            } else {
                assert_eq!(res.text(), scalar, "scalar={scalar:?}, cap={cap}");
                assert_eq!(res.encoded_len(), exact_cost);
                assert!(!res.was_truncated());
                assert_eq!(res.dropped_bytes(), 0);
            }
            assert_tight_clamp_and_write(scalar, cap);
        }

        // Prefixed with unreserved ('a' = 1 B) and reserved (' ' = 3 B).
        let with_unreserved = format!("a{scalar}z");
        let with_reserved = format!(" {scalar}!");
        for sample in [with_unreserved.as_str(), with_reserved.as_str()] {
            for cap in 0..=16 {
                assert_tight_clamp_and_write(sample, cap);
            }
        }
    }

    // Boundary Unicode scalars + chunk-straddling lengths in percent_encoded_len.
    let boundaries =
        "\u{0000}\u{007f}\u{0080}\u{07ff}\u{0800}\u{d7ff}\u{e000}\u{ffff}\u{10000}\u{10ffff}";
    let ref_boundaries = reference_percent_encode(boundaries);
    assert_eq!(percent_encoded_len(boundaries), ref_boundaries.len());
    let mut actual_boundaries = String::new();
    write_percent_encoded(&mut actual_boundaries, boundaries).unwrap();
    assert_eq!(actual_boundaries, ref_boundaries);
    for cap in (0..=ref_boundaries.len() + 2).chain([usize::MAX]) {
        assert_tight_clamp_and_write(boundaries, cap);
    }

    // Multi-byte scalars straddling 64-byte chunks in `percent_encoded_len`.
    for scalar in ["é", "€", "🦀"] {
        let scalar_cost = scalar.len() * 3;
        for prefix_len in 56..=68 {
            for suffix_len in [0, 1, 3, 64, 65] {
                let mut text = "a".repeat(prefix_len);
                text.push_str(scalar);
                text.push_str(&" ".repeat(suffix_len));
                assert_eq!(
                    percent_encoded_len(&text),
                    prefix_len + scalar_cost + suffix_len * 3,
                    "scalar={scalar:?}, prefix_len={prefix_len}, suffix_len={suffix_len}"
                );
            }
        }
    }
}

#[test]
fn suffix_reservation_handles_exact_fit_truncation_and_oversized_suffix() {
    let long_unreserved = "abcde12345-._~".repeat(6);
    let samples = [
        "",
        "a",
        " ",
        "a b",
        "a bc",
        "café",
        "café!",
        "aé€🦀z",
        "€🦀",
        "🦀🦀",
        "%20?a=1&b=2#frag",
        long_unreserved.as_str(),
    ];

    for sample in samples {
        let full_enc = percent_encoded_len(sample);
        let max_values: Vec<usize> = if full_enc <= 40 {
            (0..=full_enc + 2).chain([usize::MAX]).collect()
        } else {
            vec![
                0,
                1,
                2,
                3,
                10,
                full_enc - 2,
                full_enc - 1,
                full_enc,
                full_enc + 1,
                usize::MAX,
            ]
        };

        for max_enc in max_values {
            for suffix_enc in [0, 1, 2, 3, 6, 9, 12, 32, usize::MAX] {
                let s_res = clamp_str_percent_encoded_for_suffix(sample, max_enc, suffix_enc);
                let b_res =
                    clamp_utf8_percent_encoded_for_suffix(sample.as_bytes(), max_enc, suffix_enc)
                        .expect("valid UTF-8");
                assert_eq!(
                    s_res, b_res,
                    "sample={sample:?}, max_enc={max_enc}, suffix_enc={suffix_enc}"
                );
                assert_eq!(s_res.text().as_ptr(), sample.as_ptr());
                assert_eq!(s_res.original_len(), sample.len());
                assert_eq!(
                    s_res.encoded_len(),
                    reference_percent_encode(s_res.text()).len()
                );

                if suffix_enc == 0 {
                    assert_eq!(s_res, clamp_str_percent_encoded(sample, max_enc));
                }

                if full_enc <= max_enc {
                    assert_eq!(s_res.text(), sample);
                    assert_eq!(s_res.encoded_len(), full_enc);
                    assert!(!s_res.was_truncated());
                    assert_eq!(s_res.dropped_bytes(), 0);
                } else {
                    assert!(s_res.was_truncated());
                    let expected =
                        clamp_str_percent_encoded(sample, max_enc.saturating_sub(suffix_enc));
                    assert_eq!(s_res.text(), expected.text());
                    assert_eq!(s_res.encoded_len(), expected.encoded_len());
                    assert_eq!(s_res.dropped_bytes(), sample.len() - expected.text().len());
                    if suffix_enc <= max_enc {
                        assert!(s_res.encoded_len() + suffix_enc <= max_enc);
                    } else {
                        assert_eq!(s_res.text(), "");
                        assert_eq!(s_res.encoded_len(), 0);
                    }
                }
            }
        }
    }
}

#[test]
fn clamp_utf8_percent_encoded_matches_std_utf8_errors_small_and_adversarial() {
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
        b"a b\xff",
        b"a\xed\xa0\x80tail",
        b"caf\xc3",
        b"\xe2\x82\xac\xff",
        b"\xf0\x9f\xa6\x80\xf0\x9f\xa6",
        b"\xf0\x9f\xa6\x80ok\x80tail",
    ];

    for &bad in adversarial {
        let expected = std::str::from_utf8(bad).unwrap_err();
        for cap in [0, 1, 2, 3, 4, 8, bad.len(), usize::MAX] {
            let err = clamp_utf8_percent_encoded(bad, cap).unwrap_err();
            assert_eq!(err, expected, "bad={bad:?}, cap={cap}");
            assert_eq!(err.valid_up_to(), expected.valid_up_to());
            assert_eq!(err.error_len(), expected.error_len());

            for suffix in [0, 1, 3, 12, usize::MAX] {
                let s_err = clamp_utf8_percent_encoded_for_suffix(bad, cap, suffix).unwrap_err();
                assert_eq!(s_err, expected, "bad={bad:?}, cap={cap}, suffix={suffix}");
            }
        }
    }
}

#[test]
fn clamp_utf8_percent_encoded_matches_std_utf8_errors_with_1mib_tail() {
    // 1 MiB payloads (both ASCII and non-ASCII) exercising prefix-first and SIMD tail paths.
    let one_mib = 1_048_576_usize;
    let huge_ascii = vec![b'a'; one_mib];
    let huge_mixed: Vec<u8> = "café 🦀/path?q=1&k=€\n".as_bytes().repeat(45_000); // > 1 MiB
    assert!(huge_mixed.len() > one_mib);

    for (label, data) in [
        ("ascii-1mib", huge_ascii.as_slice()),
        ("mixed-1mib", huge_mixed.as_slice()),
    ] {
        let as_str = std::str::from_utf8(data).unwrap();
        for cap in [0, 1, 12, 64, 1024, 4096, 8192] {
            let s_res = clamp_str_percent_encoded(as_str, cap);
            let b_res = clamp_utf8_percent_encoded(data, cap).unwrap();
            assert_eq!(s_res, b_res, "label={label}, cap={cap}");

            let s_suf = clamp_str_percent_encoded_for_suffix(as_str, cap, 3);
            let b_suf = clamp_utf8_percent_encoded_for_suffix(data, cap, 3).unwrap();
            assert_eq!(s_suf, b_suf, "label={label} suffix, cap={cap}");
        }
    }

    // Corrupt 1 MiB buffers before, at, and past cap, plus right at the 1 MiB tail.
    let cap = 512_usize;
    for (label, base) in [("ascii-1mib", &huge_ascii), ("mixed-1mib", &huge_mixed)] {
        let len = base.len();
        for pos in [
            0,
            1,
            16,
            cap - 1,
            cap,
            cap + 1,
            65_536,
            len / 2,
            len - 4,
            len - 1,
        ] {
            let mut corrupted = base.clone();
            corrupted[pos] = 0xFF;
            let expected = std::str::from_utf8(&corrupted).unwrap_err();

            for test_cap in [0, 1, cap, 4096, usize::MAX] {
                let err = clamp_utf8_percent_encoded(&corrupted, test_cap).unwrap_err();
                assert_eq!(err, expected, "label={label}, pos={pos}, cap={test_cap}");
                let s_err =
                    clamp_utf8_percent_encoded_for_suffix(&corrupted, test_cap, 3).unwrap_err();
                assert_eq!(
                    s_err, expected,
                    "label={label} suffix, pos={pos}, cap={test_cap}"
                );
            }
        }

        // Surrogate, overlong, lone continuation, and truncated multi-byte at the 1 MiB tail.
        for bad_tail in [
            &b"\xed\xa0\x80tail"[..],
            &b"\xc0\xaftail"[..],
            &b"\x80tail"[..],
            &b"\xf0\x9f\xa6"[..],
        ] {
            let mut corrupted = base.clone();
            corrupted.extend_from_slice(bad_tail);
            let expected = std::str::from_utf8(&corrupted).unwrap_err();
            for test_cap in [0, 16, cap, usize::MAX] {
                assert_eq!(
                    clamp_utf8_percent_encoded(&corrupted, test_cap).unwrap_err(),
                    expected
                );
                assert_eq!(
                    clamp_utf8_percent_encoded_for_suffix(&corrupted, test_cap, 6).unwrap_err(),
                    expected
                );
            }
        }
    }
}

#[test]
fn write_percent_encoded_into_handles_zero_len_dst_and_partial_scalar_backoff() {
    let mut empty_dst = [];
    let empty_on_empty = write_percent_encoded_into(&mut empty_dst, "");
    assert_eq!(empty_on_empty.written_bytes(), 0);
    assert_eq!(empty_on_empty.raw_prefix_len(), 0);
    assert_eq!(empty_on_empty.original_len(), 0);
    assert!(!empty_on_empty.was_truncated());
    assert_eq!(empty_on_empty.dropped_bytes(), 0);

    let empty_on_text = write_percent_encoded_into(&mut empty_dst, "a🦀");
    assert_eq!(empty_on_text.written_bytes(), 0);
    assert_eq!(empty_on_text.raw_prefix_len(), 0);
    assert_eq!(empty_on_text.original_len(), 5);
    assert!(empty_on_text.was_truncated());
    assert_eq!(empty_on_text.dropped_bytes(), 5);

    // Partial-scalar backoff: 'a' (1 B) fits; '🦀' (12 B) requires total 13 B.
    for dst_len in 1..=12 {
        let mut buf = vec![0xAA_u8; dst_len];
        let res = write_percent_encoded_into(&mut buf, "a🦀");
        assert_eq!(res.written_bytes(), 1, "dst_len={dst_len}");
        assert_eq!(&buf[..1], b"a");
        assert!(buf[1..].iter().all(|&b| b == 0xAA));
        assert_eq!(res.raw_prefix_len(), 1);
        assert_eq!(res.original_len(), 5);
        assert!(res.was_truncated());
        assert_eq!(res.dropped_bytes(), 4);
    }

    let mut exact = [0xAA_u8; 13];
    let res = write_percent_encoded_into(&mut exact, "a🦀");
    assert_eq!(res.written_bytes(), 13);
    assert_eq!(&exact, b"a%F0%9F%A6%80");
    assert_eq!(res.raw_prefix_len(), 5);
    assert_eq!(res.original_len(), 5);
    assert!(!res.was_truncated());
    assert_eq!(res.dropped_bytes(), 0);
}

#[test]
fn write_percent_encoded_batches_plain_runs_and_propagates_errors() {
    let mut empty = CountingWriter::new();
    write_percent_encoded(&mut empty, "").unwrap();
    assert_eq!(empty.out, "");
    assert_eq!(empty.calls, 0);

    let mut plain = CountingWriter::new();
    write_percent_encoded(&mut plain, "AZaz09-._~").unwrap();
    assert_eq!(plain.out, "AZaz09-._~");
    assert_eq!(plain.calls, 1);

    let mut mixed = CountingWriter::new();
    write_percent_encoded(&mut mixed, "hello world!").unwrap();
    assert_eq!(mixed.out, "hello%20world%21");
    // "hello", "%20", "world", "%21"
    assert_eq!(mixed.calls, 4);

    // Propagates error on first write and mid-stream (plain run and encoded triplet).
    for fail_at in 0..4 {
        let mut writer = CountingWriter::failing_after(fail_at);
        assert!(write_percent_encoded(&mut writer, "hello world!").is_err());
    }
}

#[test]
fn deterministic_property_stress_across_mixed_payloads() {
    let alphabet: &[&str] = &[
        "a",
        "Z",
        "0",
        "-",
        ".",
        "_",
        "~",
        " ",
        "%",
        "+",
        "/",
        "?",
        "#",
        "&",
        "=",
        "\0",
        "\n",
        "\"",
        "'",
        "!",
        "é",
        "ñ",
        "€",
        "日",
        "🦀",
        "🚀",
        "plain-run_123",
    ];
    let mut state: u64 = 0x5EED_CAFE_1234_9876;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    for _ in 0..300 {
        let pieces = usize::try_from(next_u64() % 24).unwrap();
        let mut payload = String::new();
        for _ in 0..pieces {
            let idx = usize::try_from(next_u64() % (alphabet.len() as u64)).unwrap();
            payload.push_str(alphabet[idx]);
        }

        let reference = reference_percent_encode(&payload);
        assert_eq!(percent_encoded_len(&payload), reference.len());

        let mut written = String::new();
        write_percent_encoded(&mut written, &payload).unwrap();
        assert_eq!(written, reference);

        // Test representative caps including 0, small boundary values, random mid-points,
        // exact-fit - 1, exact-fit, exact-fit + 1, and usize::MAX.
        let mut caps = vec![0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 13];
        if !reference.is_empty() {
            caps.push(reference.len() - 1);
            caps.push(usize::try_from(next_u64() % (reference.len() as u64)).unwrap());
        }
        caps.push(reference.len());
        caps.push(reference.len() + 1);
        caps.push(usize::MAX);

        for cap in caps {
            assert_tight_clamp_and_write(&payload, cap);

            for suffix in [0, 1, 3, 6, 12, usize::MAX] {
                let s = clamp_str_percent_encoded_for_suffix(&payload, cap, suffix);
                let b =
                    clamp_utf8_percent_encoded_for_suffix(payload.as_bytes(), cap, suffix).unwrap();
                assert_eq!(s, b);
                if reference.len() <= cap {
                    assert_eq!(s.text(), payload);
                    assert_eq!(s.encoded_len(), reference.len());
                    assert!(!s.was_truncated());
                } else {
                    assert!(s.was_truncated());
                    let expected = clamp_str_percent_encoded(&payload, cap.saturating_sub(suffix));
                    assert_eq!(s.text(), expected.text());
                    assert_eq!(s.encoded_len(), expected.encoded_len());
                }
            }
        }
    }
}

#[test]
fn result_traits_const_accessors_and_metadata_only_debug() {
    let secret = "opaque-secret-token=9f3a🦀";
    let res = clamp_str_percent_encoded(secret, 26);
    // "opaque-secret-token" (19) + "%3D" (3) + "9f3a" (4) = 26; '🦀' needs 12 more.
    assert_eq!(res.text(), "opaque-secret-token=9f3a");
    assert_eq!(
        check_clamp_const_accessors(&res),
        (26, secret.len(), true, 4)
    );

    // AsRef<str>, AsRef<[u8]>, Display
    let as_str: &str = res.as_ref();
    let as_bytes: &[u8] = res.as_ref();
    assert_eq!(as_str, res.text());
    assert_eq!(as_bytes, res.text().as_bytes());
    assert_eq!(format!("{res}"), res.text());

    // Clone, Copy, PartialEq, Eq, Hash on UrlClampResult
    let copied = res;
    let cloned = clone_value(&res);
    assert_eq!(res, copied);
    assert_eq!(res, cloned);
    assert_eq!(hash_of(&res), hash_of(&copied));
    assert_eq!(hash_of(&res), hash_of(&cloned));

    let same_prefix_diff_original = clamp_str_percent_encoded("opaque-secret-token=9f3a", 26);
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
        assert!(!rendered.contains("secret"));
        assert!(!rendered.contains("token"));
        assert!(!rendered.contains("9f3a"));
        assert!(!rendered.contains('🦀'));
        assert!(rendered.contains("UrlClampResult"));
        assert!(rendered.contains("raw_prefix_len"));
        assert!(rendered.contains("encoded_len"));
        assert!(rendered.contains("original_len"));
        assert!(rendered.contains(".."));
    }

    // UrlWriteResult const accessors, traits, and Debug
    let mut dst = [0_u8; 26];
    let w = write_percent_encoded_into(&mut dst, secret);
    assert_eq!(&dst[..w.written_bytes()], b"opaque-secret-token%3D9f3a");
    assert_eq!(
        check_write_const_accessors(&w),
        (26, "opaque-secret-token=9f3a".len(), secret.len(), true, 4)
    );
    let w_copied = w;
    let w_cloned = clone_value(&w);
    assert_eq!(w, w_copied);
    assert_eq!(w, w_cloned);
    assert_eq!(hash_of(&w), hash_of(&w_copied));
    assert_eq!(hash_of(&w), hash_of(&w_cloned));

    let mut w_set = HashSet::new();
    assert!(w_set.insert(w));
    assert!(!w_set.insert(w_copied));
    let mut small = [0_u8; 4];
    let w_other = write_percent_encoded_into(&mut small, secret);
    assert_ne!(w, w_other);
    assert!(w_set.insert(w_other));
    assert_eq!(w_set.len(), 2);

    let w_dbg = format!("{w:?}");
    assert!(w_dbg.contains("UrlWriteResult"));
    assert!(w_dbg.contains("written_bytes"));
    assert!(w_dbg.contains("raw_prefix_len"));
    assert!(w_dbg.contains("original_len"));
}

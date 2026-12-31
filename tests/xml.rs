use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use strfence::xml::{
    XmlClampResult, XmlWriteResult, clamp_str_xml_escaped, clamp_str_xml_escaped_for_suffix,
    clamp_utf8_xml_escaped, clamp_utf8_xml_escaped_for_suffix, write_xml_escaped,
    write_xml_escaped_into, xml_escaped_len,
};

fn reference_xml_escape(input: &str) -> String {
    let mut out = String::new();
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn reference_scalar_escaped_len(ch: char) -> usize {
    match ch {
        '"' => 6,
        '&' | '\'' => 5,
        '<' | '>' => 4,
        other => other.len_utf8(),
    }
}

struct FailingWriter {
    fail_on_call: usize,
    calls: usize,
}

impl FailingWriter {
    const fn new(fail_on_call: usize) -> Self {
        Self {
            fail_on_call,
            calls: 0,
        }
    }
}

impl std::fmt::Write for FailingWriter {
    fn write_str(&mut self, _s: &str) -> std::fmt::Result {
        let current = self.calls;
        self.calls += 1;
        if current == self.fail_on_call {
            Err(std::fmt::Error)
        } else {
            Ok(())
        }
    }
}

struct CountingWriter {
    out: String,
    calls: usize,
}

impl CountingWriter {
    const fn new() -> Self {
        Self {
            out: String::new(),
            calls: 0,
        }
    }
}

impl std::fmt::Write for CountingWriter {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.calls += 1;
        self.out.push_str(s);
        Ok(())
    }
}

const fn check_clamp_const_accessors(r: &XmlClampResult<'_>) -> (usize, usize, bool, usize) {
    (
        r.escaped_len(),
        r.original_len(),
        r.was_truncated(),
        r.dropped_bytes(),
    )
}

const fn check_write_const_accessors(r: &XmlWriteResult) -> (usize, usize, usize, bool, usize) {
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

struct SplitMix64(u64);

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        let rem = self.next_u64() % (bound as u64);
        usize::try_from(rem).expect("remainder fits in usize")
    }
}

fn assert_clamp_and_write_match_oracle(sample: &str, cap: usize) {
    let s_res = clamp_str_xml_escaped(sample, cap);
    let b_res = clamp_utf8_xml_escaped(sample.as_bytes(), cap).expect("valid UTF-8");
    assert_eq!(s_res, b_res, "sample={sample:?}, cap={cap}");
    assert_eq!(s_res.text().as_ptr(), sample.as_ptr());

    let rendered = reference_xml_escape(s_res.text());
    assert_eq!(rendered.len(), s_res.escaped_len());
    assert!(s_res.escaped_len() <= cap);
    assert_eq!(s_res.original_len(), sample.len());
    assert_eq!(s_res.was_truncated(), s_res.text().len() < sample.len());
    assert_eq!(s_res.dropped_bytes(), sample.len() - s_res.text().len());

    let mut streamed = String::new();
    write_xml_escaped(&mut streamed, s_res.text()).unwrap();
    assert_eq!(streamed, rendered);

    if s_res.was_truncated() {
        let next_ch = sample[s_res.text().len()..].chars().next().unwrap();
        let next_cost = reference_scalar_escaped_len(next_ch);
        assert!(
            s_res.escaped_len().saturating_add(next_cost) > cap,
            "not tight for sample={sample:?}, cap={cap}: retained={} next={next_ch:?}",
            s_res.escaped_len()
        );
    } else {
        assert_eq!(s_res.text(), sample);
        assert_eq!(s_res.dropped_bytes(), 0);
    }

    if cap <= 4096 {
        let mut buf = vec![0xCC_u8; cap];
        let w = write_xml_escaped_into(&mut buf, sample);
        assert_eq!(&buf[..w.written_bytes()], rendered.as_bytes());
        assert_eq!(w.written_bytes(), s_res.escaped_len());
        assert_eq!(w.raw_prefix_len(), s_res.text().len());
        assert_eq!(w.original_len(), sample.len());
        assert_eq!(w.was_truncated(), s_res.was_truncated());
        assert_eq!(w.dropped_bytes(), s_res.dropped_bytes());
        for &sentinel in &buf[w.written_bytes()..] {
            assert_eq!(sentinel, 0xCC, "sentinel corrupted past written_bytes");
        }
        assert!(std::str::from_utf8(&buf[..w.written_bytes()]).is_ok());
    }
}

#[test]
fn xml_five_entities_never_half_emitted_at_every_boundary_cap() {
    let cases = [
        ("&", "&amp;", 5),
        ("<", "&lt;", 4),
        (">", "&gt;", 4),
        ("\"", "&quot;", 6),
        ("'", "&#39;", 5),
    ];

    for (raw, entity, entity_len) in cases {
        assert_eq!(entity.len(), entity_len);
        assert_eq!(xml_escaped_len(raw), entity_len);

        let mut out = String::new();
        write_xml_escaped(&mut out, raw).unwrap();
        assert_eq!(out, entity);

        // Caps strictly below entity length must retain nothing (never half-emit).
        for cap in 0..entity_len {
            let res = clamp_str_xml_escaped(raw, cap);
            assert_eq!(res.text(), "", "raw={raw:?}, cap={cap}");
            assert_eq!(res.escaped_len(), 0);
            assert_eq!(res.original_len(), 1);
            assert!(res.was_truncated());
            assert_eq!(res.dropped_bytes(), 1);

            let mut buf = vec![0xAA_u8; cap];
            let w = write_xml_escaped_into(&mut buf, raw);
            assert_eq!(w.written_bytes(), 0);
            assert_eq!(w.raw_prefix_len(), 0);
            assert!(w.was_truncated());
            assert!(buf.iter().all(|&b| b == 0xAA));
        }

        // Caps >= entity length retain the complete entity.
        for cap in [entity_len, entity_len + 1, usize::MAX] {
            let res = clamp_str_xml_escaped(raw, cap);
            assert_eq!(res.text(), raw);
            assert_eq!(res.escaped_len(), entity_len);
            assert!(!res.was_truncated());
            assert_eq!(res.dropped_bytes(), 0);
            assert_clamp_and_write_match_oracle(raw, cap);
        }

        // Prefixed and suffixed entity boundaries: "a<entity>b".
        let wrapped = format!("a{raw}b");
        for cap in (0..=entity_len + 4).chain([usize::MAX]) {
            assert_clamp_and_write_match_oracle(&wrapped, cap);
        }
        // Cap = 1 + entity_len - 1 retains only "a", never partial entity.
        let just_short = clamp_str_xml_escaped(&wrapped, entity_len);
        assert_eq!(just_short.text(), "a");
        assert_eq!(just_short.escaped_len(), 1);
        // Cap = 1 + entity_len retains "a" + raw, dropping "b".
        let exact_entity = clamp_str_xml_escaped(&wrapped, 1 + entity_len);
        assert_eq!(exact_entity.text(), &wrapped[..2]);
        assert_eq!(exact_entity.escaped_len(), 1 + entity_len);
        assert!(exact_entity.was_truncated());
    }
}

#[test]
fn xml_all_ascii_bytes_individually_and_combined() {
    let mut all_ascii = String::with_capacity(128);
    let mut single_buf = [0_u8; 1];

    for b in 0_u8..=127 {
        single_buf[0] = b;
        let single = std::str::from_utf8(&single_buf).unwrap();
        let expected = reference_xml_escape(single);
        assert_eq!(xml_escaped_len(single), expected.len(), "byte=0x{b:02X}");

        let mut actual = String::new();
        write_xml_escaped(&mut actual, single).unwrap();
        assert_eq!(actual, expected, "byte=0x{b:02X}");

        for cap in (0..=expected.len() + 1).chain([usize::MAX]) {
            assert_clamp_and_write_match_oracle(single, cap);
        }
        all_ascii.push(char::from(b));
    }

    // Verify all 128 ASCII bytes combined: 5 specials add (4+3+3+5+4) = 19 extra bytes.
    let expected_all = reference_xml_escape(&all_ascii);
    assert_eq!(expected_all.len(), 128 + 19);
    assert_eq!(xml_escaped_len(&all_ascii), 147);

    let mut actual_all = String::new();
    write_xml_escaped(&mut actual_all, &all_ascii).unwrap();
    assert_eq!(actual_all, expected_all);

    for cap in (0..=expected_all.len() + 2).chain([usize::MAX]) {
        assert_clamp_and_write_match_oracle(&all_ascii, cap);
    }
}

#[test]
fn xml_multibyte_utf8_mixed_with_entities_and_plain_run_batching() {
    let samples = [
        "",
        "plain ascii text without entities",
        "&<>\"'",
        "a&é<€>🦀\"'z",
        "🦀&🦀<🦀>🦀\"🦀'🦀",
        "<script attr=\"café&'日本語'\">🦀</script>",
        "é€🦀",
        "\u{0000}\u{0009}\u{000a}\u{000d}\u{001f}\u{007f}\u{0080}\u{07ff}\u{0800}\u{d7ff}\u{e000}\u{ffff}\u{10000}\u{10ffff}&<>\"'",
        "&&&<<<>>>\"\"\"'''",
    ];

    for sample in samples {
        let expected = reference_xml_escape(sample);
        assert_eq!(xml_escaped_len(sample), expected.len());

        let mut actual = String::new();
        write_xml_escaped(&mut actual, sample).unwrap();
        assert_eq!(actual, expected);

        for cap in (0..=expected.len() + 2).chain([usize::MAX]) {
            assert_clamp_and_write_match_oracle(sample, cap);
        }
    }

    // Verify plain-run batching: plain strings issue at most 1 write_str call,
    // empty string issues 0 calls, and "hello&world" issues 3 calls ("hello", "&amp;", "world").
    let mut empty_w = CountingWriter::new();
    write_xml_escaped(&mut empty_w, "").unwrap();
    assert_eq!(empty_w.calls, 0);
    assert_eq!(empty_w.out, "");

    let mut plain_w = CountingWriter::new();
    write_xml_escaped(&mut plain_w, "café 日本語 🦀").unwrap();
    assert_eq!(plain_w.calls, 1);
    assert_eq!(plain_w.out, "café 日本語 🦀");

    let mut mixed_w = CountingWriter::new();
    write_xml_escaped(&mut mixed_w, "hello&world").unwrap();
    assert_eq!(mixed_w.calls, 3);
    assert_eq!(mixed_w.out, "hello&amp;world");

    let mut leading_trailing_w = CountingWriter::new();
    write_xml_escaped(&mut leading_trailing_w, "<café>").unwrap();
    assert_eq!(leading_trailing_w.calls, 3);
    assert_eq!(leading_trailing_w.out, "&lt;café&gt;");
}

#[test]
fn xml_write_error_propagation_and_zero_len_dst() {
    // Empty input does not invoke writer.
    assert!(write_xml_escaped(&mut FailingWriter::new(0), "").is_ok());

    // Fails on plain prefix (call 0), entity (call 1), and plain suffix (call 2).
    assert!(write_xml_escaped(&mut FailingWriter::new(0), "a&b").is_err());
    assert!(write_xml_escaped(&mut FailingWriter::new(1), "a&b").is_err());
    assert!(write_xml_escaped(&mut FailingWriter::new(2), "a&b").is_err());
    assert!(write_xml_escaped(&mut FailingWriter::new(3), "a&b").is_ok());

    // Fails on leading entity (call 0).
    assert!(write_xml_escaped(&mut FailingWriter::new(0), "<tag>").is_err());

    // Zero-length destination slice for empty and non-empty inputs.
    let empty_w = write_xml_escaped_into(&mut [], "");
    assert_eq!(check_write_const_accessors(&empty_w), (0, 0, 0, false, 0));

    let nonempty_w = write_xml_escaped_into(&mut [], "a&🦀");
    assert_eq!(
        check_write_const_accessors(&nonempty_w),
        (0, 0, "a&🦀".len(), true, "a&🦀".len())
    );
}

#[test]
fn xml_suffix_reservation_exact_fit_truncated_and_oversized_suffix() {
    let samples = [
        "",
        "a",
        "&",
        "<",
        ">",
        "\"",
        "'",
        "a&",
        "a&b",
        "a&bc",
        "a\"b<c>d'e",
        "a&é<€>🦀\"'",
        "🦀&🦀",
        "plain text 0123456789",
    ];

    for sample in samples {
        let full_esc = xml_escaped_len(sample);

        for max_esc in (0..=full_esc + 2).chain([usize::MAX]) {
            for suffix_esc in [0, 1, 2, 3, 4, 5, 6, 12, usize::MAX] {
                let s_res = clamp_str_xml_escaped_for_suffix(sample, max_esc, suffix_esc);
                let b_res =
                    clamp_utf8_xml_escaped_for_suffix(sample.as_bytes(), max_esc, suffix_esc)
                        .expect("valid UTF-8");
                assert_eq!(
                    s_res, b_res,
                    "sample={sample:?}, max_esc={max_esc}, suffix_esc={suffix_esc}"
                );
                assert_eq!(s_res.text().as_ptr(), sample.as_ptr());
                assert_eq!(s_res.original_len(), sample.len());
                assert_eq!(s_res.escaped_len(), xml_escaped_len(s_res.text()));

                if suffix_esc == 0 {
                    assert_eq!(s_res, clamp_str_xml_escaped(sample, max_esc));
                }

                if full_esc <= max_esc {
                    // Exact fit or under-fit: NO truncation, NO suffix reserved.
                    assert_eq!(s_res.text(), sample);
                    assert_eq!(s_res.escaped_len(), full_esc);
                    assert!(!s_res.was_truncated());
                    assert_eq!(s_res.dropped_bytes(), 0);
                } else {
                    // Truncated: matches clamping to `max_esc.saturating_sub(suffix_esc)`.
                    assert!(s_res.was_truncated());
                    let expected =
                        clamp_str_xml_escaped(sample, max_esc.saturating_sub(suffix_esc));
                    assert_eq!(s_res.text(), expected.text());
                    assert_eq!(s_res.escaped_len(), expected.escaped_len());
                    assert_eq!(s_res.dropped_bytes(), sample.len() - expected.text().len());
                    if suffix_esc <= max_esc {
                        assert!(s_res.escaped_len() + suffix_esc <= max_esc);
                    } else {
                        assert_eq!(s_res.text(), "");
                        assert_eq!(s_res.escaped_len(), 0);
                    }
                }
            }
        }
    }

    // Explicitly exercise both branches of `clamp_utf8_xml_escaped_for_suffix`:
    // 1. Raw input fits `max_esc`, but entity expansion causes truncation.
    let exp_trunc = clamp_utf8_xml_escaped_for_suffix(b"a&", 5, 3).unwrap();
    assert_eq!(exp_trunc.text(), "a");
    assert_eq!(exp_trunc.escaped_len(), 1);
    assert_eq!(exp_trunc.original_len(), 2);
    assert!(exp_trunc.was_truncated());

    // 2. Raw input already exceeds `max_esc` (`validated.was_truncated() == true`).
    let raw_trunc = clamp_utf8_xml_escaped_for_suffix(b"a&bcdefgh", 6, 3).unwrap();
    assert_eq!(raw_trunc.text(), "a");
    assert_eq!(raw_trunc.escaped_len(), 1);
    assert_eq!(raw_trunc.original_len(), 9);
    assert!(raw_trunc.was_truncated());
}

#[test]
fn clamp_utf8_xml_escaped_matches_std_utf8_errors_small_and_one_mib_tail() {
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
        b"a&b\xff",
        b"<tag>\xed\xa0\x80</tag>",
        b"caf\xc3&",
        b"\"quote'\xf0\x9f\xa6",
        b"&<>\"'\x80tail",
    ];

    for &bad in adversarial {
        let expected = std::str::from_utf8(bad).unwrap_err();
        for cap in [0, 1, 2, 4, 5, 6, bad.len(), usize::MAX] {
            let err = clamp_utf8_xml_escaped(bad, cap).unwrap_err();
            assert_eq!(err, expected, "bad={bad:?}, cap={cap}");
            assert_eq!(err.valid_up_to(), expected.valid_up_to());
            assert_eq!(err.error_len(), expected.error_len());

            for suffix in [0, 1, 3, 16, usize::MAX] {
                let s_err = clamp_utf8_xml_escaped_for_suffix(bad, cap, suffix).unwrap_err();
                assert_eq!(s_err, expected, "bad={bad:?}, cap={cap}, suffix={suffix}");
            }
        }
    }

    // 1 MiB buffers exercising prefix-first and SIMD tail validation paths.
    let one_mib_ascii: Vec<u8> = b"abc&def<ghi>jkl\"mno'pqrs".repeat(43_691); // > 1 MiB
    assert!(one_mib_ascii.len() >= 1_048_576);
    let one_mib_utf8: Vec<u8> = "café&€<🦀>\"'".as_bytes().repeat(65_536); // > 1 MiB (17-byte phase)
    assert!(one_mib_utf8.len() >= 1_048_576);

    for (label, data) in [
        ("ascii_1mib", one_mib_ascii.as_slice()),
        ("utf8_1mib", one_mib_utf8.as_slice()),
    ] {
        let as_str = std::str::from_utf8(data).unwrap();
        for cap in [0, 1, 5, 64, 4096, 65_536, usize::MAX] {
            let s_res = clamp_str_xml_escaped(as_str, cap);
            let b_res = clamp_utf8_xml_escaped(data, cap).unwrap();
            assert_eq!(s_res, b_res, "label={label}, cap={cap}");

            let s_suf = clamp_str_xml_escaped_for_suffix(as_str, cap, 3);
            let b_suf = clamp_utf8_xml_escaped_for_suffix(data, cap, 3).unwrap();
            assert_eq!(s_suf, b_suf, "label={label} suffix, cap={cap}");
        }

        // Inject invalid byte before cap, at cap, just after cap, middle, and 1 MiB tail.
        let len = data.len();
        let cap = 256_usize;
        let error_positions = [0, 1, 32, cap - 1, cap, cap + 1, 4096, 524_288, len - 1];
        for pos in error_positions {
            let mut corrupted = data.to_vec();
            corrupted[pos] = 0xFF;
            let expected = std::str::from_utf8(&corrupted).unwrap_err();
            for test_cap in [0, 1, cap, 4096, usize::MAX] {
                let err = clamp_utf8_xml_escaped(&corrupted, test_cap).unwrap_err();
                assert_eq!(
                    err, expected,
                    "label={label}, pos={pos}, test_cap={test_cap}"
                );
                let s_err = clamp_utf8_xml_escaped_for_suffix(&corrupted, test_cap, 3).unwrap_err();
                assert_eq!(
                    s_err, expected,
                    "label={label} suffix, pos={pos}, test_cap={test_cap}"
                );
            }
        }

        // Non-0xFF invalid sequences and truncated EOF at the very end of the 1 MiB buffer.
        for bad_tail in [
            &b"\xed\xa0\x80"[..],
            &b"\xc0\xaf"[..],
            &b"\xf4\x90\x80\x80"[..],
            &b"\xf0\x9f\xa6"[..],
        ] {
            let mut corrupted = data.to_vec();
            corrupted.extend_from_slice(bad_tail);
            let expected = std::str::from_utf8(&corrupted).unwrap_err();
            for test_cap in [0, 16, cap, usize::MAX] {
                assert_eq!(
                    clamp_utf8_xml_escaped(&corrupted, test_cap).unwrap_err(),
                    expected
                );
                assert_eq!(
                    clamp_utf8_xml_escaped_for_suffix(&corrupted, test_cap, 4).unwrap_err(),
                    expected
                );
            }
        }
    }
}

#[test]
fn xml_deterministic_property_stress_matches_reference_oracle() {
    const ALPHABET: &[&str] = &[
        "a",
        "Z",
        "0",
        " ",
        "&",
        "<",
        ">",
        "\"",
        "'",
        "\0",
        "\t",
        "\n",
        "\r",
        "\x1f",
        "\x7f",
        "é",
        "ñ",
        "€",
        "日",
        "本",
        "🦀",
        "🎉",
        "\u{07ff}",
        "\u{0800}",
        "\u{ffff}",
        "\u{10000}",
    ];

    let mut rng = SplitMix64::new(0x57F0_CE00_0003_A11C);

    for _case in 0..300 {
        let len_tokens = rng.next_usize(40);
        let mut sample = String::new();
        for _ in 0..len_tokens {
            let tok = ALPHABET[rng.next_usize(ALPHABET.len())];
            sample.push_str(tok);
        }

        let ref_escaped = reference_xml_escape(&sample);
        assert_eq!(xml_escaped_len(&sample), ref_escaped.len());

        let mut streamed = String::new();
        write_xml_escaped(&mut streamed, &sample).unwrap();
        assert_eq!(streamed, ref_escaped);

        // Probe several random caps and edge caps per generated sample.
        let mut caps = vec![
            0,
            1,
            ref_escaped.len().saturating_sub(1),
            ref_escaped.len(),
            ref_escaped.len() + 1,
        ];
        for _ in 0..6 {
            caps.push(rng.next_usize(ref_escaped.len() + 8));
        }

        for cap in caps {
            assert_clamp_and_write_match_oracle(&sample, cap);

            let suffix = match rng.next_usize(6) {
                0 => 0,
                1 => 1,
                2 => 3,
                3 => cap,
                4 => cap.saturating_add(5),
                _ => rng.next_usize(16),
            };
            let s_suf = clamp_str_xml_escaped_for_suffix(&sample, cap, suffix);
            let b_suf = clamp_utf8_xml_escaped_for_suffix(sample.as_bytes(), cap, suffix).unwrap();
            assert_eq!(s_suf, b_suf);

            if ref_escaped.len() <= cap {
                assert_eq!(s_suf.text(), sample);
                assert_eq!(s_suf.escaped_len(), ref_escaped.len());
                assert!(!s_suf.was_truncated());
            } else {
                assert!(s_suf.was_truncated());
                let expected = clamp_str_xml_escaped(&sample, cap.saturating_sub(suffix));
                assert_eq!(s_suf.text(), expected.text());
                assert_eq!(s_suf.escaped_len(), expected.escaped_len());
                assert_eq!(s_suf.original_len(), sample.len());
                if suffix <= cap {
                    assert!(s_suf.escaped_len() + suffix <= cap);
                } else {
                    assert_eq!(s_suf.text(), "");
                    assert_eq!(s_suf.escaped_len(), 0);
                }
            }
        }
    }
}

#[test]
fn xml_result_traits_const_accessors_and_metadata_only_debug() {
    let secret = "opaque-payload-<token>&9f3a\"'🦀";
    let res = clamp_str_xml_escaped(secret, 20);
    // "opaque-payload-" (15 B) + "&lt;" (4 B) = 19 B; 't' brings total to 20 B.
    assert_eq!(res.text(), "opaque-payload-<t");
    assert_eq!(
        check_clamp_const_accessors(&res),
        (
            20,
            secret.len(),
            true,
            secret.len() - "opaque-payload-<t".len()
        )
    );

    // AsRef<str>, AsRef<[u8]>, Display (Display emits unescaped raw prefix).
    let as_str: &str = res.as_ref();
    let as_bytes: &[u8] = res.as_ref();
    assert_eq!(as_str, res.text());
    assert_eq!(as_bytes, res.text().as_bytes());
    assert_eq!(format!("{res}"), res.text());

    // Clone, Copy, PartialEq, Eq, Hash on XmlClampResult.
    let copied = res;
    let cloned = clone_value(&res);
    assert_eq!(res, copied);
    assert_eq!(res, cloned);
    assert_eq!(hash_of(&res), hash_of(&copied));
    assert_eq!(hash_of(&res), hash_of(&cloned));

    let same_prefix_diff_original = clamp_str_xml_escaped("opaque-payload-<t", 20);
    assert_eq!(res.text(), same_prefix_diff_original.text());
    assert_ne!(res, same_prefix_diff_original);

    let mut set = HashSet::new();
    assert!(set.insert(res));
    assert!(!set.insert(copied));
    assert!(set.insert(same_prefix_diff_original));
    assert_eq!(set.len(), 2);

    // Metadata-only Debug on XmlClampResult: NEVER leaks borrowed text.
    for rendered in [format!("{res:?}"), format!("{res:#?}")] {
        assert!(!rendered.contains("opaque"));
        assert!(!rendered.contains("payload"));
        assert!(!rendered.contains("token"));
        assert!(!rendered.contains("9f3a"));
        assert!(!rendered.contains('<'));
        assert!(!rendered.contains('&'));
        assert!(!rendered.contains('🦀'));
        assert!(rendered.contains("XmlClampResult"));
        assert!(rendered.contains("raw_prefix_len"));
        assert!(rendered.contains("escaped_len"));
        assert!(rendered.contains("original_len"));
        assert!(rendered.contains(".."));
    }

    // Clone, Copy, Debug, PartialEq, Eq, Hash, const accessors on XmlWriteResult.
    let mut buf = [0_u8; 20];
    let w_res = write_xml_escaped_into(&mut buf, secret);
    assert_eq!(&buf[..w_res.written_bytes()], b"opaque-payload-&lt;t");
    assert_eq!(
        check_write_const_accessors(&w_res),
        (
            20,
            "opaque-payload-<t".len(),
            secret.len(),
            true,
            secret.len() - "opaque-payload-<t".len()
        )
    );
    let w_copied = w_res;
    let w_cloned = clone_value(&w_res);
    assert_eq!(w_res, w_copied);
    assert_eq!(w_res, w_cloned);
    assert_eq!(hash_of(&w_res), hash_of(&w_copied));
    assert_eq!(hash_of(&w_res), hash_of(&w_cloned));

    let mut w_buf2 = [0_u8; 20];
    let w_diff = write_xml_escaped_into(&mut w_buf2, "opaque-payload-<t");
    assert_ne!(w_res, w_diff);

    let mut w_set = HashSet::new();
    assert!(w_set.insert(w_res));
    assert!(!w_set.insert(w_copied));
    assert!(w_set.insert(w_diff));
    assert_eq!(w_set.len(), 2);

    let w_debug = format!("{w_res:?}");
    assert!(w_debug.contains("XmlWriteResult"));
    assert!(!w_debug.contains("opaque"));
    assert!(!w_debug.contains("payload"));
}

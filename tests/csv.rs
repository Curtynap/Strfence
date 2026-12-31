use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use strfence::csv::{
    CsvClampResult, CsvWriteResult, clamp_str_csv_field, clamp_str_csv_field_for_suffix,
    clamp_utf8_csv_field, clamp_utf8_csv_field_for_suffix, csv_field_len, needs_csv_quoting,
    write_csv_field, write_csv_field_into,
};

fn reference_needs_quoting(input: &str) -> bool {
    input
        .chars()
        .any(|ch| matches!(ch, ',' | '"' | '\r' | '\n'))
}

fn reference_csv_encode(input: &str) -> String {
    if !reference_needs_quoting(input) {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        if ch == '"' {
            out.push_str("\"\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
    out
}

fn reference_csv_decode(encoded: &str) -> Result<String, &'static str> {
    if let Some(rest) = encoded.strip_prefix('"') {
        let Some(inner) = rest.strip_suffix('"') else {
            return Err("missing closing quote");
        };
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '"' {
                if chars.next() != Some('"') {
                    return Err("unpaired double quote inside quoted field");
                }
                out.push('"');
            } else {
                out.push(ch);
            }
        }
        if !reference_needs_quoting(&out) {
            return Err("unnecessarily quoted field");
        }
        Ok(out)
    } else {
        if reference_needs_quoting(encoded) {
            return Err("unquoted field contains trigger character");
        }
        Ok(encoded.to_owned())
    }
}

struct CountingWriter {
    out: String,
    calls: usize,
    fail_on_call: Option<usize>,
}

impl CountingWriter {
    const fn new() -> Self {
        Self {
            out: String::new(),
            calls: 0,
            fail_on_call: None,
        }
    }

    const fn failing_on(call_index: usize) -> Self {
        Self {
            out: String::new(),
            calls: 0,
            fail_on_call: Some(call_index),
        }
    }
}

impl std::fmt::Write for CountingWriter {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let current = self.calls;
        self.calls += 1;
        if self.fail_on_call == Some(current) {
            return Err(std::fmt::Error);
        }
        self.out.push_str(s);
        Ok(())
    }
}

const fn check_clamp_const_accessors(r: &CsvClampResult<'_>) -> (usize, bool, usize, bool, usize) {
    (
        r.encoded_len(),
        r.needs_quoting(),
        r.original_len(),
        r.was_truncated(),
        r.dropped_bytes(),
    )
}

const fn check_write_const_accessors(
    r: &CsvWriteResult,
) -> (usize, usize, usize, bool, bool, usize) {
    (
        r.written_bytes(),
        r.raw_prefix_len(),
        r.original_len(),
        r.quoted(),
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
    let s_res = clamp_str_csv_field(sample, cap);
    let b_res = clamp_utf8_csv_field(sample.as_bytes(), cap).expect("valid UTF-8");
    assert_eq!(s_res, b_res, "sample={sample:?}, cap={cap}");
    assert_eq!(s_res.text().as_ptr(), sample.as_ptr());

    let rendered = reference_csv_encode(s_res.text());
    let expected_quoting = reference_needs_quoting(s_res.text());
    assert_eq!(s_res.encoded_len(), rendered.len());
    assert_eq!(csv_field_len(s_res.text()), rendered.len());
    assert_eq!(s_res.needs_quoting(), expected_quoting);
    assert_eq!(needs_csv_quoting(s_res.text()), expected_quoting);
    assert!(s_res.encoded_len() <= cap);
    assert_eq!(s_res.original_len(), sample.len());
    assert_eq!(s_res.was_truncated(), s_res.text().len() < sample.len());
    assert_eq!(s_res.dropped_bytes(), sample.len() - s_res.text().len());

    let mut streamed = String::new();
    write_csv_field(&mut streamed, s_res.text()).unwrap();
    assert_eq!(streamed, rendered);
    assert_eq!(reference_csv_decode(&streamed).unwrap(), s_res.text());

    if s_res.was_truncated() {
        let next_ch = sample[s_res.text().len()..].chars().next().unwrap();
        let next_end = s_res.text().len() + next_ch.len_utf8();
        let next_encoded = reference_csv_encode(&sample[..next_end]);
        assert!(
            next_encoded.len() > cap,
            "not tight for sample={sample:?}, cap={cap}: retained={:?} ({} B), next_prefix={:?} ({} B)",
            s_res.text(),
            s_res.encoded_len(),
            &sample[..next_end],
            next_encoded.len(),
        );
    } else {
        assert_eq!(s_res.text(), sample);
        assert_eq!(s_res.dropped_bytes(), 0);
    }

    if cap <= 4096 {
        let mut buf = vec![0xCC_u8; cap];
        let w = write_csv_field_into(&mut buf, sample);
        assert_eq!(w.written_bytes(), rendered.len());
        assert_eq!(&buf[..w.written_bytes()], rendered.as_bytes());
        assert_eq!(w.raw_prefix_len(), s_res.text().len());
        assert_eq!(w.original_len(), sample.len());
        assert_eq!(w.quoted(), expected_quoting);
        assert_eq!(w.was_truncated(), s_res.was_truncated());
        assert_eq!(w.dropped_bytes(), s_res.dropped_bytes());
        for &sentinel in &buf[w.written_bytes()..] {
            assert_eq!(sentinel, 0xCC, "sentinel corrupted past written_bytes");
        }
        let written_str = std::str::from_utf8(&buf[..w.written_bytes()]).expect("valid UTF-8");
        assert_eq!(reference_csv_decode(written_str).unwrap(), s_res.text());
    }
}

#[test]
fn csv_unquoted_plain_fields_empty_and_all_ascii_bytes() {
    // Empty field: never quoted, zero bytes.
    assert!(!needs_csv_quoting(""));
    assert_eq!(csv_field_len(""), 0);
    for cap in [0, 1, 2, 4, usize::MAX] {
        let res = clamp_str_csv_field("", cap);
        assert_eq!(res.text(), "");
        assert_eq!(check_clamp_const_accessors(&res), (0, false, 0, false, 0));
        assert_clamp_and_write_match_oracle("", cap);
    }

    // Plain ASCII and non-trigger punctuation/whitespace/UTF-8.
    let plain_samples = [
        "hello",
        "spaces and\ttabs",
        ";semi:'single'|=1+1|+cmd|-2|@sum|\\backslash",
        "café",
        "日本語",
        "🦀🚀",
    ];
    for sample in plain_samples {
        assert!(!needs_csv_quoting(sample), "sample={sample:?}");
        assert_eq!(csv_field_len(sample), sample.len());
        for cap in (0..=sample.len() + 2).chain([usize::MAX]) {
            assert_clamp_and_write_match_oracle(sample, cap);
        }
    }

    // Every single ASCII byte 0x00..=0x7F individually and combined.
    let mut trigger_count = 0_usize;
    let mut all_ascii = String::with_capacity(128);
    let mut single_buf = [0_u8; 1];

    for b in 0_u8..=127 {
        single_buf[0] = b;
        let single = std::str::from_utf8(&single_buf).unwrap();
        let expected_quote = matches!(b, b',' | b'"' | b'\r' | b'\n');
        if expected_quote {
            trigger_count += 1;
        }
        assert_eq!(needs_csv_quoting(single), expected_quote, "byte=0x{b:02X}");
        let expected = reference_csv_encode(single);
        assert_eq!(csv_field_len(single), expected.len(), "byte=0x{b:02X}");

        let mut actual = String::new();
        write_csv_field(&mut actual, single).unwrap();
        assert_eq!(actual, expected, "byte=0x{b:02X}");
        assert_eq!(reference_csv_decode(&actual).unwrap(), single);

        for cap in (0..=expected.len() + 1).chain([usize::MAX]) {
            assert_clamp_and_write_match_oracle(single, cap);
        }
        all_ascii.push(char::from(b));
    }

    assert_eq!(trigger_count, 4);
    // All 128 ASCII bytes: 1 double quote (+1) + surrounding quotes (+2) = 131 bytes.
    assert!(needs_csv_quoting(&all_ascii));
    assert_eq!(csv_field_len(&all_ascii), 131);
    for cap in (0..=133).chain([usize::MAX]) {
        assert_clamp_and_write_match_oracle(&all_ascii, cap);
    }
}

#[test]
fn csv_quoting_triggers_and_boundary_cliffs() {
    // Explicit cliff 1: "a,b" at caps 0..=6.
    let comma_cliff: [(usize, &str, usize, bool, bool); 7] = [
        (0, "", 0, false, true),
        (1, "a", 1, false, true),
        (2, "a", 1, false, true),
        (3, "a", 1, false, true),
        (4, "a,", 4, true, true),
        (5, "a,b", 5, true, false),
        (6, "a,b", 5, true, false),
    ];
    for (cap, text, enc_len, quoted, truncated) in comma_cliff {
        let res = clamp_str_csv_field("a,b", cap);
        assert_eq!(res.text(), text, "a,b cap={cap}");
        assert_eq!(res.encoded_len(), enc_len, "a,b cap={cap}");
        assert_eq!(res.needs_quoting(), quoted, "a,b cap={cap}");
        assert_eq!(res.was_truncated(), truncated, "a,b cap={cap}");
        assert_clamp_and_write_match_oracle("a,b", cap);
    }

    // Explicit cliff 2: "\"a" at caps 0..=6.
    let leading_quote_cliff: [(usize, &str, usize, bool, bool); 7] = [
        (0, "", 0, false, true),
        (1, "", 0, false, true),
        (2, "", 0, false, true),
        (3, "", 0, false, true),
        (4, "\"", 4, true, true),
        (5, "\"a", 5, true, false),
        (6, "\"a", 5, true, false),
    ];
    for (cap, text, enc_len, quoted, truncated) in leading_quote_cliff {
        let res = clamp_str_csv_field("\"a", cap);
        assert_eq!(res.text(), text, "\"a cap={cap}");
        assert_eq!(res.encoded_len(), enc_len, "\"a cap={cap}");
        assert_eq!(res.needs_quoting(), quoted, "\"a cap={cap}");
        assert_eq!(res.was_truncated(), truncated, "\"a cap={cap}");
        assert_clamp_and_write_match_oracle("\"a", cap);
    }

    // Explicit cliff 3: "a\"b" at caps 0..=7 (4-byte transition cliff from "a" to "a\"").
    let middle_quote_cliff: [(usize, &str, usize, bool, bool); 8] = [
        (0, "", 0, false, true),
        (1, "a", 1, false, true),
        (2, "a", 1, false, true),
        (3, "a", 1, false, true),
        (4, "a", 1, false, true),
        (5, "a\"", 5, true, true),
        (6, "a\"b", 6, true, false),
        (7, "a\"b", 6, true, false),
    ];
    for (cap, text, enc_len, quoted, truncated) in middle_quote_cliff {
        let res = clamp_str_csv_field("a\"b", cap);
        assert_eq!(res.text(), text, "a\"b cap={cap}");
        assert_eq!(res.encoded_len(), enc_len, "a\"b cap={cap}");
        assert_eq!(res.needs_quoting(), quoted, "a\"b cap={cap}");
        assert_eq!(res.was_truncated(), truncated, "a\"b cap={cap}");
        assert_clamp_and_write_match_oracle("a\"b", cap);
    }

    // All four triggers in varied positions (leading, middle, trailing, repeated).
    let trigger_samples = [
        ",",
        "\"",
        "\r",
        "\n",
        "\r\n",
        "\"\"",
        "\"\"\"",
        ",,",
        ",a",
        "\ra",
        "\na",
        "a\rb",
        "a\nb",
        "a\r\nb",
        "a,b\"c\rd\ne",
        ",\"a\"",
        "\"a\",\"b\"",
    ];
    for sample in trigger_samples {
        assert!(needs_csv_quoting(sample));
        let full = csv_field_len(sample);
        for cap in (0..=full + 2).chain([usize::MAX]) {
            assert_clamp_and_write_match_oracle(sample, cap);
        }
    }
}

#[test]
fn csv_multibyte_utf8_mixed_with_quotes_commas_and_newlines() {
    let samples = [
        "é,€\"🦀\r\n",
        "🦀,🦀",
        "🦀\"🦀",
        "aé,b",
        "\"🦀\"",
        "café, \"naïve\"\r\n日本語",
        "é€🦀",
        "\u{0000}\u{007f}\u{0080}\u{07ff}\u{0800}\u{d7ff}\u{e000}\u{ffff}\u{10000}\u{10ffff},\"x\"\r\n",
    ];

    for sample in samples {
        let full = reference_csv_encode(sample);
        assert_eq!(csv_field_len(sample), full.len());
        assert_eq!(needs_csv_quoting(sample), reference_needs_quoting(sample));

        let mut out = String::new();
        write_csv_field(&mut out, sample).unwrap();
        assert_eq!(out, full);
        assert_eq!(reference_csv_decode(&out).unwrap(), sample);

        for cap in (0..=full.len() + 2).chain([usize::MAX]) {
            assert_clamp_and_write_match_oracle(sample, cap);
        }
    }

    // Specific multi-byte + quoting transition check:
    // "🦀" (4 B) fits unquoted at cap 4..=6; adding ',' needs `"🦀,"` (7 B).
    let before_comma = clamp_str_csv_field("🦀,x", 6);
    assert_eq!(before_comma.text(), "🦀");
    assert_eq!(before_comma.encoded_len(), 4);
    assert!(!before_comma.needs_quoting());

    let with_comma = clamp_str_csv_field("🦀,x", 7);
    assert_eq!(with_comma.text(), "🦀,");
    assert_eq!(with_comma.encoded_len(), 7);
    assert!(with_comma.needs_quoting());
}

#[test]
fn csv_suffix_reservation_exact_fit_truncated_and_oversized_suffix() {
    let samples = [
        "",
        "a",
        "plain text 0123456789",
        ",",
        "\"",
        "\r",
        "\n",
        "a,b",
        "a,bc",
        "a,bcdef",
        "\"a",
        "a\"b",
        "a\"bcdef",
        "a\r\nb",
        "é,€\"🦀\r\n",
        "🦀,🦀",
    ];

    for sample in samples {
        let full_enc = csv_field_len(sample);
        let full_quoted = needs_csv_quoting(sample);

        for max_enc in (0..=full_enc + 2).chain([usize::MAX]) {
            for suffix_bytes in [0, 1, 2, 3, 4, 5, 8, usize::MAX] {
                let s_res = clamp_str_csv_field_for_suffix(sample, max_enc, suffix_bytes);
                let b_res =
                    clamp_utf8_csv_field_for_suffix(sample.as_bytes(), max_enc, suffix_bytes)
                        .expect("valid UTF-8");
                assert_eq!(
                    s_res, b_res,
                    "sample={sample:?}, max_enc={max_enc}, suffix={suffix_bytes}"
                );
                assert_eq!(s_res.text().as_ptr(), sample.as_ptr());
                assert_eq!(s_res.original_len(), sample.len());
                assert_eq!(s_res.encoded_len(), csv_field_len(s_res.text()));
                assert_eq!(s_res.needs_quoting(), needs_csv_quoting(s_res.text()));

                if suffix_bytes == 0 {
                    assert_eq!(s_res, clamp_str_csv_field(sample, max_enc));
                }

                if full_enc <= max_enc {
                    assert_eq!(s_res.text(), sample);
                    assert_eq!(s_res.encoded_len(), full_enc);
                    assert_eq!(s_res.needs_quoting(), full_quoted);
                    assert!(!s_res.was_truncated());
                    assert_eq!(s_res.dropped_bytes(), 0);
                } else {
                    assert!(s_res.was_truncated());
                    let expected =
                        clamp_str_csv_field(sample, max_enc.saturating_sub(suffix_bytes));
                    assert_eq!(s_res.text(), expected.text());
                    assert_eq!(s_res.encoded_len(), expected.encoded_len());
                    assert_eq!(s_res.needs_quoting(), expected.needs_quoting());
                    assert_eq!(s_res.dropped_bytes(), sample.len() - expected.text().len());

                    if suffix_bytes <= max_enc {
                        assert!(s_res.encoded_len() + suffix_bytes <= max_enc);
                        if suffix_bytes == 3 {
                            // Composing with a plain 3-byte suffix ("...") keeps quoting
                            // state unchanged and fits cleanly within `max_enc`.
                            let composed = format!("{}...", s_res.text());
                            assert_eq!(needs_csv_quoting(&composed), s_res.needs_quoting());
                            assert_eq!(csv_field_len(&composed), s_res.encoded_len() + 3);
                            assert!(csv_field_len(&composed) <= max_enc);
                            let mut rendered = String::new();
                            write_csv_field(&mut rendered, &composed).unwrap();
                            assert_eq!(rendered.len(), s_res.encoded_len() + 3);
                            assert_eq!(reference_csv_decode(&rendered).unwrap(), composed);
                        }
                    } else {
                        assert_eq!(s_res.text(), "");
                        assert_eq!(s_res.encoded_len(), 0);
                        assert!(!s_res.needs_quoting());
                    }
                }
            }
        }
    }

    // Explicitly verify both branches of `clamp_utf8_csv_field_for_suffix`:
    // 1. Raw input fits `max_encoded_bytes`, but quoting expansion causes truncation.
    let exp_trunc = clamp_utf8_csv_field_for_suffix(b"a,b", 4, 3).unwrap();
    assert_eq!(exp_trunc.text(), "a");
    assert_eq!(exp_trunc.encoded_len(), 1);
    assert!(!exp_trunc.needs_quoting());
    assert_eq!(exp_trunc.original_len(), 3);
    assert!(exp_trunc.was_truncated());

    // 2. Raw input already exceeds `max_encoded_bytes` (`validated.was_truncated() == true`).
    let raw_trunc = clamp_utf8_csv_field_for_suffix(b"a,bcdefgh", 8, 3).unwrap();
    assert_eq!(raw_trunc.text(), "a,b");
    assert_eq!(raw_trunc.encoded_len(), 5);
    assert!(raw_trunc.needs_quoting());
    assert_eq!(raw_trunc.original_len(), 9);
    assert!(raw_trunc.was_truncated());
}

#[test]
fn csv_write_batching_error_propagation_and_zero_len_dst() {
    // Plain-run batching counts.
    let mut empty_w = CountingWriter::new();
    write_csv_field(&mut empty_w, "").unwrap();
    assert_eq!(empty_w.calls, 0);
    assert_eq!(empty_w.out, "");

    let mut plain_w = CountingWriter::new();
    write_csv_field(&mut plain_w, "café 日本語 🦀").unwrap();
    assert_eq!(plain_w.calls, 1);
    assert_eq!(plain_w.out, "café 日本語 🦀");

    // Quoted field without internal quotes: `"`, `a,b\r\nc`, `"` -> 3 calls.
    let mut comma_w = CountingWriter::new();
    write_csv_field(&mut comma_w, "a,b\r\nc").unwrap();
    assert_eq!(comma_w.calls, 3);
    assert_eq!(comma_w.out, "\"a,b\r\nc\"");

    // Quoted field with internal quote: `"`, `a`, `""`, `b`, `"` -> 5 calls.
    let mut quote_w = CountingWriter::new();
    write_csv_field(&mut quote_w, "a\"b").unwrap();
    assert_eq!(quote_w.calls, 5);
    assert_eq!(quote_w.out, "\"a\"\"b\"");

    // Leading and consecutive quotes: `"`, `""`, `""`, `"` -> 4 calls.
    let mut dbl_quote_w = CountingWriter::new();
    write_csv_field(&mut dbl_quote_w, "\"\"").unwrap();
    assert_eq!(dbl_quote_w.calls, 4);
    assert_eq!(dbl_quote_w.out, "\"\"\"\"\"\"");

    // Error propagation on every write call index.
    assert!(write_csv_field(&mut CountingWriter::failing_on(0), "").is_ok());

    for (input, total_calls) in [
        ("hello", 1),
        ("a,b", 3),
        ("\"", 3),
        ("a\"b", 5),
        ("a\"b\"c", 7),
    ] {
        for fail_idx in 0..total_calls {
            assert!(
                write_csv_field(&mut CountingWriter::failing_on(fail_idx), input).is_err(),
                "input={input:?}, fail_idx={fail_idx}"
            );
        }
        let mut ok_w = CountingWriter::failing_on(total_calls);
        write_csv_field(&mut ok_w, input).unwrap();
        assert_eq!(ok_w.calls, total_calls);
        assert_eq!(ok_w.out, reference_csv_encode(input));
    }

    // Zero-length destination slice for empty, plain, and quoted inputs.
    let empty_res = write_csv_field_into(&mut [], "");
    assert_eq!(
        check_write_const_accessors(&empty_res),
        (0, 0, 0, false, false, 0)
    );

    let plain_res = write_csv_field_into(&mut [], "hello");
    assert_eq!(
        check_write_const_accessors(&plain_res),
        (0, 0, 5, false, true, 5)
    );

    let quoted_res = write_csv_field_into(&mut [], "a,\"🦀\"");
    assert_eq!(
        check_write_const_accessors(&quoted_res),
        (0, 0, "a,\"🦀\"".len(), false, true, "a,\"🦀\"".len())
    );
}

#[test]
fn clamp_utf8_csv_field_matches_std_utf8_errors_small_and_one_mib_tail() {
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
        b"a,b\xff",
        b"\"quote\"\xed\xa0\x80",
        b"caf\xc3,",
        b"a\r\n\xf0\x9f\xa6",
        b",\"\r\n\x80tail",
    ];

    for &bad in adversarial {
        let expected = std::str::from_utf8(bad).unwrap_err();
        for cap in [0, 1, 2, 3, 4, 5, 8, bad.len(), usize::MAX] {
            let err = clamp_utf8_csv_field(bad, cap).unwrap_err();
            assert_eq!(err, expected, "bad={bad:?}, cap={cap}");
            assert_eq!(err.valid_up_to(), expected.valid_up_to());
            assert_eq!(err.error_len(), expected.error_len());

            for suffix in [0, 1, 3, 16, usize::MAX] {
                let s_err = clamp_utf8_csv_field_for_suffix(bad, cap, suffix).unwrap_err();
                assert_eq!(s_err, expected, "bad={bad:?}, cap={cap}, suffix={suffix}");
            }
        }
    }

    // 1 MiB payloads exercising prefix-first and SIMD tail validation paths.
    let one_mib_ascii: Vec<u8> = b"abc,def\"ghi\rjkl\nmno pqrs".repeat(43_691);
    assert!(one_mib_ascii.len() >= 1_048_576);
    let one_mib_utf8: Vec<u8> = "café,€\"🦀\"\r\n".as_bytes().repeat(65_536);
    assert!(one_mib_utf8.len() >= 1_048_576);

    for (label, data) in [
        ("ascii_1mib", one_mib_ascii.as_slice()),
        ("utf8_1mib", one_mib_utf8.as_slice()),
    ] {
        let as_str = std::str::from_utf8(data).unwrap();
        for cap in [0, 1, 4, 64, 4096, 65_536, usize::MAX] {
            assert_eq!(
                clamp_str_csv_field(as_str, cap),
                clamp_utf8_csv_field(data, cap).unwrap(),
                "label={label}, cap={cap}"
            );
            assert_eq!(
                clamp_str_csv_field_for_suffix(as_str, cap, 3),
                clamp_utf8_csv_field_for_suffix(data, cap, 3).unwrap(),
                "label={label} suffix, cap={cap}"
            );
        }

        let len = data.len();
        let cap = 256_usize;
        for pos in [0, 1, 32, cap - 1, cap, cap + 1, 4096, 524_288, len - 1] {
            let mut corrupted = data.to_vec();
            corrupted[pos] = 0xFF;
            let expected = std::str::from_utf8(&corrupted).unwrap_err();
            for test_cap in [0, 1, cap, 4096, usize::MAX] {
                assert_eq!(
                    clamp_utf8_csv_field(&corrupted, test_cap).unwrap_err(),
                    expected,
                    "label={label}, pos={pos}, test_cap={test_cap}"
                );
                assert_eq!(
                    clamp_utf8_csv_field_for_suffix(&corrupted, test_cap, 3).unwrap_err(),
                    expected,
                    "label={label} suffix, pos={pos}, test_cap={test_cap}"
                );
            }
        }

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
                    clamp_utf8_csv_field(&corrupted, test_cap).unwrap_err(),
                    expected
                );
                assert_eq!(
                    clamp_utf8_csv_field_for_suffix(&corrupted, test_cap, 4).unwrap_err(),
                    expected
                );
            }
        }
    }
}

#[test]
fn csv_deterministic_property_stress_matches_reference_oracle() {
    const ALPHABET: &[&str] = &[
        "a",
        "Z",
        "0",
        " ",
        "\t",
        ",",
        "\"",
        "\r",
        "\n",
        "\r\n",
        ";",
        "'",
        "\\",
        "\0",
        "\x1f",
        "\x7f",
        "é",
        "ñ",
        "€",
        "日",
        "本",
        "🦀",
        "🎉",
        "plain_run",
    ];

    let mut rng = SplitMix64::new(0x57F0_CE00_0004_C5B1);

    for _case in 0..300 {
        let len_tokens = rng.next_usize(36);
        let mut sample = String::new();
        for _ in 0..len_tokens {
            sample.push_str(ALPHABET[rng.next_usize(ALPHABET.len())]);
        }

        let ref_encoded = reference_csv_encode(&sample);
        assert_eq!(needs_csv_quoting(&sample), reference_needs_quoting(&sample));
        assert_eq!(csv_field_len(&sample), ref_encoded.len());

        let mut streamed = String::new();
        write_csv_field(&mut streamed, &sample).unwrap();
        assert_eq!(streamed, ref_encoded);
        assert_eq!(reference_csv_decode(&streamed).unwrap(), sample);

        let mut caps = vec![
            0,
            1,
            2,
            3,
            4,
            5,
            ref_encoded.len().saturating_sub(1),
            ref_encoded.len(),
            ref_encoded.len() + 1,
        ];
        for _ in 0..6 {
            caps.push(rng.next_usize(ref_encoded.len() + 8));
        }

        for cap in caps {
            assert_clamp_and_write_match_oracle(&sample, cap);

            let suffix = match rng.next_usize(6) {
                0 => 0,
                1 => 1,
                2 => 3,
                3 => cap,
                4 => cap.saturating_add(5),
                _ => rng.next_usize(12),
            };
            let s_suf = clamp_str_csv_field_for_suffix(&sample, cap, suffix);
            let b_suf = clamp_utf8_csv_field_for_suffix(sample.as_bytes(), cap, suffix).unwrap();
            assert_eq!(s_suf, b_suf);

            if ref_encoded.len() <= cap {
                assert_eq!(s_suf.text(), sample);
                assert_eq!(s_suf.encoded_len(), ref_encoded.len());
                assert_eq!(s_suf.needs_quoting(), reference_needs_quoting(&sample));
                assert!(!s_suf.was_truncated());
            } else {
                assert!(s_suf.was_truncated());
                let expected = clamp_str_csv_field(&sample, cap.saturating_sub(suffix));
                assert_eq!(s_suf.text(), expected.text());
                assert_eq!(s_suf.encoded_len(), expected.encoded_len());
                assert_eq!(s_suf.needs_quoting(), expected.needs_quoting());
                assert_eq!(s_suf.original_len(), sample.len());
                if suffix <= cap {
                    assert!(s_suf.encoded_len() + suffix <= cap);
                } else {
                    assert_eq!(s_suf.text(), "");
                    assert_eq!(s_suf.encoded_len(), 0);
                    assert!(!s_suf.needs_quoting());
                }
            }
        }
    }
}

#[test]
fn csv_result_traits_const_accessors_and_metadata_only_debug() {
    let secret = "opaque-payload,\"token\",9f3a\n🦀";
    let res = clamp_str_csv_field(secret, 22);
    // "opaque-payload," (15 B) + `""` (2 B) + `to` (2 B) + quotes (2 B) = 21 B;
    // 'k' brings total to 22 B (`"opaque-payload,""tok"`).
    assert_eq!(res.text(), "opaque-payload,\"tok");
    assert_eq!(
        check_clamp_const_accessors(&res),
        (
            22,
            true,
            secret.len(),
            true,
            secret.len() - "opaque-payload,\"tok".len()
        )
    );

    // AsRef<str>, AsRef<[u8]>, Display (Display emits unquoted raw prefix).
    let as_str: &str = res.as_ref();
    let as_bytes: &[u8] = res.as_ref();
    assert_eq!(as_str, res.text());
    assert_eq!(as_bytes, res.text().as_bytes());
    assert_eq!(format!("{res}"), res.text());

    // Clone, Copy, PartialEq, Eq, Hash on CsvClampResult.
    let copied = res;
    let cloned = clone_value(&res);
    assert_eq!(res, copied);
    assert_eq!(res, cloned);
    assert_eq!(hash_of(&res), hash_of(&copied));
    assert_eq!(hash_of(&res), hash_of(&cloned));

    let same_prefix_diff_original = clamp_str_csv_field("opaque-payload,\"tok", 22);
    assert_eq!(res.text(), same_prefix_diff_original.text());
    assert_ne!(res, same_prefix_diff_original);

    let mut set = HashSet::new();
    assert!(set.insert(res));
    assert!(!set.insert(copied));
    assert!(set.insert(same_prefix_diff_original));
    assert_eq!(set.len(), 2);

    // Metadata-only Debug on CsvClampResult: NEVER leaks borrowed text.
    for rendered in [format!("{res:?}"), format!("{res:#?}")] {
        assert!(!rendered.contains("opaque"));
        assert!(!rendered.contains("payload"));
        assert!(!rendered.contains("token"));
        assert!(!rendered.contains("tok"));
        assert!(!rendered.contains("9f3a"));
        assert!(!rendered.contains('🦀'));
        assert!(rendered.contains("CsvClampResult"));
        assert!(rendered.contains("raw_prefix_len"));
        assert!(rendered.contains("encoded_len"));
        assert!(rendered.contains("needs_quoting"));
        assert!(rendered.contains("original_len"));
        assert!(rendered.contains(".."));
    }

    // Clone, Copy, Debug, PartialEq, Eq, Hash, const accessors on CsvWriteResult.
    let mut buf = [0_u8; 22];
    let w_res = write_csv_field_into(&mut buf, secret);
    assert_eq!(&buf[..w_res.written_bytes()], b"\"opaque-payload,\"\"tok\"");
    assert_eq!(
        check_write_const_accessors(&w_res),
        (
            22,
            "opaque-payload,\"tok".len(),
            secret.len(),
            true,
            true,
            secret.len() - "opaque-payload,\"tok".len()
        )
    );
    let w_copied = w_res;
    let w_cloned = clone_value(&w_res);
    assert_eq!(w_res, w_copied);
    assert_eq!(w_res, w_cloned);
    assert_eq!(hash_of(&w_res), hash_of(&w_copied));
    assert_eq!(hash_of(&w_res), hash_of(&w_cloned));

    let mut w_buf2 = [0_u8; 22];
    let w_diff = write_csv_field_into(&mut w_buf2, "opaque-payload,\"tok");
    assert_ne!(w_res, w_diff);

    let mut w_set = HashSet::new();
    assert!(w_set.insert(w_res));
    assert!(!w_set.insert(w_copied));
    assert!(w_set.insert(w_diff));
    assert_eq!(w_set.len(), 2);

    let w_debug = format!("{w_res:?}");
    assert!(w_debug.contains("CsvWriteResult"));
    assert!(w_debug.contains("written_bytes"));
    assert!(w_debug.contains("raw_prefix_len"));
    assert!(w_debug.contains("original_len"));
    assert!(w_debug.contains("quoted"));
    assert!(!w_debug.contains("opaque"));
    assert!(!w_debug.contains("payload"));
}

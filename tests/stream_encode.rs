use core::ffi::CStr;
use core::fmt::{self, Write as _};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use strfence::cstr::{
    clamp_str_nul_sanitized_for_suffix, write_cstr_prefix, write_cstr_prefix_for_suffix,
    write_nul_sanitized,
};
use strfence::json::{
    clamp_str_json_escaped_for_suffix, write_json_escaped, write_json_escaped_into,
};
use strfence::stream_encode::{
    BoundedCStrResult, BoundedCStrWriter, BoundedJsonWriter, BoundedUrlWriter, BoundedXmlWriter,
    EncodedWriteResult,
};
use strfence::url::{
    clamp_str_percent_encoded_for_suffix, write_percent_encoded, write_percent_encoded_into,
};
use strfence::xml::{clamp_str_xml_escaped_for_suffix, write_xml_escaped, write_xml_escaped_into};

const fn inspect_encoded_result_const(
    r: &EncodedWriteResult<'_>,
) -> (usize, usize, usize, usize, bool, bool) {
    (
        r.written_bytes(),
        r.retained_raw_bytes(),
        r.original_len(),
        r.dropped_bytes(),
        r.was_truncated(),
        r.suffix_applied(),
    )
}

const fn inspect_cstr_result_const(
    r: &BoundedCStrResult<'_>,
) -> (usize, usize, usize, usize, usize, bool, bool, bool, bool) {
    (
        r.written_bytes(),
        r.bytes_with_nul().len(),
        r.retained_raw_bytes(),
        r.original_len(),
        r.dropped_bytes(),
        r.was_truncated(),
        r.nul_terminated(),
        r.had_nul(),
        r.suffix_applied(),
    )
}

const fn inspect_json_writer_const(
    w: &BoundedJsonWriter<'_, '_>,
) -> (usize, usize, usize, usize, bool) {
    (
        w.capacity(),
        w.written_bytes(),
        w.retained_raw_bytes(),
        w.original_len(),
        w.was_truncated(),
    )
}

const fn inspect_url_writer_const(
    w: &BoundedUrlWriter<'_, '_>,
) -> (usize, usize, usize, usize, bool) {
    (
        w.capacity(),
        w.written_bytes(),
        w.retained_raw_bytes(),
        w.original_len(),
        w.was_truncated(),
    )
}

const fn inspect_xml_writer_const(
    w: &BoundedXmlWriter<'_, '_>,
) -> (usize, usize, usize, usize, bool) {
    (
        w.capacity(),
        w.written_bytes(),
        w.retained_raw_bytes(),
        w.original_len(),
        w.was_truncated(),
    )
}

const fn inspect_cstr_writer_const(
    w: &BoundedCStrWriter<'_, '_>,
) -> (usize, usize, usize, usize, usize, bool, bool) {
    (
        w.capacity(),
        w.payload_capacity(),
        w.written_bytes(),
        w.retained_raw_bytes(),
        w.original_len(),
        w.was_truncated(),
        w.had_nul(),
    )
}

fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn assert_clone_eq<T: Clone + Eq + fmt::Debug>(value: &T) {
    assert_eq!(&value.clone(), value);
}

fn char_boundaries(s: &str) -> Vec<usize> {
    s.char_indices()
        .map(|(idx, _)| idx)
        .chain([s.len()])
        .collect()
}

#[test]
fn json_writer_matches_single_shot_across_all_splits_and_caps() {
    let samples = [
        "",
        "a",
        "plain ascii 123",
        "\"\\\x08\t\n\x0c\r",
        "\x00\x01\x0b\x1f/\x7f",
        "a\"b\\c\nd\x00é€🦀",
        "🦀\x00\"é€\n",
        "café\"world\\path\t\r\n",
    ];

    for sample in samples {
        let bounds = char_boundaries(sample);
        let max_cap = 32.max(sample.len() * 6 + 2).min(64);
        for cap in 0..=max_cap {
            let mut oracle_buf = vec![0xCC_u8; cap];
            let oracle = write_json_escaped_into(&mut oracle_buf, sample);
            let expected_bytes = &oracle_buf[..oracle.written_bytes()];

            let check_chunks = |chunks: &[&str]| {
                let mut buf = vec![0xAA_u8; cap];
                let mut w = BoundedJsonWriter::new(&mut buf);
                assert_eq!(w.capacity(), cap);
                for &chunk in chunks {
                    w.write_str(chunk).unwrap();
                }
                assert_eq!(w.written_bytes(), oracle.written_bytes());
                assert_eq!(w.retained_raw_bytes(), oracle.raw_prefix_len());
                assert_eq!(w.original_len(), oracle.original_len());
                assert_eq!(w.was_truncated(), oracle.was_truncated());

                let res = w.finish();
                assert_eq!(
                    res.text().as_bytes(),
                    expected_bytes,
                    "json mismatch sample={sample:?} cap={cap} chunks={chunks:?}"
                );
                assert_eq!(res.written_bytes(), oracle.written_bytes());
                assert_eq!(res.retained_raw_bytes(), oracle.raw_prefix_len());
                assert_eq!(res.original_len(), oracle.original_len());
                assert_eq!(res.was_truncated(), oracle.was_truncated());
                assert_eq!(res.dropped_bytes(), oracle.dropped_bytes());
                let written = res.written_bytes();
                for &tail in &buf[written..] {
                    assert_eq!(tail, 0xAA);
                }
            };

            // Single-shot.
            check_chunks(&[sample]);

            // Scalar-by-scalar with interleaved empty writes.
            let mut scalar_chunks = Vec::new();
            scalar_chunks.push("");
            for pair in bounds.windows(2) {
                scalar_chunks.push(&sample[pair[0]..pair[1]]);
                scalar_chunks.push("");
            }
            check_chunks(&scalar_chunks);

            // Every 2-way split on scalar boundaries.
            for &split in &bounds {
                check_chunks(&[&sample[..split], &sample[split..]]);
            }
        }
    }
}

#[test]
fn url_writer_matches_single_shot_across_all_splits_and_caps() {
    let samples = [
        "",
        "a",
        "AZaz09-._~",
        "a b/c?d=e&f=100%",
        "café",
        "a€b",
        "a🦀b",
        "\0\x1f \x7fé€🦀~",
    ];

    for sample in samples {
        let bounds = char_boundaries(sample);
        for cap in 0..=32 {
            let mut oracle_buf = vec![0xCC_u8; cap];
            let oracle = write_percent_encoded_into(&mut oracle_buf, sample);
            let expected_bytes = &oracle_buf[..oracle.written_bytes()];

            let check_chunks = |chunks: &[&str]| {
                let mut buf = vec![0xAA_u8; cap];
                let mut w = BoundedUrlWriter::new(&mut buf);
                assert_eq!(w.capacity(), cap);
                for &chunk in chunks {
                    w.write_str(chunk).unwrap();
                }
                assert_eq!(w.written_bytes(), oracle.written_bytes());
                assert_eq!(w.retained_raw_bytes(), oracle.raw_prefix_len());
                assert_eq!(w.original_len(), oracle.original_len());
                assert_eq!(w.was_truncated(), oracle.was_truncated());

                let res = w.finish();
                assert_eq!(
                    res.text().as_bytes(),
                    expected_bytes,
                    "url mismatch sample={sample:?} cap={cap} chunks={chunks:?}"
                );
                assert_eq!(res.written_bytes(), oracle.written_bytes());
                assert_eq!(res.retained_raw_bytes(), oracle.raw_prefix_len());
                assert_eq!(res.original_len(), oracle.original_len());
                assert_eq!(res.was_truncated(), oracle.was_truncated());
                assert_eq!(res.dropped_bytes(), oracle.dropped_bytes());
                let written = res.written_bytes();
                for &tail in &buf[written..] {
                    assert_eq!(tail, 0xAA);
                }
            };

            check_chunks(&[sample]);

            let mut scalar_chunks = Vec::new();
            scalar_chunks.push("");
            for pair in bounds.windows(2) {
                scalar_chunks.push(&sample[pair[0]..pair[1]]);
                scalar_chunks.push("");
            }
            check_chunks(&scalar_chunks);

            for &split in &bounds {
                check_chunks(&[&sample[..split], &sample[split..]]);
            }
        }
    }
}

#[test]
fn xml_writer_matches_single_shot_across_all_splits_and_caps() {
    let samples = [
        "",
        "a",
        "plain text 123",
        "&<>\"'",
        "<a href=\"x&'y'\">é€🦀</a>",
        "a\"b&c'd<e>f",
        "🦀\"&'<>é",
    ];

    for sample in samples {
        let bounds = char_boundaries(sample);
        for cap in 0..=32 {
            let mut oracle_buf = vec![0xCC_u8; cap];
            let oracle = write_xml_escaped_into(&mut oracle_buf, sample);
            let expected_bytes = &oracle_buf[..oracle.written_bytes()];

            let check_chunks = |chunks: &[&str]| {
                let mut buf = vec![0xAA_u8; cap];
                let mut w = BoundedXmlWriter::new(&mut buf);
                assert_eq!(w.capacity(), cap);
                for &chunk in chunks {
                    w.write_str(chunk).unwrap();
                }
                assert_eq!(w.written_bytes(), oracle.written_bytes());
                assert_eq!(w.retained_raw_bytes(), oracle.raw_prefix_len());
                assert_eq!(w.original_len(), oracle.original_len());
                assert_eq!(w.was_truncated(), oracle.was_truncated());

                let res = w.finish();
                assert_eq!(
                    res.text().as_bytes(),
                    expected_bytes,
                    "xml mismatch sample={sample:?} cap={cap} chunks={chunks:?}"
                );
                assert_eq!(res.written_bytes(), oracle.written_bytes());
                assert_eq!(res.retained_raw_bytes(), oracle.raw_prefix_len());
                assert_eq!(res.original_len(), oracle.original_len());
                assert_eq!(res.was_truncated(), oracle.was_truncated());
                assert_eq!(res.dropped_bytes(), oracle.dropped_bytes());
                let written = res.written_bytes();
                for &tail in &buf[written..] {
                    assert_eq!(tail, 0xAA);
                }
            };

            check_chunks(&[sample]);

            let mut scalar_chunks = Vec::new();
            scalar_chunks.push("");
            for pair in bounds.windows(2) {
                scalar_chunks.push(&sample[pair[0]..pair[1]]);
                scalar_chunks.push("");
            }
            check_chunks(&scalar_chunks);

            for &split in &bounds {
                check_chunks(&[&sample[..split], &sample[split..]]);
            }
        }
    }
}

#[test]
fn cstr_until_nul_writer_matches_write_cstr_prefix_across_all_splits_and_caps() {
    let samples = [
        "",
        "\0",
        "\0\0",
        "a",
        "abc",
        "a\0b",
        "abcd\0ef",
        "abcde\0f",
        "café\0tail",
        "caf\0é",
        "a🦀\0z",
        "🦀\0\0x",
        "aé€🦀",
    ];

    for sample in samples {
        let bounds = char_boundaries(sample);
        for cap in 0..=32 {
            let mut oracle_buf = vec![0xCC_u8; cap];
            let oracle = write_cstr_prefix(&mut oracle_buf, sample);

            let check_chunks = |chunks: &[&str]| {
                let mut buf = vec![0xAA_u8; cap];
                let mut w = BoundedCStrWriter::until_nul(&mut buf);
                assert_eq!(w.capacity(), cap);
                assert_eq!(w.payload_capacity(), cap.saturating_sub(1));
                for &chunk in chunks {
                    w.write_str(chunk).unwrap();
                }
                assert_eq!(w.written_bytes(), oracle.written_bytes());
                assert_eq!(w.retained_raw_bytes(), oracle.written_bytes());
                assert_eq!(w.original_len(), oracle.original_len());
                assert_eq!(w.was_truncated(), oracle.was_truncated());
                assert_eq!(w.had_nul(), oracle.truncated_at_nul());

                let res = w.finish();
                assert_eq!(
                    res.text().as_bytes(),
                    &oracle_buf[..oracle.written_bytes()],
                    "until_nul mismatch sample={sample:?} cap={cap} chunks={chunks:?}"
                );
                assert_eq!(res.written_bytes(), oracle.written_bytes());
                assert_eq!(res.retained_raw_bytes(), oracle.written_bytes());
                assert_eq!(res.original_len(), oracle.original_len());
                assert_eq!(res.was_truncated(), oracle.was_truncated());
                assert_eq!(res.dropped_bytes(), oracle.dropped_bytes());
                assert_eq!(res.nul_terminated(), oracle.nul_terminated());
                assert_eq!(res.had_nul(), oracle.truncated_at_nul());

                if cap == 0 {
                    assert!(!res.nul_terminated());
                    assert_eq!(res.bytes_with_nul(), &[]);
                } else {
                    assert!(res.nul_terminated());
                    assert_eq!(res.bytes_with_nul(), &oracle_buf[..=oracle.written_bytes()]);
                    let cstr = CStr::from_bytes_with_nul(res.bytes_with_nul())
                        .expect("valid CStr with single trailing NUL");
                    assert_eq!(cstr.to_str().unwrap(), res.text());
                    let after_nul = res.written_bytes() + 1;
                    for &tail in &buf[after_nul..] {
                        assert_eq!(tail, 0xAA);
                    }
                }
            };

            check_chunks(&[sample]);

            let mut scalar_chunks = Vec::new();
            scalar_chunks.push("");
            for pair in bounds.windows(2) {
                scalar_chunks.push(&sample[pair[0]..pair[1]]);
                scalar_chunks.push("");
            }
            check_chunks(&scalar_chunks);

            for &split in &bounds {
                check_chunks(&[&sample[..split], &sample[split..]]);
            }
        }
    }
}

#[test]
fn cstr_nul_sanitized_writer_matches_write_nul_sanitized_across_all_splits_and_caps() {
    let samples = [
        "",
        "\0",
        "\0\0",
        "\0\0\0",
        "\0a",
        "a\0b",
        "a\0\0b",
        "café\0🦀\0z",
        "a€\0é",
        "plain",
    ];

    for sample in samples {
        let bounds = char_boundaries(sample);
        for cap in 0..=32 {
            let mut oracle_buf = vec![0xCC_u8; cap];
            let oracle = write_nul_sanitized(&mut oracle_buf, sample, true);

            let check_chunks = |chunks: &[&str]| {
                let mut buf = vec![0xAA_u8; cap];
                let mut w = BoundedCStrWriter::nul_sanitized(&mut buf);
                assert_eq!(w.capacity(), cap);
                assert_eq!(w.payload_capacity(), cap.saturating_sub(1));
                for &chunk in chunks {
                    w.write_str(chunk).unwrap();
                }
                assert_eq!(w.written_bytes(), oracle.written_bytes());
                assert_eq!(w.retained_raw_bytes(), oracle.raw_prefix_len());
                assert_eq!(w.raw_prefix_len(), oracle.raw_prefix_len());
                assert_eq!(w.original_len(), oracle.original_len());
                assert_eq!(w.was_truncated(), oracle.was_truncated());
                assert_eq!(w.had_nul(), oracle.had_nul());

                let res = w.finish();
                assert_eq!(
                    res.text().as_bytes(),
                    &oracle_buf[..oracle.written_bytes()],
                    "nul_sanitized mismatch sample={sample:?} cap={cap} chunks={chunks:?}"
                );
                assert_eq!(res.written_bytes(), oracle.written_bytes());
                assert_eq!(res.retained_raw_bytes(), oracle.raw_prefix_len());
                assert_eq!(res.original_len(), oracle.original_len());
                assert_eq!(res.was_truncated(), oracle.was_truncated());
                assert_eq!(res.dropped_bytes(), oracle.dropped_bytes());
                assert_eq!(res.nul_terminated(), oracle.nul_terminated());
                assert_eq!(res.had_nul(), oracle.had_nul());

                if cap == 0 {
                    assert!(!res.nul_terminated());
                    assert_eq!(res.bytes_with_nul(), &[]);
                } else {
                    assert!(res.nul_terminated());
                    assert_eq!(res.bytes_with_nul(), &oracle_buf[..=oracle.written_bytes()]);
                    let cstr = CStr::from_bytes_with_nul(res.bytes_with_nul())
                        .expect("valid CStr with single trailing NUL");
                    assert_eq!(cstr.to_str().unwrap(), res.text());
                    let after_nul = res.written_bytes() + 1;
                    for &tail in &buf[after_nul..] {
                        assert_eq!(tail, 0xAA);
                    }
                }
            };

            check_chunks(&[sample]);

            let mut scalar_chunks = Vec::new();
            scalar_chunks.push("");
            for pair in bounds.windows(2) {
                scalar_chunks.push(&sample[pair[0]..pair[1]]);
                scalar_chunks.push("");
            }
            check_chunks(&scalar_chunks);

            for &split in &bounds {
                check_chunks(&[&sample[..split], &sample[split..]]);
            }
        }
    }
}

#[test]
fn cstr_suffix_writer_matches_write_cstr_prefix_for_suffix_across_all_splits_and_caps() {
    let samples = [
        "",
        "\0",
        "\0\0",
        "a",
        "abc",
        "a\0b",
        "abcd\0ef",
        "abcde\0f",
        "café\0tail",
        "caf\0é",
        "a🦀\0z",
        "🦀\0\0x",
        "aé€🦀",
        "abcdefghij",
        "a🦀b",
        "caf\u{e9}",
        "abcdef\0gh",
    ];

    for sample in samples {
        let bounds = char_boundaries(sample);
        for suffix in ["", ".", "..", "...", "....", ".....", "\u{2026}"] {
            for cap in 0..=32 {
                let mut oracle_buf = vec![0xCC_u8; cap];
                let oracle = write_cstr_prefix_for_suffix(&mut oracle_buf, sample, suffix);

                let check_chunks = |chunks: &[&str]| {
                    let mut buf = vec![0xAA_u8; cap];
                    let mut w = BoundedCStrWriter::until_nul_with_suffix(&mut buf, suffix);
                    assert_eq!(w.capacity(), cap);
                    assert_eq!(w.payload_capacity(), cap.saturating_sub(1));
                    for &chunk in chunks {
                        w.write_str(chunk).unwrap();
                    }
                    // Before `finish` the payload holds the retained prefix alone.
                    assert_eq!(w.written_bytes(), oracle.retained_prefix_bytes());
                    assert_eq!(w.retained_raw_bytes(), oracle.retained_prefix_bytes());
                    assert_eq!(w.raw_prefix_len(), oracle.raw_prefix_len());
                    assert_eq!(w.original_len(), oracle.original_len());
                    assert_eq!(w.was_truncated(), oracle.was_truncated());
                    assert_eq!(w.had_nul(), oracle.truncated_at_nul());

                    let res = w.finish();
                    assert_eq!(
                        res.text().as_bytes(),
                        &oracle_buf[..oracle.written_bytes()],
                        "until_nul_with_suffix mismatch sample={sample:?} cap={cap} suffix={suffix:?} chunks={chunks:?}"
                    );
                    assert_eq!(res.written_bytes(), oracle.written_bytes());
                    assert_eq!(res.retained_raw_bytes(), oracle.retained_prefix_bytes());
                    assert_eq!(res.raw_prefix_len(), oracle.raw_prefix_len());
                    assert_eq!(res.original_len(), oracle.original_len());
                    assert_eq!(res.was_truncated(), oracle.was_truncated());
                    assert_eq!(res.dropped_bytes(), oracle.dropped_bytes());
                    assert_eq!(res.nul_terminated(), oracle.nul_terminated());
                    assert_eq!(res.had_nul(), oracle.truncated_at_nul());
                    assert_eq!(res.suffix_applied(), oracle.suffix_applied());
                    if cap == 0 {
                        assert!(!res.nul_terminated());
                        assert_eq!(res.bytes_with_nul(), &[]);
                    } else {
                        assert!(res.nul_terminated());
                        assert_eq!(res.bytes_with_nul(), &oracle_buf[..=oracle.written_bytes()]);
                        let cstr = CStr::from_bytes_with_nul(res.bytes_with_nul())
                            .expect("valid CStr with single trailing NUL");
                        assert_eq!(cstr.to_str().unwrap(), res.text());
                        // Without a suffix the overflow step writes nothing past the
                        // retained prefix; with one, payload written before the reservation
                        // may remain past the `\0`, as with `BoundedWriter`.
                        if suffix.is_empty() {
                            let after_nul = res.written_bytes() + 1;
                            for &tail in &buf[after_nul..] {
                                assert_eq!(tail, 0xAA);
                            }
                        }
                    }
                };

                check_chunks(&[sample]);

                let mut scalar_chunks = Vec::new();
                scalar_chunks.push("");
                for pair in bounds.windows(2) {
                    scalar_chunks.push(&sample[pair[0]..pair[1]]);
                    scalar_chunks.push("");
                }
                check_chunks(&scalar_chunks);

                for &split in &bounds {
                    check_chunks(&[&sample[..split], &sample[split..]]);
                }

                // An empty suffix behaves exactly like the plain constructor.
                if suffix.is_empty() {
                    let mut plain_buf = vec![0xBB_u8; cap];
                    let mut plain = BoundedCStrWriter::until_nul(&mut plain_buf);
                    plain.write_str(sample).unwrap();
                    let plain_res = plain.finish();
                    let mut buf = vec![0xBB_u8; cap];
                    let mut w = BoundedCStrWriter::until_nul_with_suffix(&mut buf, "");
                    w.write_str(sample).unwrap();
                    assert_eq!(w.written_bytes(), plain_res.written_bytes());
                    let res = w.finish();
                    assert_eq!(res, plain_res);
                    assert_eq!(hash_of(&res), hash_of(&plain_res));
                    assert_eq!(buf, plain_buf);
                }
            }
        }
    }
}

#[test]
fn cstr_suffix_writers_apply_the_suffix_only_for_capacity_truncation() {
    // "ab\0cd" into dst_len 8 with "...": an interior `\0` stopped the prefix, so the
    // complete NUL-fenced string is kept and no suffix is reserved.
    let mut buf = [0xAA_u8; 8];
    let mut w = BoundedCStrWriter::until_nul_with_suffix(&mut buf, "...");
    w.write_str("ab\0cd").unwrap();
    let r = w.finish();
    assert_eq!(r.bytes_with_nul(), b"ab\0");
    assert_eq!(r.text(), "ab");
    assert!(r.had_nul() && r.was_truncated() && r.nul_terminated());
    assert!(!r.suffix_applied());
    assert_eq!(
        (
            r.written_bytes(),
            r.retained_raw_bytes(),
            r.original_len(),
            r.dropped_bytes()
        ),
        (2, 2, 5, 3)
    );

    // "abcdef\0gh" into dst_len 5 with "...": the payload cap stopped the prefix before
    // the `\0` was reached, so the suffix is applied.
    let mut buf = [0xAA_u8; 5];
    let mut w = BoundedCStrWriter::until_nul_with_suffix(&mut buf, "...");
    w.write_str("abcdef\0gh").unwrap();
    let r = w.finish();
    assert_eq!(r.bytes_with_nul(), b"a...\0");
    assert_eq!(r.text(), "a...");
    assert!(r.suffix_applied() && r.was_truncated() && r.nul_terminated());
    assert!(!r.had_nul());
    assert_eq!(
        (
            r.written_bytes(),
            r.retained_raw_bytes(),
            r.original_len(),
            r.dropped_bytes()
        ),
        (4, 1, 9, 8)
    );

    // "a🦀b" into dst_len 5 with "...": the 4-byte scalar cannot fit and is never split.
    let mut buf = [0xAA_u8; 5];
    let mut w = BoundedCStrWriter::until_nul_with_suffix(&mut buf, "...");
    w.write_str("a🦀b").unwrap();
    let r = w.finish();
    assert_eq!(r.bytes_with_nul(), b"a...\0");
    assert!(r.suffix_applied());
    assert_eq!(
        (r.retained_raw_bytes(), r.original_len(), r.dropped_bytes()),
        (1, 6, 5)
    );

    // "café" into dst_len 6: everything fits, so the output is unchanged with no suffix.
    let mut buf = [0xAA_u8; 6];
    let mut w = BoundedCStrWriter::until_nul_with_suffix(&mut buf, "...");
    w.write_str("café").unwrap();
    let r = w.finish();
    assert_eq!(r.bytes_with_nul(), b"caf\xC3\xA9\0");
    assert!(!r.suffix_applied() && !r.was_truncated());
    assert_eq!(r.dropped_bytes(), 0);

    // The 5-byte suffix cannot fit the 4-byte payload capacity: empty prefix, no suffix.
    // Bytes past the `\0` are unspecified once the reservation has backed the prefix off.
    let mut buf = [0xAA_u8; 5];
    let mut w = BoundedCStrWriter::until_nul_with_suffix(&mut buf, ".....");
    w.write_str("abcdef").unwrap();
    let r = w.finish();
    assert_eq!(r.bytes_with_nul(), b"\0");
    assert_eq!(r.text(), "");
    assert!(!r.suffix_applied() && r.was_truncated() && r.nul_terminated());
    assert_eq!(
        (r.written_bytes(), r.retained_raw_bytes(), r.dropped_bytes()),
        (0, 0, 6)
    );
    assert_eq!(buf[0], 0);
    // A 4-byte suffix fills the 4-byte payload capacity: empty prefix, suffix applied.
    let mut buf = [0xAA_u8; 5];
    let mut w = BoundedCStrWriter::until_nul_with_suffix(&mut buf, "....");
    w.write_str("abcdef").unwrap();
    let r = w.finish();
    assert_eq!(r.bytes_with_nul(), b"....\0");
    assert!(r.suffix_applied());
    assert_eq!(
        (r.written_bytes(), r.retained_raw_bytes(), r.dropped_bytes()),
        (4, 0, 6)
    );

    // Capacity 1 writes only the NUL; capacity 0 writes nothing at all.
    let mut one = [0xAA_u8; 1];
    let r = BoundedCStrWriter::until_nul_with_suffix(&mut one, "...").finish();
    assert!(r.nul_terminated() && !r.suffix_applied() && !r.was_truncated());
    assert_eq!(one, [0]);
    let mut w = BoundedCStrWriter::until_nul_with_suffix(&mut [], "...");
    w.write_str("x").unwrap();
    let r = w.finish();
    assert_eq!(r.bytes_with_nul(), b"");
    assert!(!r.nul_terminated() && !r.suffix_applied() && r.was_truncated());

    // The suffix is reserved only once output overflows: text that fit before the
    // overflow is backed off to the reserved boundary, not dropped from the start.
    let mut buf = [0xAA_u8; 8];
    let mut w = BoundedCStrWriter::until_nul_with_suffix(&mut buf, "...");
    w.write_str("abcde").unwrap();
    assert_eq!(w.written_bytes(), 5);
    assert!(!w.was_truncated());
    w.write_str("fg").unwrap();
    assert_eq!(w.written_bytes(), 7);
    assert!(!w.was_truncated());
    w.write_str("h").unwrap();
    assert!(w.was_truncated());
    assert_eq!((w.written_bytes(), w.retained_raw_bytes()), (4, 4));
    let r = w.finish();
    assert_eq!(r.bytes_with_nul(), b"abcd...\0");
    // `written_bytes` includes the suffix; the raw counts describe the "abcd" prefix.
    assert_eq!(
        (r.written_bytes(), r.retained_raw_bytes(), r.original_len()),
        (7, 4, 8)
    );
    assert_eq!(r.dropped_bytes(), 4);
}

#[test]
fn cstr_nul_sanitized_with_suffix_keeps_replacements_atomic() {
    // nul_sanitized_with_suffix never splits a U+FFFD when backing off: the second
    // replacement (3 bytes) does not fit the reserved boundary, so the prefix keeps
    // only 'a' + U+FFFD (4 of the 4 reserved bytes) before "...".
    let mut buf = [0xAA_u8; 8];
    let mut w = BoundedCStrWriter::nul_sanitized_with_suffix(&mut buf, "...");
    w.write_str("a\0\0b").unwrap();
    let r = w.finish();
    assert_eq!(r.bytes_with_nul(), b"a\xEF\xBF\xBD...\0");
    assert_eq!(r.text(), "a\u{FFFD}...");
    assert!(r.suffix_applied() && r.had_nul() && r.was_truncated() && r.nul_terminated());
    assert_eq!(
        (
            r.written_bytes(),
            r.retained_raw_bytes(),
            r.original_len(),
            r.dropped_bytes()
        ),
        (7, 2, 4, 2)
    );

    // Without overflow the sanitized suffix writer changes nothing.
    let mut buf = [0xAA_u8; 6];
    let mut w = BoundedCStrWriter::nul_sanitized_with_suffix(&mut buf, "...");
    w.write_str("a\0").unwrap();
    let r = w.finish();
    assert_eq!(r.bytes_with_nul(), b"a\xEF\xBF\xBD\0");
    assert!(r.had_nul() && !r.suffix_applied() && !r.was_truncated());
    assert_eq!(r.dropped_bytes(), 0);
}

#[test]
fn cstr_nul_sanitized_had_nul_describes_the_retained_output() {
    // "abcd" + U+FFFD fills all 7 payload bytes; 'b' overflows, and making room for
    // "..." drops the only replacement, so the result holds no replaced `\0`.
    let mut buf = [0xAA_u8; 8];
    let mut w = BoundedCStrWriter::nul_sanitized_with_suffix(&mut buf, "...");
    w.write_str("abcd\0").unwrap();
    assert!(w.had_nul());
    w.write_str("b").unwrap();
    assert!(!w.had_nul());
    let r = w.finish();
    assert_eq!(r.text(), "abcd...");
    assert!(!r.had_nul() && r.was_truncated() && r.suffix_applied());
    let plan = clamp_str_nul_sanitized_for_suffix("abcd\0b", 7, 3);
    assert_eq!((plan.text(), plan.had_nul()), ("abcd", false));

    // A suffix too long to apply still empties the prefix, replacement included.
    let mut buf = [0xAA_u8; 5];
    let mut w = BoundedCStrWriter::nul_sanitized_with_suffix(&mut buf, ".....");
    w.write_str("\0abc").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "");
    assert!(!r.had_nul() && !r.suffix_applied() && r.was_truncated());
}

#[test]
fn cstr_suffix_writers_match_the_plain_constructors_without_a_suffix() {
    // Empty-suffix constructors are byte-identical to the plain ones for both policies.
    let mut plain_buf = [0xBB_u8; 6];
    let mut plain = BoundedCStrWriter::nul_sanitized(&mut plain_buf);
    plain.write_str("a\0b").unwrap();
    let plain = plain.finish();
    let mut buf = [0xBB_u8; 6];
    let mut suffixed_writer = BoundedCStrWriter::nul_sanitized_with_suffix(&mut buf, "");
    suffixed_writer.write_str("a\0b").unwrap();
    let suffixed = suffixed_writer.finish();
    assert_eq!(suffixed, plain);
    assert_eq!(hash_of(&suffixed), hash_of(&plain));
    assert_eq!(suffixed.bytes_with_nul(), b"a\xEF\xBF\xBDb\0");
    assert!(!suffixed.suffix_applied());
    assert_eq!(buf, plain_buf);

    // `suffix_applied` is a const accessor and takes part in equality; fragmenting the
    // input does not change the result.
    let mut b1 = [0_u8; 6];
    let mut w1 = BoundedCStrWriter::until_nul_with_suffix(&mut b1, "..");
    w1.write_str("abcdef").unwrap();
    let r1 = w1.finish();
    let mut b2 = [0_u8; 6];
    let mut w2 = BoundedCStrWriter::until_nul_with_suffix(&mut b2, "..");
    w2.write_str("ab").unwrap();
    w2.write_str("cdef").unwrap();
    let r2 = w2.finish();
    assert_eq!(r1, r1.clone());
    assert_eq!(r1, r2);
    assert_eq!(hash_of(&r1), hash_of(&r2));
    assert_eq!(
        inspect_cstr_result_const(&r1),
        (5, 6, 3, 6, 3, true, true, false, true)
    );
    assert_eq!(format!("{r1}"), "abc..");
    assert_eq!(<BoundedCStrResult<'_> as AsRef<str>>::as_ref(&r1), "abc..");
    assert_eq!(b1, b2);
}

/// The planner, the encoder, and the streaming writer of one encoded format, so one check
/// covers the suffix rule of all three writers.
struct EncodedFormat {
    name: &'static str,
    /// The retained prefix length and truncation flag of the `*_for_suffix` planner.
    plan: fn(&str, usize, usize) -> (usize, bool),
    encode: fn(&str) -> String,
    write: for<'buf> fn(&'buf mut [u8], &[&str]) -> EncodedWriteResult<'buf>,
    write_with_suffix: for<'buf> fn(&'buf mut [u8], &str, &[&str]) -> EncodedWriteResult<'buf>,
}

macro_rules! encoded_format {
    ($writer:ident, $plan:path, $encode:path) => {
        EncodedFormat {
            name: stringify!($writer),
            plan: |input, cap, suffix_bytes| {
                let plan = $plan(input, cap, suffix_bytes);
                (plan.text().len(), plan.was_truncated())
            },
            encode: |input| {
                let mut out = String::new();
                $encode(&mut out, input).unwrap();
                out
            },
            write: |buf, chunks| {
                let mut w = $writer::new(buf);
                for &chunk in chunks {
                    w.write_str(chunk).unwrap();
                }
                w.finish()
            },
            write_with_suffix: |buf, suffix, chunks| {
                let cap = buf.len();
                let mut w = $writer::with_suffix(buf, suffix);
                for &chunk in chunks {
                    w.write_str(chunk).unwrap();
                }
                assert_eq!(w.capacity(), cap);
                assert_eq!(w.raw_prefix_len(), w.retained_raw_bytes());
                let before = (w.written_bytes(), w.retained_raw_bytes());
                let state = (w.original_len(), w.was_truncated());
                let res = w.finish();
                // Before `finish` the output holds the retained prefix alone.
                let suffix_bytes = if res.suffix_applied() {
                    suffix.len()
                } else {
                    0
                };
                assert_eq!(before.0 + suffix_bytes, res.written_bytes());
                assert_eq!(before.1, res.retained_raw_bytes());
                assert_eq!(state, (res.original_len(), res.was_truncated()));
                res
            },
        }
    };
}

const fn encoded_formats() -> [EncodedFormat; 3] {
    [
        encoded_format!(
            BoundedJsonWriter,
            clamp_str_json_escaped_for_suffix,
            write_json_escaped
        ),
        encoded_format!(
            BoundedUrlWriter,
            clamp_str_percent_encoded_for_suffix,
            write_percent_encoded
        ),
        encoded_format!(
            BoundedXmlWriter,
            clamp_str_xml_escaped_for_suffix,
            write_xml_escaped
        ),
    ]
}

/// Checks a `with_suffix` writer against its planner for one input, suffix and capacity,
/// written whole, scalar by scalar, and in every two-way split.
fn check_encoded_suffix(format: &EncodedFormat, sample: &str, suffix: &str, cap: usize) {
    let (retained, truncated) = (format.plan)(sample, cap, suffix.len());
    let applied = truncated && !suffix.is_empty() && suffix.len() <= cap;
    let mut expected = (format.encode)(&sample[..retained]);
    if applied {
        expected.push_str(suffix);
    }

    let check = |chunks: &[&str]| {
        let ctx = format!(
            "{} sample={sample:?} cap={cap} suffix={suffix:?} chunks={chunks:?}",
            format.name
        );
        let mut buf = vec![0xAA_u8; cap];
        let res = (format.write_with_suffix)(&mut buf, suffix, chunks);
        assert_eq!(res.text(), expected, "{ctx}");
        assert_eq!(res.written_bytes(), expected.len(), "{ctx}");
        assert!(res.written_bytes() <= cap, "{ctx}");
        assert_eq!(res.retained_raw_bytes(), retained, "{ctx}");
        assert_eq!(res.raw_prefix_len(), retained, "{ctx}");
        assert_eq!(res.original_len(), sample.len(), "{ctx}");
        assert_eq!(res.dropped_bytes(), sample.len() - retained, "{ctx}");
        assert_eq!(res.was_truncated(), truncated, "{ctx}");
        assert_eq!(res.suffix_applied(), applied, "{ctx}");

        // An empty suffix is the plain constructor, down to the untouched buffer tail.
        if suffix.is_empty() {
            let mut plain_buf = vec![0xAA_u8; cap];
            let plain = (format.write)(&mut plain_buf, chunks);
            assert_eq!(res, plain, "{ctx}");
            assert_eq!(hash_of(&res), hash_of(&plain), "{ctx}");
            assert_eq!(buf, plain_buf, "{ctx}");
            assert!(buf[expected.len()..].iter().all(|&b| b == 0xAA), "{ctx}");
        }
    };

    let bounds = char_boundaries(sample);
    check(&[sample]);
    let mut scalars = vec![""];
    for pair in bounds.windows(2) {
        scalars.push(&sample[pair[0]..pair[1]]);
        scalars.push("");
    }
    check(&scalars);
    for &split in &bounds {
        check(&[&sample[..split], &sample[split..]]);
    }
}

#[test]
fn encoded_suffix_writers_match_their_planners_for_every_small_input() {
    // Between them these scalars take every width each encoding can give a scalar, and the
    // multi-byte ones are split by neither the capacity nor the suffix reservation.
    let alphabet = ['a', '"', '&', '<', '\0', '\u{e9}', '\u{20ac}', '\u{1f980}'];
    let mut samples = vec![String::new()];
    let mut start = 0;
    for _ in 0..3 {
        let end = samples.len();
        for i in start..end {
            for ch in alphabet {
                let mut longer = samples[i].clone();
                longer.push(ch);
                samples.push(longer);
            }
        }
        start = end;
    }
    assert_eq!(samples.len(), 1 + 8 + 64 + 512);

    for format in &encoded_formats() {
        for sample in &samples {
            let full = (format.encode)(sample).len();
            for suffix in ["", ".", "...", "\u{2026}!", ".........."] {
                for cap in 0..=full + 1 {
                    check_encoded_suffix(format, sample, suffix, cap);
                }
            }
        }
    }
}

#[test]
fn encoded_suffix_writers_match_their_planners_on_longer_inputs() {
    let samples = [
        "plain ascii 123",
        "a\"b\\c\nd\0\u{e9}\u{20ac}\u{1f980}",
        "\u{1f980}<&>\"'\u{e9} tail of plain text",
        "ab\u{65e5}\u{672c}\u{8a9e}&&&&xyz",
    ];
    for format in &encoded_formats() {
        for sample in samples {
            let full = (format.encode)(sample).len();
            for suffix in ["", "...", "\u{2026}", "..........", "&hellip;"] {
                for cap in 0..=full + 2 {
                    check_encoded_suffix(format, sample, suffix, cap);
                }
            }
        }
    }
}

#[test]
fn encoded_suffix_reserves_room_only_once_output_overflows() {
    for format in &encoded_formats() {
        // Nine plain bytes fit ten, although ten minus the suffix would not hold them.
        let mut buf = [0_u8; 10];
        let res = (format.write_with_suffix)(&mut buf, "...", &["abcde", "fghi"]);
        assert_eq!(res.text(), "abcdefghi", "{}", format.name);
        assert!(!res.was_truncated() && !res.suffix_applied());

        // Exactly full is not an overflow, and neither is an empty write after it.
        let mut buf = [0_u8; 10];
        let res = (format.write_with_suffix)(&mut buf, "...", &["abcde", "fghij", ""]);
        assert_eq!(res.text(), "abcdefghij", "{}", format.name);
        assert!(!res.was_truncated() && !res.suffix_applied());

        // One more byte is: three bytes already written give way to the suffix.
        let mut buf = [0_u8; 10];
        let res = (format.write_with_suffix)(&mut buf, "...", &["abcde", "fghij", "k"]);
        assert_eq!(res.text(), "abcdefg...", "{}", format.name);
        assert_eq!(res.retained_raw_bytes(), 7);
        assert_eq!(res.dropped_bytes(), 4);
        assert!(res.was_truncated() && res.suffix_applied());

        // Later writes that would fit the freed room stay dropped.
        let mut buf = [0_u8; 10];
        let res = (format.write_with_suffix)(&mut buf, "...", &["abcdefghijk", "l", "m"]);
        assert_eq!(res.text(), "abcdefg...", "{}", format.name);
        assert_eq!(res.original_len(), 13);

        // A suffix that fills the buffer leaves no prefix; a longer one is left out too.
        let mut buf = [0_u8; 3];
        let res = (format.write_with_suffix)(&mut buf, "...", &["abcd"]);
        assert_eq!((res.text(), res.suffix_applied()), ("...", true));
        assert_eq!(res.retained_raw_bytes(), 0);
        let mut buf = [0_u8; 2];
        let res = (format.write_with_suffix)(&mut buf, "...", &["abcd"]);
        assert_eq!((res.text(), res.suffix_applied()), ("", false));
        assert_eq!((res.retained_raw_bytes(), res.dropped_bytes()), (0, 4));
        assert!(res.was_truncated());
    }
}

#[test]
fn encoded_suffix_back_off_keeps_escapes_and_scalars_whole() {
    // Capacity 8 with a 3-byte suffix leaves 5: each escape below starts before byte 5 and
    // ends after it, so the back-off drops it whole.
    let mut buf = [0_u8; 8];
    let mut w = BoundedJsonWriter::with_suffix(&mut buf, "...");
    w.write_str("abcd\"efg").unwrap();
    let res = w.finish();
    assert_eq!((res.text(), res.retained_raw_bytes()), ("abcd...", 4));

    let mut buf = [0_u8; 8];
    let mut w = BoundedUrlWriter::with_suffix(&mut buf, "...");
    w.write_str("ab\u{e9}x").unwrap();
    let res = w.finish();
    assert_eq!((res.text(), res.retained_raw_bytes()), ("ab...", 2));

    let mut buf = [0_u8; 8];
    let mut w = BoundedXmlWriter::with_suffix(&mut buf, "...");
    w.write_str("ab&xy").unwrap();
    let res = w.finish();
    assert_eq!((res.text(), res.retained_raw_bytes()), ("ab...", 2));

    // JSON and XML copy a multi-byte scalar verbatim; it is not split either.
    let mut buf = [0_u8; 8];
    let mut w = BoundedJsonWriter::with_suffix(&mut buf, "...");
    w.write_str("abcd\u{1f980}").unwrap();
    assert_eq!(w.written_bytes(), 8);
    w.write_str("x").unwrap();
    assert_eq!((w.written_bytes(), w.retained_raw_bytes()), (4, 4));
    assert_eq!(w.finish().text(), "abcd...");

    // The suffix is copied verbatim, not encoded.
    let mut buf = [0_u8; 6];
    let mut w = BoundedXmlWriter::with_suffix(&mut buf, "<&>");
    w.write_str("abcdefg").unwrap();
    assert_eq!(w.finish().text(), "abc<&>");
}

#[test]
fn encoded_results_outlive_a_non_static_suffix() {
    for format in &encoded_formats() {
        let mut buf = [0_u8; 8];
        let res = {
            let suffix = String::from("...");
            (format.write_with_suffix)(&mut buf, &suffix, &["hello world!"])
        };
        // `suffix` has already been dropped, while `res` borrows only `buf`.
        assert_eq!(res.text(), "hello...", "{}", format.name);
        assert!(res.suffix_applied());
    }
}

#[test]
fn encoded_suffix_is_part_of_the_text_but_not_of_the_counts() {
    let mut buf = [0_u8; 8];
    let mut w = BoundedJsonWriter::with_suffix(&mut buf, "...");
    w.write_str("a\"bcdefgh").unwrap();
    let res = w.finish();
    assert_eq!(inspect_encoded_result_const(&res), (8, 4, 9, 5, true, true));
    assert_eq!(format!("{res}"), "a\\\"bc...");
    assert_eq!(
        <EncodedWriteResult<'_> as AsRef<str>>::as_ref(&res),
        res.text()
    );
    assert_eq!(
        <EncodedWriteResult<'_> as AsRef<[u8]>>::as_ref(&res),
        b"a\\\"bc..."
    );
}

#[test]
fn encoded_suffix_writers_redact_the_suffix_in_debug_output() {
    let mut json_buf = [0_u8; 32];
    let mut json = BoundedJsonWriter::with_suffix(&mut json_buf, "SECRET_SUFFIX");
    let mut url_buf = [0_u8; 32];
    let mut url = BoundedUrlWriter::with_suffix(&mut url_buf, "SECRET_SUFFIX");
    let mut xml_buf = [0_u8; 32];
    let mut xml = BoundedXmlWriter::with_suffix(&mut xml_buf, "SECRET_SUFFIX");
    let payload = "opaque-payload-opaque-payload-opaque";
    for w in [&mut json as &mut dyn fmt::Write, &mut url, &mut xml] {
        w.write_str(payload).unwrap();
    }

    let writers = [format!("{json:?}"), format!("{url:#?}"), format!("{xml:?}")];
    for output in &writers {
        assert!(output.contains("suffix_len: 13"), "missing in: {output}");
    }
    for res in [json.finish(), url.finish(), xml.finish()] {
        assert!(res.text().ends_with("SECRET_SUFFIX"));
        let output = format!("{res:?} {res:#?}");
        assert!(output.contains("suffix_applied: true"));
        assert!(!output.contains("SECRET"), "leaked in: {output}");
        assert!(!output.contains("opaque"), "leaked in: {output}");
    }
    for output in &writers {
        assert!(!output.contains("SECRET"), "leaked in: {output}");
        assert!(!output.contains("opaque"), "leaked in: {output}");
    }
}

#[test]
fn all_128_ascii_bytes_match_json_url_xml_and_cstr_tables() {
    let mut all_ascii = String::new();
    for b in 0_u8..=127 {
        all_ascii.push(char::from(b));
    }

    // JSON: 128 ASCII bytes written char-by-char via write_char.
    let mut json_oracle_buf = vec![0_u8; 1024];
    let json_oracle = write_json_escaped_into(&mut json_oracle_buf, &all_ascii);
    let mut json_buf = vec![0_u8; 1024];
    let mut jw = BoundedJsonWriter::new(&mut json_buf);
    for ch in all_ascii.chars() {
        jw.write_char(ch).unwrap();
    }
    let jres = jw.finish();
    assert_eq!(
        jres.text().as_bytes(),
        &json_oracle_buf[..json_oracle.written_bytes()]
    );
    assert!(!jres.was_truncated());
    assert_eq!(jres.retained_raw_bytes(), 128);
    assert_eq!(jres.original_len(), 128);

    // URL: 128 ASCII bytes written char-by-char.
    let mut url_oracle_buf = vec![0_u8; 1024];
    let url_oracle = write_percent_encoded_into(&mut url_oracle_buf, &all_ascii);
    let mut url_buf = vec![0_u8; 1024];
    let mut uw = BoundedUrlWriter::new(&mut url_buf);
    for ch in all_ascii.chars() {
        uw.write_char(ch).unwrap();
    }
    let ures = uw.finish();
    assert_eq!(
        ures.text().as_bytes(),
        &url_oracle_buf[..url_oracle.written_bytes()]
    );
    assert!(!ures.was_truncated());
    assert_eq!(ures.retained_raw_bytes(), 128);
    assert_eq!(ures.original_len(), 128);

    // XML: 128 ASCII bytes written char-by-char.
    let mut xml_oracle_buf = vec![0_u8; 1024];
    let xml_oracle = write_xml_escaped_into(&mut xml_oracle_buf, &all_ascii);
    let mut xml_buf = vec![0_u8; 1024];
    let mut xw = BoundedXmlWriter::new(&mut xml_buf);
    for ch in all_ascii.chars() {
        xw.write_char(ch).unwrap();
    }
    let xres = xw.finish();
    assert_eq!(
        xres.text().as_bytes(),
        &xml_oracle_buf[..xml_oracle.written_bytes()]
    );
    assert!(!xres.was_truncated());
    assert_eq!(xres.retained_raw_bytes(), 128);
    assert_eq!(xres.original_len(), 128);

    // CStr nul_sanitized: 128 ASCII bytes (byte 0 replaced by U+FFFD, 1..=127 verbatim).
    let mut cstr_oracle_buf = vec![0_u8; 1024];
    let cstr_oracle = write_nul_sanitized(&mut cstr_oracle_buf, &all_ascii, true);
    let mut cstr_buf = vec![0_u8; 1024];
    let mut cw = BoundedCStrWriter::nul_sanitized(&mut cstr_buf);
    for ch in all_ascii.chars() {
        cw.write_char(ch).unwrap();
    }
    let cres = cw.finish();
    assert_eq!(
        cres.text().as_bytes(),
        &cstr_oracle_buf[..cstr_oracle.written_bytes()]
    );
    assert_eq!(
        cres.bytes_with_nul(),
        &cstr_oracle_buf[..=cstr_oracle.written_bytes()]
    );
    assert!(!cres.was_truncated());
    assert!(cres.had_nul());
    assert!(cres.nul_terminated());
}

#[test]
fn multi_call_write_and_writeln_format_args_work_across_all_writers() {
    let user = "café";
    let query_val = "a é";
    let attr = "a&'b'";

    // BoundedJsonWriter with write! and writeln!
    let mut buf = [0_u8; 64];
    let mut w = BoundedJsonWriter::new(&mut buf);
    write!(w, "user=\"{user}\" ").unwrap();
    writeln!(w, "code={:#04x} ok=\\", 0x0a).unwrap();
    let res = w.finish();
    assert_eq!(res.text(), "user=\\\"café\\\" code=0x0a ok=\\\\\\n");
    assert!(!res.was_truncated());
    assert_eq!(res.retained_raw_bytes(), res.original_len());

    // BoundedUrlWriter with write! and writeln!
    let mut buf = [0_u8; 64];
    let mut w = BoundedUrlWriter::new(&mut buf);
    write!(w, "k={query_val}").unwrap();
    w.write_fmt(format_args!("&n={}", 42)).unwrap();
    let res = w.finish();
    assert_eq!(res.text(), "k%3Da%20%C3%A9%26n%3D42");
    assert!(!res.was_truncated());

    // BoundedXmlWriter with write! and writeln!
    let mut buf = [0_u8; 64];
    let mut w = BoundedXmlWriter::new(&mut buf);
    write!(w, "<tag attr=\"{attr}\">").unwrap();
    writeln!(w, "id={}</tag>", 7).unwrap();
    let res = w.finish();
    assert_eq!(
        res.text(),
        "&lt;tag attr=&quot;a&amp;&#39;b&#39;&quot;&gt;id=7&lt;/tag&gt;\n"
    );
    assert!(!res.was_truncated());

    // BoundedCStrWriter::until_nul with write! and writeln!
    let mut buf = [0_u8; 32];
    let mut w = BoundedCStrWriter::until_nul(&mut buf);
    write!(w, "user={user} ").unwrap();
    writeln!(w, "msg=ok\0hidden").unwrap();
    let res = w.finish();
    assert_eq!(res.text(), "user=café msg=ok");
    assert_eq!(res.bytes_with_nul(), "user=café msg=ok\0".as_bytes());
    assert!(res.was_truncated());
    assert!(res.had_nul());
    assert!(res.nul_terminated());
    assert_eq!(res.dropped_bytes(), "\0hidden\n".len());

    // BoundedCStrWriter::nul_sanitized with write! and writeln!
    let mut buf = [0_u8; 32];
    let mut w = BoundedCStrWriter::nul_sanitized(&mut buf);
    write!(w, "a\0{}", 12).unwrap();
    writeln!(w, "\0é").unwrap();
    let res = w.finish();
    assert_eq!(res.text(), "a\u{FFFD}12\u{FFFD}é\n");
    assert!(res.nul_terminated());
    assert!(res.had_nul());
    assert!(!res.was_truncated());
}

#[test]
fn formatted_write_and_writeln_parity_across_caps_0_to_32() {
    fn emit_record<W: fmt::Write>(w: &mut W) -> fmt::Result {
        let user = "café&\"";
        let detail = "€\0🦀";
        write!(w, "u={user} ")?;
        writeln!(w, "d={detail} n={}", 42)
    }

    let mut raw = String::new();
    emit_record(&mut raw).unwrap();

    for cap in 0..=32 {
        // JSON
        let mut oracle_buf = vec![0_u8; cap];
        let oracle = write_json_escaped_into(&mut oracle_buf, &raw);
        let mut buf = vec![0_u8; cap];
        let mut w = BoundedJsonWriter::new(&mut buf);
        emit_record(&mut w).unwrap();
        let res = w.finish();
        assert_eq!(res.text().as_bytes(), &oracle_buf[..oracle.written_bytes()]);
        assert_eq!(res.retained_raw_bytes(), oracle.raw_prefix_len());
        assert_eq!(res.original_len(), oracle.original_len());
        assert_eq!(res.was_truncated(), oracle.was_truncated());

        // URL
        let mut oracle_buf = vec![0_u8; cap];
        let oracle = write_percent_encoded_into(&mut oracle_buf, &raw);
        let mut buf = vec![0_u8; cap];
        let mut w = BoundedUrlWriter::new(&mut buf);
        emit_record(&mut w).unwrap();
        let res = w.finish();
        assert_eq!(res.text().as_bytes(), &oracle_buf[..oracle.written_bytes()]);
        assert_eq!(res.retained_raw_bytes(), oracle.raw_prefix_len());
        assert_eq!(res.original_len(), oracle.original_len());
        assert_eq!(res.was_truncated(), oracle.was_truncated());

        // XML
        let mut oracle_buf = vec![0_u8; cap];
        let oracle = write_xml_escaped_into(&mut oracle_buf, &raw);
        let mut buf = vec![0_u8; cap];
        let mut w = BoundedXmlWriter::new(&mut buf);
        emit_record(&mut w).unwrap();
        let res = w.finish();
        assert_eq!(res.text().as_bytes(), &oracle_buf[..oracle.written_bytes()]);
        assert_eq!(res.retained_raw_bytes(), oracle.raw_prefix_len());
        assert_eq!(res.original_len(), oracle.original_len());
        assert_eq!(res.was_truncated(), oracle.was_truncated());

        // CStr until_nul
        let mut oracle_buf = vec![0_u8; cap];
        let oracle = write_cstr_prefix(&mut oracle_buf, &raw);
        let mut buf = vec![0_u8; cap];
        let mut w = BoundedCStrWriter::until_nul(&mut buf);
        emit_record(&mut w).unwrap();
        let res = w.finish();
        assert_eq!(res.text().as_bytes(), &oracle_buf[..oracle.written_bytes()]);
        assert_eq!(res.had_nul(), oracle.truncated_at_nul());
        assert_eq!(res.nul_terminated(), oracle.nul_terminated());
        assert_eq!(res.was_truncated(), oracle.was_truncated());

        // CStr nul_sanitized
        let mut oracle_buf = vec![0_u8; cap];
        let oracle = write_nul_sanitized(&mut oracle_buf, &raw, true);
        let mut buf = vec![0_u8; cap];
        let mut w = BoundedCStrWriter::nul_sanitized(&mut buf);
        emit_record(&mut w).unwrap();
        let res = w.finish();
        assert_eq!(res.text().as_bytes(), &oracle_buf[..oracle.written_bytes()]);
        assert_eq!(res.retained_raw_bytes(), oracle.raw_prefix_len());
        assert_eq!(res.had_nul(), oracle.had_nul());
        assert_eq!(res.nul_terminated(), oracle.nul_terminated());
        assert_eq!(res.was_truncated(), oracle.was_truncated());
    }
}

#[test]
fn empty_writes_at_exact_capacity_never_truncate() {
    // 1. JSON exact capacity + empty writes.
    let mut buf = [0_u8; 6];
    let mut w = BoundedJsonWriter::new(&mut buf);
    w.write_str("").unwrap();
    w.write_str("\0").unwrap(); // exact 6 bytes: \u0000
    w.write_str("").unwrap();
    w.write_str("").unwrap();
    assert!(!w.was_truncated());
    assert_eq!(w.written_bytes(), 6);
    let r = w.finish();
    assert_eq!(r.text(), "\\u0000");
    assert!(!r.was_truncated());
    assert_eq!(r.retained_raw_bytes(), 1);
    assert_eq!(r.original_len(), 1);
    assert_eq!(r.dropped_bytes(), 0);

    // 2. URL exact capacity + empty writes.
    let mut buf = [0_u8; 6];
    let mut w = BoundedUrlWriter::new(&mut buf);
    w.write_str("").unwrap();
    w.write_str("é").unwrap(); // exact 6 bytes: %C3%A9
    w.write_str("").unwrap();
    assert!(!w.was_truncated());
    let r = w.finish();
    assert_eq!(r.text(), "%C3%A9");
    assert!(!r.was_truncated());

    // 3. XML exact capacity + empty writes.
    let mut buf = [0_u8; 6];
    let mut w = BoundedXmlWriter::new(&mut buf);
    w.write_str("").unwrap();
    w.write_str("\"").unwrap(); // exact 6 bytes: &quot;
    w.write_str("").unwrap();
    assert!(!w.was_truncated());
    let r = w.finish();
    assert_eq!(r.text(), "&quot;");
    assert!(!r.was_truncated());

    // 4. CStr until_nul exact payload capacity + empty writes.
    let mut buf = [0xAA_u8; 6];
    let mut w = BoundedCStrWriter::until_nul(&mut buf);
    w.write_str("").unwrap();
    w.write_str("café").unwrap(); // exact 5 payload bytes + 1 trailing NUL
    w.write_str("").unwrap();
    assert!(!w.was_truncated());
    let r = w.finish();
    assert_eq!(r.text(), "café");
    assert_eq!(r.bytes_with_nul(), "café\0".as_bytes());
    assert!(!r.was_truncated());
    assert!(!r.had_nul());
    assert!(r.nul_terminated());

    // 5. CStr nul_sanitized exact payload capacity + empty writes.
    let mut buf = [0xAA_u8; 4];
    let mut w = BoundedCStrWriter::nul_sanitized(&mut buf);
    w.write_str("").unwrap();
    w.write_str("\0").unwrap(); // exact 3 payload bytes (U+FFFD) + 1 trailing NUL
    w.write_str("").unwrap();
    assert!(!w.was_truncated());
    let r = w.finish();
    assert_eq!(r.text(), "\u{FFFD}");
    assert_eq!(r.bytes_with_nul(), b"\xEF\xBF\xBD\0");
    assert!(!r.was_truncated());
    assert!(r.had_nul());
    assert!(r.nul_terminated());

    // 6. CStr capacity 1 (0 payload bytes) with only empty writes.
    let mut one = [0xAA_u8; 1];
    let mut w = BoundedCStrWriter::until_nul(&mut one);
    w.write_str("").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "");
    assert_eq!(r.bytes_with_nul(), b"\0");
    assert!(!r.was_truncated());
    assert!(r.nul_terminated());
    assert!(!r.had_nul());

    let mut one = [0xAA_u8; 1];
    let mut w = BoundedCStrWriter::nul_sanitized(&mut one);
    w.write_str("").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "");
    assert_eq!(r.bytes_with_nul(), b"\0");
    assert!(!r.was_truncated());
    assert!(r.nul_terminated());
    assert!(!r.had_nul());
}

#[test]
fn zero_len_buffers_handle_empty_and_non_empty_writes() {
    // Zero-length buffers with empty writes never truncate.
    let mut empty = [];
    let mut w = BoundedJsonWriter::new(&mut empty);
    w.write_str("").unwrap();
    let r = w.finish();
    assert!(!r.was_truncated());
    assert_eq!(r.text(), "");

    let mut empty = [];
    let mut w = BoundedUrlWriter::new(&mut empty);
    w.write_str("").unwrap();
    let r = w.finish();
    assert!(!r.was_truncated());
    assert_eq!(r.text(), "");

    let mut empty = [];
    let mut w = BoundedXmlWriter::new(&mut empty);
    w.write_str("").unwrap();
    let r = w.finish();
    assert!(!r.was_truncated());
    assert_eq!(r.text(), "");

    let mut empty = [];
    let mut w = BoundedCStrWriter::until_nul(&mut empty);
    w.write_str("").unwrap();
    let r = w.finish();
    assert!(!r.was_truncated());
    assert!(!r.nul_terminated());
    assert!(!r.had_nul());
    assert_eq!(r.text(), "");
    assert_eq!(r.bytes_with_nul(), &[]);

    let mut empty = [];
    let mut w = BoundedCStrWriter::nul_sanitized(&mut empty);
    w.write_str("").unwrap();
    let r = w.finish();
    assert!(!r.was_truncated());
    assert!(!r.nul_terminated());
    assert!(!r.had_nul());
    assert_eq!(r.text(), "");
    assert_eq!(r.bytes_with_nul(), &[]);

    // Zero-length buffers receiving non-empty writes truncate cleanly.
    let mut empty = [];
    let mut w = BoundedJsonWriter::new(&mut empty);
    write!(w, "a\"b").unwrap();
    let r = w.finish();
    assert!(r.was_truncated());
    assert_eq!(r.text(), "");
    assert_eq!(r.written_bytes(), 0);
    assert_eq!(r.retained_raw_bytes(), 0);
    assert_eq!(r.original_len(), 3);
    assert_eq!(r.dropped_bytes(), 3);

    let mut empty = [];
    let mut w = BoundedUrlWriter::new(&mut empty);
    write!(w, "🦀").unwrap();
    let r = w.finish();
    assert!(r.was_truncated());
    assert_eq!(r.original_len(), 4);
    assert_eq!(r.dropped_bytes(), 4);

    let mut empty = [];
    let mut w = BoundedXmlWriter::new(&mut empty);
    write!(w, "&").unwrap();
    let r = w.finish();
    assert!(r.was_truncated());
    assert_eq!(r.original_len(), 1);
    assert_eq!(r.dropped_bytes(), 1);

    let mut empty = [];
    let mut w = BoundedCStrWriter::until_nul(&mut empty);
    write!(w, "\0abc").unwrap();
    let r = w.finish();
    assert!(r.was_truncated());
    assert!(!r.nul_terminated());
    assert!(!r.had_nul());
    assert_eq!(r.bytes_with_nul(), &[]);
    assert_eq!(r.original_len(), 4);
    assert_eq!(r.dropped_bytes(), 4);

    let mut empty = [];
    let mut w = BoundedCStrWriter::nul_sanitized(&mut empty);
    write!(w, "\0abc").unwrap();
    let r = w.finish();
    assert!(r.was_truncated());
    assert!(!r.nul_terminated());
    assert!(!r.had_nul());
    assert_eq!(r.bytes_with_nul(), &[]);
    assert_eq!(r.original_len(), 4);
    assert_eq!(r.dropped_bytes(), 4);
}

#[test]
fn encoded_cliffs_never_split_escapes_or_scalars_and_block_sneak_in() {
    // JSON cliff: 5 bytes left when '\0' (6 B) arrives -> stops; later 'x' MUST NOT sneak in.
    let mut buf = [0_u8; 6];
    let mut w = BoundedJsonWriter::new(&mut buf);
    w.write_str("a").unwrap();
    w.write_str("\0").unwrap();
    w.write_str("xyz").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "a");
    assert_eq!(r.written_bytes(), 1);
    assert_eq!(r.retained_raw_bytes(), 1);
    assert_eq!(r.original_len(), 5);
    assert_eq!(r.dropped_bytes(), 4);
    assert!(r.was_truncated());

    // JSON quote cliff: 1 byte left when '"' (2 B) arrives -> stops; later 'x' blocked.
    let mut buf = [0_u8; 2];
    let mut w = BoundedJsonWriter::new(&mut buf);
    w.write_str("a\"x").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "a");
    assert!(r.was_truncated());

    // URL cliffs for 1-byte (' ' -> 3 B), 2-byte ('é' -> 6 B), 3-byte ('€' -> 9 B), 4-byte ('🦀' -> 12 B).
    for (scalar, exact_cost) in [(" ", 3), ("é", 6), ("€", 9), ("🦀", 12)] {
        // 1 + (exact_cost - 1) leaves exact_cost - 1 bytes after 'a': scalar must not fit, 'z' must not sneak in.
        let mut buf = vec![0_u8; exact_cost];
        let mut w = BoundedUrlWriter::new(&mut buf);
        w.write_str("a").unwrap();
        w.write_str(scalar).unwrap();
        w.write_str("z").unwrap();
        let r = w.finish();
        assert_eq!(r.text(), "a", "scalar={scalar:?}");
        assert_eq!(r.written_bytes(), 1);
        assert_eq!(r.retained_raw_bytes(), 1);
        assert_eq!(r.original_len(), 2 + scalar.len());
        assert!(r.was_truncated());

        // 1 + exact_cost fits 'a' + scalar exactly, then 'z' truncates cleanly.
        let mut buf = vec![0_u8; 1 + exact_cost];
        let mut w = BoundedUrlWriter::new(&mut buf);
        w.write_str("a").unwrap();
        w.write_str(scalar).unwrap();
        assert!(!w.was_truncated());
        w.write_str("z").unwrap();
        let r = w.finish();
        assert_eq!(r.written_bytes(), 1 + exact_cost);
        assert_eq!(r.retained_raw_bytes(), 1 + scalar.len());
        assert_eq!(r.original_len(), 2 + scalar.len());
        assert!(r.was_truncated());
    }

    // XML cliffs for all 5 entities.
    for (ch, entity) in [
        ("&", "&amp;"),
        ("<", "&lt;"),
        (">", "&gt;"),
        ("\"", "&quot;"),
        ("'", "&#39;"),
    ] {
        let mut buf = vec![0_u8; entity.len()];
        let mut w = BoundedXmlWriter::new(&mut buf);
        w.write_str("a").unwrap();
        w.write_str(ch).unwrap();
        w.write_str("z").unwrap();
        let r = w.finish();
        assert_eq!(r.text(), "a", "entity={entity}");
        assert_eq!(r.written_bytes(), 1);
        assert_eq!(r.retained_raw_bytes(), 1);
        assert_eq!(r.original_len(), 3);
        assert!(r.was_truncated());
    }
}

#[test]
fn cstr_nul_and_capacity_cliffs_preserve_invariants() {
    // CStr nul_sanitized cliff: 2 payload bytes left when '\0' (3 B U+FFFD) arrives -> stops,
    // had_nul remains false, and later 'z' MUST NOT sneak into the 2-byte gap.
    let mut buf = [0_u8; 4]; // payload cap = 3
    let mut w = BoundedCStrWriter::nul_sanitized(&mut buf);
    w.write_str("a").unwrap();
    w.write_str("\0").unwrap();
    w.write_str("z").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "a");
    assert_eq!(r.bytes_with_nul(), b"a\0");
    assert_eq!(r.written_bytes(), 1);
    assert_eq!(r.retained_raw_bytes(), 1);
    assert_eq!(r.original_len(), 3);
    assert_eq!(r.dropped_bytes(), 2);
    assert!(r.was_truncated());
    assert!(!r.had_nul());
    assert!(r.nul_terminated());

    // CStr until_nul: payload cap = 4; "abcd" fills payload, then "\0" triggers had_nul = true.
    let mut buf = [0_u8; 5];
    let mut w = BoundedCStrWriter::until_nul(&mut buf);
    w.write_str("abcd").unwrap();
    assert!(!w.was_truncated());
    assert!(!w.had_nul());
    w.write_str("\0tail").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "abcd");
    assert_eq!(r.bytes_with_nul(), b"abcd\0");
    assert!(r.was_truncated());
    assert!(r.had_nul());
    assert!(r.nul_terminated());
    assert_eq!(r.original_len(), 9);
    assert_eq!(r.dropped_bytes(), 5);

    // CStr until_nul: payload cap = 4; "abcd" fills payload, then "e\0" stops at 'e', so had_nul = false.
    let mut buf = [0_u8; 5];
    let mut w = BoundedCStrWriter::until_nul(&mut buf);
    w.write_str("abcd").unwrap();
    w.write_str("e").unwrap();
    w.write_str("\0").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "abcd");
    assert_eq!(r.bytes_with_nul(), b"abcd\0");
    assert!(r.was_truncated());
    assert!(!r.had_nul());
    assert!(r.nul_terminated());
    assert_eq!(r.original_len(), 6);
    assert_eq!(r.dropped_bytes(), 2);
}

#[test]
fn failing_display_propagates_error_while_leaving_writers_valid() {
    struct FailAfterPrefix;

    impl fmt::Display for FailAfterPrefix {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("caf\"&\0")?;
            Err(fmt::Error)
        }
    }

    let mut jbuf = [0_u8; 32];
    let mut jw = BoundedJsonWriter::new(&mut jbuf);
    assert!(write!(jw, "p:{FailAfterPrefix}:tail").is_err());
    let jr = jw.finish();
    assert_eq!(jr.text(), "p:caf\\\"&\\u0000");
    assert!(!jr.was_truncated());

    let mut ubuf = [0_u8; 32];
    let mut uw = BoundedUrlWriter::new(&mut ubuf);
    assert!(write!(uw, "p:{FailAfterPrefix}:tail").is_err());
    let ur = uw.finish();
    assert_eq!(ur.text(), "p%3Acaf%22%26%00");
    assert!(!ur.was_truncated());

    let mut xbuf = [0_u8; 32];
    let mut xw = BoundedXmlWriter::new(&mut xbuf);
    assert!(write!(xw, "p:{FailAfterPrefix}:tail").is_err());
    let xr = xw.finish();
    assert_eq!(xr.text(), "p:caf&quot;&amp;\0");
    assert!(!xr.was_truncated());

    let mut cbuf = [0_u8; 32];
    let mut cw = BoundedCStrWriter::nul_sanitized(&mut cbuf);
    assert!(write!(cw, "p:{FailAfterPrefix}:tail").is_err());
    let cr = cw.finish();
    assert_eq!(cr.text(), "p:caf\"&\u{FFFD}");
    assert!(cr.nul_terminated());
    assert!(cr.had_nul());
    assert!(!cr.was_truncated());
}

#[test]
fn trait_impls_const_accessors_and_equality_semantics() {
    // EncodedWriteResult traits + const accessors across writers.
    let mut buf_a = [0_u8; 8];
    let mut w_a = BoundedJsonWriter::new(&mut buf_a);
    assert_eq!(inspect_json_writer_const(&w_a), (8, 0, 0, 0, false));
    write!(w_a, "a\"b").unwrap();
    let res_a = w_a.finish();

    let mut buf_b = [0_u8; 8];
    let mut w_b = BoundedJsonWriter::new(&mut buf_b);
    w_b.write_str("a").unwrap();
    w_b.write_str("\"").unwrap();
    w_b.write_str("b").unwrap();
    let res_b = w_b.finish();

    let copied = res_a;
    assert_eq!(res_a, copied);
    assert_clone_eq(&res_a);
    assert_eq!(res_a, res_b);
    assert_eq!(hash_of(&res_a), hash_of(&res_b));

    let as_str: &str = res_a.as_ref();
    let as_bytes: &[u8] = res_a.as_ref();
    assert_eq!(as_str, "a\\\"b");
    assert_eq!(as_bytes, b"a\\\"b");
    assert_eq!(format!("{res_a}"), "a\\\"b");
    assert_eq!(
        inspect_encoded_result_const(&res_a),
        (4, 3, 3, 0, false, false)
    );

    // Truncated vs untruncated empty results are not equal.
    let mut e1 = [];
    let r_ok = BoundedUrlWriter::new(&mut e1).finish();
    let mut e2 = [];
    let mut w_cut = BoundedUrlWriter::new(&mut e2);
    assert_eq!(inspect_url_writer_const(&w_cut), (0, 0, 0, 0, false));
    w_cut.write_str("x").unwrap();
    let r_cut = w_cut.finish();
    assert_ne!(r_ok, r_cut);

    let mut xbuf = [0_u8; 4];
    let xw = BoundedXmlWriter::new(&mut xbuf);
    assert_eq!(inspect_xml_writer_const(&xw), (4, 0, 0, 0, false));
    let _ = xw.finish();

    // BoundedCStrResult traits + const accessors.
    let mut cb1 = [0_u8; 8];
    let mut cw1 = BoundedCStrWriter::nul_sanitized(&mut cb1);
    assert_eq!(
        inspect_cstr_writer_const(&cw1),
        (8, 7, 0, 0, 0, false, false)
    );
    write!(cw1, "a\0b").unwrap();
    let cr1 = cw1.finish();

    let mut cb2 = [0_u8; 8];
    let mut cw2 = BoundedCStrWriter::nul_sanitized(&mut cb2);
    cw2.write_str("a").unwrap();
    cw2.write_str("\0").unwrap();
    cw2.write_str("b").unwrap();
    let cr2 = cw2.finish();

    let c_copied = cr1;
    assert_eq!(cr1, c_copied);
    assert_clone_eq(&cr1);
    assert_eq!(cr1, cr2);
    assert_eq!(hash_of(&cr1), hash_of(&cr2));

    let c_str: &str = cr1.as_ref();
    let c_bytes: &[u8] = cr1.as_ref();
    assert_eq!(c_str, "a\u{FFFD}b");
    assert_eq!(c_bytes, "a\u{FFFD}b".as_bytes());
    assert_eq!(cr1.bytes_with_nul(), b"a\xEF\xBF\xBDb\0");
    assert_eq!(format!("{cr1}"), "a\u{FFFD}b");
    assert_eq!(
        inspect_cstr_result_const(&cr1),
        (5, 6, 3, 3, 0, false, true, true, false)
    );

    // Empty buffer vs 1-byte buffer CStr results are not equal (nul_terminated differs).
    let mut empty_cstr_buf = [];
    let empty_cstr_res = BoundedCStrWriter::until_nul(&mut empty_cstr_buf).finish();
    let mut one_cstr_buf = [0_u8; 1];
    let one_cstr_res = BoundedCStrWriter::until_nul(&mut one_cstr_buf).finish();
    assert_ne!(empty_cstr_res, one_cstr_res);
    assert!(!empty_cstr_res.nul_terminated());
    assert!(one_cstr_res.nul_terminated());
}

#[test]
fn debug_formatting_redacts_buffer_contents_on_all_writers_and_results() {
    let payload = "alpha_payload_98765\"&<\0tail_marker";

    // BoundedJsonWriter + EncodedWriteResult
    let mut jbuf = [0_u8; 18];
    let mut jw = BoundedJsonWriter::new(&mut jbuf);
    let json_writer_init = format!("{jw:?}");
    jw.write_str(payload).unwrap();
    let json_writer_after = format!("{jw:?}");
    let json_writer_pretty = format!("{jw:#?}");
    let jr = jw.finish();
    let json_res_dbg = format!("{jr:?}");
    let json_res_pretty = format!("{jr:#?}");

    // BoundedUrlWriter + EncodedWriteResult
    let mut ubuf = [0_u8; 18];
    let mut uw = BoundedUrlWriter::new(&mut ubuf);
    uw.write_str(payload).unwrap();
    let url_writer_after = format!("{uw:?}");
    let url_writer_pretty = format!("{uw:#?}");
    let ur = uw.finish();
    let url_res_dbg = format!("{ur:?}");

    // BoundedXmlWriter + EncodedWriteResult
    let mut xbuf = [0_u8; 18];
    let mut xw = BoundedXmlWriter::new(&mut xbuf);
    xw.write_str(payload).unwrap();
    let xml_writer_after = format!("{xw:?}");
    let xml_writer_pretty = format!("{xw:#?}");
    let xr = xw.finish();
    let xml_res_dbg = format!("{xr:?}");

    // BoundedCStrWriter::until_nul + BoundedCStrResult
    let mut c1buf = [0_u8; 64];
    let mut c1w = BoundedCStrWriter::until_nul(&mut c1buf);
    c1w.write_str(payload).unwrap();
    let cstr1_writer_after = format!("{c1w:?}");
    let cstr1_writer_pretty = format!("{c1w:#?}");
    let c1r = c1w.finish();
    let cstr1_res_dbg = format!("{c1r:?}");
    let cstr1_res_pretty = format!("{c1r:#?}");

    // BoundedCStrWriter::nul_sanitized + BoundedCStrResult
    let mut c2buf = [0_u8; 64];
    let mut c2w = BoundedCStrWriter::nul_sanitized(&mut c2buf);
    c2w.write_str(payload).unwrap();
    let cstr2_writer_after = format!("{c2w:?}");
    let c2r = c2w.finish();
    let cstr2_res_dbg = format!("{c2r:?}");

    // BoundedCStrWriter::until_nul_with_suffix + BoundedCStrResult (the suffix is secret too)
    let secret_suffix = "SUFFIX_SECRET_7654321";
    let mut c3buf = [0_u8; 64];
    let mut c3w = BoundedCStrWriter::until_nul_with_suffix(&mut c3buf, secret_suffix);
    c3w.write_str(payload).unwrap();
    let cstr3_writer_after = format!("{c3w:?}");
    let c3r = c3w.finish();
    let cstr3_res_dbg = format!("{c3r:?}");

    for output in [
        &json_writer_init,
        &json_writer_after,
        &json_writer_pretty,
        &json_res_dbg,
        &json_res_pretty,
        &url_writer_after,
        &url_writer_pretty,
        &url_res_dbg,
        &xml_writer_after,
        &xml_writer_pretty,
        &xml_res_dbg,
        &cstr1_writer_after,
        &cstr1_writer_pretty,
        &cstr1_res_dbg,
        &cstr1_res_pretty,
        &cstr2_writer_after,
        &cstr2_res_dbg,
        &cstr3_writer_after,
        &cstr3_res_dbg,
    ] {
        assert!(!output.contains("alpha_payload"), "leaked in: {output}");
        assert!(!output.contains("alpha"), "leaked in: {output}");
        assert!(!output.contains("98765"), "leaked in: {output}");
        assert!(!output.contains("tail_marker"), "leaked in: {output}");
        assert!(!output.contains("&amp;"), "leaked in: {output}");
        assert!(!output.contains("%22"), "leaked in: {output}");
        assert!(!output.contains("SUFFIX_SECRET"), "leaked in: {output}");
        assert!(output.contains(".."), "missing non-exhaustive in: {output}");
    }

    assert!(json_writer_after.contains("BoundedJsonWriter"));
    assert!(json_writer_after.contains("capacity: 18"));
    assert!(json_writer_after.contains("was_truncated: true"));

    assert!(json_res_dbg.contains("EncodedWriteResult"));
    assert!(json_res_dbg.contains("written_bytes:"));
    assert!(json_res_dbg.contains("retained_raw_bytes:"));
    assert!(json_res_dbg.contains("original_len:"));
    assert!(json_res_dbg.contains("was_truncated: true"));

    assert!(url_writer_after.contains("BoundedUrlWriter"));
    assert!(xml_writer_after.contains("BoundedXmlWriter"));

    assert!(cstr1_writer_after.contains("BoundedCStrWriter"));
    assert!(cstr1_writer_after.contains("UntilNul"));
    assert!(cstr1_writer_after.contains("had_nul: true"));
    assert!(cstr1_res_dbg.contains("BoundedCStrResult"));
    assert!(cstr1_res_dbg.contains("nul_terminated: true"));
    assert!(cstr1_res_dbg.contains("had_nul: true"));

    assert!(cstr2_writer_after.contains("NulSanitized"));
    assert!(cstr2_res_dbg.contains("BoundedCStrResult"));
    assert!(cstr2_res_dbg.contains("was_truncated: false"));
    assert!(cstr2_res_dbg.contains("had_nul: true"));

    assert!(cstr3_writer_after.contains("BoundedCStrWriter"));
    assert!(cstr3_writer_after.contains("suffix_len: 21"));
    assert!(cstr3_res_dbg.contains("suffix_applied: false"));
}

#[test]
fn debug_prints_each_counter_under_its_own_name() {
    // One raw byte is written as several, so the written and the raw count differ.
    let (mut b1, mut b2, mut b3, mut b4) = ([0_u8; 8], [0_u8; 8], [0_u8; 8], [0_u8; 8]);
    let mut json = BoundedJsonWriter::new(&mut b1);
    let mut url = BoundedUrlWriter::new(&mut b2);
    let mut xml = BoundedXmlWriter::new(&mut b3);
    let mut cstr = BoundedCStrWriter::nul_sanitized(&mut b4);
    json.write_str("a\"b").unwrap();
    url.write_str("a b").unwrap();
    xml.write_str("a<b").unwrap();
    cstr.write_str("a\0b").unwrap();
    for (debug, fields) in [
        (
            format!("{json:?}"),
            " capacity: 8, written_bytes: 4, retained_raw_bytes: 3,",
        ),
        (
            format!("{url:?}"),
            " capacity: 8, written_bytes: 5, retained_raw_bytes: 3,",
        ),
        (
            format!("{xml:?}"),
            " capacity: 8, written_bytes: 6, retained_raw_bytes: 3,",
        ),
        (
            format!("{cstr:?}"),
            " capacity: 8, payload_capacity: 7, written_bytes: 5, retained_raw_bytes: 3,",
        ),
    ] {
        assert!(debug.contains(fields), "`{fields}` missing in: {debug}");
    }
    // Truncated without a suffix, so the two flags differ.
    json.write_str("cdefg").unwrap();
    let result = format!("{:?}", json.finish());
    let flags = "was_truncated: true, suffix_applied: false";
    assert!(result.contains(flags), "`{flags}` missing in: {result}");
}

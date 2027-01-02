use core::fmt::{self, Write as _};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use strfence::clamp_str_for_suffix;
use strfence::writer::{BoundedWriteResult, BoundedWriter};

const fn inspect_result_const(
    r: &BoundedWriteResult<'_>,
) -> (usize, usize, usize, usize, bool, bool) {
    (
        r.written_bytes(),
        r.retained_prefix_bytes(),
        r.original_len(),
        r.dropped_bytes(),
        r.was_truncated(),
        r.suffix_applied(),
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

#[test]
fn basic_new_formatting_and_scalar_boundary_truncation() {
    // Fits completely without truncation.
    let mut buf = [0xAA_u8; 16];
    let mut writer = BoundedWriter::new(&mut buf);
    assert_eq!(writer.capacity(), 16);
    assert_eq!(writer.original_len(), 0);
    assert!(!writer.was_truncated());

    let msg = "café";
    write!(writer, "id={} msg={msg}", 42).unwrap();
    assert_eq!(writer.original_len(), 15);
    assert!(!writer.was_truncated());

    let res = writer.finish();
    assert_eq!(res.text(), "id=42 msg=café");
    assert_eq!(res.written_bytes(), 15);
    assert_eq!(res.retained_prefix_bytes(), 15);
    assert_eq!(res.original_len(), 15);
    assert_eq!(res.dropped_bytes(), 0);
    assert!(!res.was_truncated());
    assert!(!res.suffix_applied());

    // Multi-byte scalar split across write! boundary is dropped cleanly.
    let mut buf = [0_u8; 4];
    let mut writer = BoundedWriter::new(&mut buf);
    write!(writer, "caf").unwrap();
    assert_eq!(writer.original_len(), 3);
    assert!(!writer.was_truncated());
    write!(writer, "é!").unwrap();
    assert_eq!(writer.original_len(), 6);
    assert!(writer.was_truncated());

    let res = writer.finish();
    assert_eq!(res.text(), "caf");
    assert_eq!(res.written_bytes(), 3);
    assert_eq!(res.retained_prefix_bytes(), 3);
    assert_eq!(res.original_len(), 6);
    assert_eq!(res.dropped_bytes(), 3);
    assert!(res.was_truncated());
    assert!(!res.suffix_applied());
}

#[test]
fn writeln_format_args_and_write_char_work_across_calls() {
    let mut buf = [0_u8; 24];
    let mut writer = BoundedWriter::new(&mut buf);
    writeln!(writer, "line {}", 1).unwrap();
    writer.write_char('é').unwrap();
    writer
        .write_fmt(format_args!(" {:04x} {}", 0x00ab, '🦀'))
        .unwrap();

    let expected = "line 1\né 00ab 🦀";
    let res = writer.finish();
    assert_eq!(res.text(), expected);
    assert_eq!(res.written_bytes(), expected.len());
    assert_eq!(res.original_len(), expected.len());
    assert!(!res.was_truncated());
    assert!(!res.suffix_applied());

    // Truncated writeln! still records exact original byte length including '\n'.
    let mut small = [0_u8; 8];
    let mut writer = BoundedWriter::with_suffix(&mut small, "...");
    writeln!(writer, "hello").unwrap();
    writeln!(writer, "world").unwrap();
    let res = writer.finish();
    assert_eq!(res.text(), "hello...");
    assert_eq!(res.written_bytes(), 8);
    assert_eq!(res.retained_prefix_bytes(), 5);
    assert_eq!(res.original_len(), 12);
    assert_eq!(res.dropped_bytes(), 7);
    assert!(res.was_truncated());
    assert!(res.suffix_applied());
}

#[test]
fn suffix_backoff_scenarios_match_exact_contract() {
    // 1. Cap 7, suffix "...": "café" (5 B <= 7) fits verbatim, no suffix.
    let mut buf = [0_u8; 7];
    let mut w = BoundedWriter::with_suffix(&mut buf, "...");
    write!(w, "café").unwrap();
    assert!(!w.was_truncated());
    assert_eq!(w.original_len(), 5);
    let r = w.finish();
    assert_eq!(r.text(), "café");
    assert_eq!(r.written_bytes(), 5);
    assert_eq!(r.retained_prefix_bytes(), 5);
    assert_eq!(r.original_len(), 5);
    assert_eq!(r.dropped_bytes(), 0);
    assert!(!r.was_truncated());
    assert!(!r.suffix_applied());

    // 2. Cap 7, suffix "...": "café" then " world" -> back off to "caf" + "..." = "caf...".
    let mut buf = [0_u8; 7];
    let mut w = BoundedWriter::with_suffix(&mut buf, "...");
    write!(w, "café").unwrap();
    assert!(!w.was_truncated());
    write!(w, " world").unwrap();
    assert!(w.was_truncated());
    assert_eq!(w.original_len(), 11);
    let r = w.finish();
    assert_eq!(r.text(), "caf...");
    assert_eq!(r.written_bytes(), 6);
    assert_eq!(r.retained_prefix_bytes(), 3);
    assert_eq!(r.original_len(), 11);
    assert_eq!(r.dropped_bytes(), 8);
    assert!(r.was_truncated());
    assert!(r.suffix_applied());

    // 3. Cap 7, suffix "...": "a" + "é" + "🦀" = 7 B exact fit, no truncation, no suffix.
    let mut buf = [0_u8; 7];
    let mut w = BoundedWriter::with_suffix(&mut buf, "...");
    w.write_str("a").unwrap();
    w.write_str("é").unwrap();
    w.write_str("🦀").unwrap();
    w.write_str("").unwrap();
    assert!(!w.was_truncated());
    assert_eq!(w.original_len(), 7);
    let r = w.finish();
    assert_eq!(r.text(), "aé🦀");
    assert_eq!(r.written_bytes(), 7);
    assert_eq!(r.retained_prefix_bytes(), 7);
    assert_eq!(r.original_len(), 7);
    assert_eq!(r.dropped_bytes(), 0);
    assert!(!r.was_truncated());
    assert!(!r.suffix_applied());

    // 4. Cap 7, suffix "...": "a" + "é" + "🦀" + "!" (8 B > 7) -> back off to "aé" + "...".
    let mut buf = [0_u8; 7];
    let mut w = BoundedWriter::with_suffix(&mut buf, "...");
    w.write_str("a").unwrap();
    w.write_str("é").unwrap();
    w.write_str("🦀").unwrap();
    w.write_str("!").unwrap();
    assert!(w.was_truncated());
    assert_eq!(w.original_len(), 8);
    let r = w.finish();
    assert_eq!(r.text(), "aé...");
    assert_eq!(r.written_bytes(), 6);
    assert_eq!(r.retained_prefix_bytes(), 3);
    assert_eq!(r.original_len(), 8);
    assert_eq!(r.dropped_bytes(), 5);
    assert!(r.was_truncated());
    assert!(r.suffix_applied());

    // 5. Cap 7, suffix "...": single write_str("café world") from empty buffer.
    let mut buf = [0_u8; 7];
    let mut w = BoundedWriter::with_suffix(&mut buf, "...");
    w.write_str("café world").unwrap();
    w.write_str(" ignored tail").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "caf...");
    assert_eq!(r.written_bytes(), 6);
    assert_eq!(r.retained_prefix_bytes(), 3);
    assert_eq!(r.original_len(), 24);
    assert_eq!(r.dropped_bytes(), 21);
    assert!(r.was_truncated());
    assert!(r.suffix_applied());
}

#[test]
fn suffix_partial_fill_gap_and_zero_prefix_edge_cases() {
    // Cap 9, suffix "...": filled (2 B) < prefix_cap (6 B), overflowing write fills up to
    // scalar boundary in prefix_cap ("ab" + "caf" = 5 B, then "...").
    let mut buf = [0_u8; 9];
    let mut w = BoundedWriter::with_suffix(&mut buf, "...");
    w.write_str("ab").unwrap();
    w.write_str("café world!").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "abcaf...");
    assert_eq!(r.written_bytes(), 8);
    assert_eq!(r.retained_prefix_bytes(), 5);
    assert_eq!(r.original_len(), 14);
    assert_eq!(r.dropped_bytes(), 9);
    assert!(r.was_truncated());
    assert!(r.suffix_applied());

    // 7. Subsequent small ASCII writes MUST NOT sneak into unused prefix gap after a dropped scalar.
    let mut buf = [0_u8; 7];
    let mut w = BoundedWriter::with_suffix(&mut buf, "...");
    w.write_str("a").unwrap();
    w.write_str("🦀🦀").unwrap();
    w.write_str("b").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "a...");
    assert_eq!(r.written_bytes(), 4);
    assert_eq!(r.retained_prefix_bytes(), 1);
    assert_eq!(r.original_len(), 10);
    assert_eq!(r.dropped_bytes(), 9);
    assert!(r.was_truncated());
    assert!(r.suffix_applied());

    // 8. Backoff reducing retained prefix all the way to 0 bytes still applies fitting suffix.
    let mut buf = [0_u8; 5];
    let mut w = BoundedWriter::with_suffix(&mut buf, "...");
    w.write_str("🦀").unwrap();
    assert!(!w.was_truncated());
    w.write_str("ab").unwrap();
    assert!(w.was_truncated());
    let r = w.finish();
    assert_eq!(r.text(), "...");
    assert_eq!(r.written_bytes(), 3);
    assert_eq!(r.retained_prefix_bytes(), 0);
    assert_eq!(r.original_len(), 6);
    assert_eq!(r.dropped_bytes(), 6);
    assert!(r.was_truncated());
    assert!(r.suffix_applied());
}

#[test]
fn empty_write_at_exact_capacity_never_triggers_truncation() {
    for suffix in ["", "...", "…"] {
        let mut buf = [0_u8; 5];
        let mut w = BoundedWriter::with_suffix(&mut buf, suffix);
        w.write_str("").unwrap();
        w.write_str("café").unwrap();
        w.write_str("").unwrap();
        w.write_str("").unwrap();
        assert!(!w.was_truncated());
        assert_eq!(w.original_len(), 5);

        let r = w.finish();
        assert_eq!(r.text(), "café");
        assert_eq!(r.written_bytes(), 5);
        assert_eq!(r.retained_prefix_bytes(), 5);
        assert_eq!(r.original_len(), 5);
        assert_eq!(r.dropped_bytes(), 0);
        assert!(!r.was_truncated());
        assert!(!r.suffix_applied());
    }

    // Zero-length buffer with empty writes is also not truncated.
    let mut empty = [];
    let mut w = BoundedWriter::with_suffix(&mut empty, "...");
    w.write_str("").unwrap();
    w.write_str("").unwrap();
    assert!(!w.was_truncated());
    let r = w.finish();
    assert_eq!(r.text(), "");
    assert_eq!(r.written_bytes(), 0);
    assert_eq!(r.retained_prefix_bytes(), 0);
    assert_eq!(r.original_len(), 0);
    assert_eq!(r.dropped_bytes(), 0);
    assert!(!r.was_truncated());
    assert!(!r.suffix_applied());
}

#[test]
fn zero_buffer_oversized_suffix_exact_suffix_and_empty_suffix() {
    // Zero-length buffer receiving non-empty data.
    for suffix in ["", "..."] {
        let mut buf = [];
        let mut w = BoundedWriter::with_suffix(&mut buf, suffix);
        assert_eq!(w.capacity(), 0);
        write!(w, "abc").unwrap();
        assert!(w.was_truncated());
        assert_eq!(w.original_len(), 3);
        let r = w.finish();
        assert_eq!(r.text(), "");
        assert_eq!(r.written_bytes(), 0);
        assert_eq!(r.retained_prefix_bytes(), 0);
        assert_eq!(r.original_len(), 3);
        assert_eq!(r.dropped_bytes(), 3);
        assert!(r.was_truncated());
        assert!(!r.suffix_applied());
    }

    // suffix.len() > buf.len(): fits -> verbatim, no suffix.
    let mut buf = [0_u8; 2];
    let mut w = BoundedWriter::with_suffix(&mut buf, "...");
    w.write_str("hi").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "hi");
    assert_eq!(r.written_bytes(), 2);
    assert_eq!(r.retained_prefix_bytes(), 2);
    assert_eq!(r.original_len(), 2);
    assert_eq!(r.dropped_bytes(), 0);
    assert!(!r.was_truncated());
    assert!(!r.suffix_applied());

    // suffix.len() > buf.len(): overflows -> empty prefix, no suffix, no panic/overflow.
    let mut buf = [0_u8; 2];
    let mut w = BoundedWriter::with_suffix(&mut buf, "...");
    w.write_str("hi").unwrap();
    w.write_str("!").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "");
    assert_eq!(r.written_bytes(), 0);
    assert_eq!(r.retained_prefix_bytes(), 0);
    assert_eq!(r.original_len(), 3);
    assert_eq!(r.dropped_bytes(), 3);
    assert!(r.was_truncated());
    assert!(!r.suffix_applied());

    // suffix.len() == buf.len(): exact fit retains input without suffix.
    let mut buf = [0_u8; 3];
    let mut w = BoundedWriter::with_suffix(&mut buf, "...");
    w.write_str("abc").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "abc");
    assert!(!r.was_truncated());
    assert!(!r.suffix_applied());

    // suffix.len() == buf.len(): 1-byte overflow writes only suffix.
    let mut buf = [0_u8; 3];
    let mut w = BoundedWriter::with_suffix(&mut buf, "...");
    w.write_str("abc").unwrap();
    w.write_str("d").unwrap();
    let r = w.finish();
    assert_eq!(r.text(), "...");
    assert_eq!(r.written_bytes(), 3);
    assert_eq!(r.retained_prefix_bytes(), 0);
    assert_eq!(r.original_len(), 4);
    assert_eq!(r.dropped_bytes(), 4);
    assert!(r.was_truncated());
    assert!(r.suffix_applied());

    // Empty suffix behaves identically to BoundedWriter::new.
    let mut buf_a = [0_u8; 4];
    let mut w_a = BoundedWriter::new(&mut buf_a);
    w_a.write_str("café world").unwrap();
    let res_a = w_a.finish();

    let mut buf_b = [0_u8; 4];
    let mut w_b = BoundedWriter::with_suffix(&mut buf_b, "");
    w_b.write_str("café world").unwrap();
    let res_b = w_b.finish();

    assert_eq!(res_a, res_b);
    assert!(!res_b.suffix_applied());
    assert!(res_b.was_truncated());
    assert_eq!(res_b.text(), "caf");
}

#[test]
fn exhaustive_equivalence_with_clamp_str_for_suffix_across_chunk_splits() {
    let samples = [
        "",
        "a",
        "hello",
        "café",
        "café world",
        "aé€🦀z",
        "🦀🦀🦀",
        "e\u{0301}👨‍👩‍👧‍👦",
        "\0\x1b\u{202e}é",
    ];
    let suffixes = ["", ".", "...", "…", " [cut]", "🦀"];

    for sample in samples {
        let char_boundaries: Vec<usize> = sample
            .char_indices()
            .map(|(idx, _)| idx)
            .chain([sample.len()])
            .collect();

        for cap in 0..=sample.len() + 2 {
            for suffix in suffixes {
                let oracle = clamp_str_for_suffix(sample, cap, suffix.len());
                let expect_suffix =
                    oracle.was_truncated() && !suffix.is_empty() && suffix.len() <= cap;
                let expected_text = if expect_suffix {
                    format!("{}{suffix}", oracle.text())
                } else {
                    oracle.text().to_owned()
                };

                let check_chunks = |chunks: &[&str]| {
                    let mut buf = vec![0xEE_u8; cap];
                    let mut writer = BoundedWriter::with_suffix(&mut buf, suffix);
                    for &chunk in chunks {
                        writer.write_str(chunk).unwrap();
                    }
                    // Before `finish` the writer holds the retained prefix alone.
                    assert_eq!(writer.raw_prefix_len(), oracle.text().len());
                    let res = writer.finish();

                    assert_eq!(
                        res.text(),
                        expected_text,
                        "sample={sample:?}, cap={cap}, suffix={suffix:?}, chunks={chunks:?}"
                    );
                    assert_eq!(res.written_bytes(), expected_text.len());
                    assert!(res.written_bytes() <= cap);
                    assert_eq!(res.retained_prefix_bytes(), oracle.text().len());
                    assert_eq!(res.raw_prefix_len(), oracle.text().len());
                    assert_eq!(res.original_len(), sample.len());
                    assert_eq!(res.was_truncated(), oracle.was_truncated());
                    assert_eq!(res.dropped_bytes(), oracle.dropped_bytes());
                    assert_eq!(res.suffix_applied(), expect_suffix);
                    assert_eq!(
                        res.written_bytes() > res.retained_prefix_bytes(),
                        res.suffix_applied()
                    );
                };

                // 1. Single-shot write.
                check_chunks(&[sample]);

                // 2. Scalar-by-scalar with interleaved empty writes.
                let mut scalar_chunks: Vec<&str> = Vec::new();
                scalar_chunks.push("");
                for pair in char_boundaries.windows(2) {
                    scalar_chunks.push(&sample[pair[0]..pair[1]]);
                    scalar_chunks.push("");
                }
                check_chunks(&scalar_chunks);

                // 3. Every 2-way split on a scalar boundary.
                for &split in &char_boundaries {
                    check_chunks(&[&sample[..split], &sample[split..]]);
                }
            }
        }
    }
}

#[test]
fn result_lifetime_is_decoupled_from_non_static_suffix() {
    let mut buf = [0_u8; 8];
    let result = {
        let dynamic_suffix = String::from("...");
        let mut writer = BoundedWriter::with_suffix(&mut buf, &dynamic_suffix);
        write!(writer, "hello world!").unwrap();
        writer.finish()
    };
    // `dynamic_suffix` has already been dropped, while `result` borrows only `buf`.
    assert_eq!(result.text(), "hello...");
    assert_eq!(result.original_len(), 12);
    assert!(result.suffix_applied());
}

#[test]
fn failing_display_propagates_error_while_keeping_writer_valid() {
    struct FailAfterPrefix;

    impl fmt::Display for FailAfterPrefix {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("caf")?;
            Err(fmt::Error)
        }
    }

    let mut buf = [0_u8; 16];
    let mut writer = BoundedWriter::new(&mut buf);
    assert!(write!(writer, "ok:{FailAfterPrefix}:tail").is_err());

    let res = writer.finish();
    assert_eq!(res.text(), "ok:caf");
    assert_eq!(res.written_bytes(), 6);
    assert_eq!(res.original_len(), 6);
    assert!(!res.was_truncated());
}

#[test]
fn composes_with_generic_fmt_write_helpers() {
    fn write_record<W: fmt::Write>(w: &mut W, key: &str, value: &str) -> fmt::Result {
        write!(w, "{key}=\"")?;
        strfence::json::write_json_escaped(w, value)?;
        w.write_char('"')
    }

    let mut buf = [0_u8; 16];
    let mut writer = BoundedWriter::with_suffix(&mut buf, "...");
    write_record(&mut writer, "msg", "café\nline2").unwrap();
    let res = writer.finish();
    assert_eq!(res.text(), "msg=\"café\\nl...");
    assert_eq!(res.written_bytes(), 16);
    assert_eq!(res.retained_prefix_bytes(), 13);
    assert_eq!(res.original_len(), 18);
    assert_eq!(res.dropped_bytes(), 5);
    assert!(res.was_truncated());
    assert!(res.suffix_applied());
}

#[test]
fn trait_impls_const_accessors_and_equality_semantics() {
    let mut buf_a = [0_u8; 7];
    let mut w_a = BoundedWriter::with_suffix(&mut buf_a, "...");
    write!(w_a, "café world").unwrap();
    let res_a = w_a.finish();

    let mut buf_b = [0_u8; 7];
    let mut w_b = BoundedWriter::with_suffix(&mut buf_b, "...");
    write!(w_b, "café").unwrap();
    write!(w_b, " world").unwrap();
    let res_b = w_b.finish();

    // Clone, Copy, PartialEq, Eq, Hash.
    let copied = res_a;
    assert_eq!(res_a, copied);
    assert_clone_eq(&res_a);
    assert_eq!(res_a, res_b);
    assert_eq!(hash_of(&res_a), hash_of(&res_b));

    // AsRef<str>, AsRef<[u8]>, Display.
    let as_str: &str = res_a.as_ref();
    let as_bytes: &[u8] = res_a.as_ref();
    assert_eq!(as_str, "caf...");
    assert_eq!(as_bytes, b"caf...");
    assert_eq!(format!("{res_a}"), "caf...");

    // Const accessors.
    assert_eq!(inspect_result_const(&res_a), (6, 3, 11, 8, true, true));

    // Empty untruncated vs empty truncated are not equal.
    let mut empty_a = [];
    let r_empty_ok = BoundedWriter::new(&mut empty_a).finish();

    let mut empty_b = [];
    let mut w_empty_cut = BoundedWriter::new(&mut empty_b);
    w_empty_cut.write_str("x").unwrap();
    let r_empty_cut = w_empty_cut.finish();

    assert_ne!(r_empty_ok, r_empty_cut);
}

#[test]
fn debug_formatting_redacts_buffer_contents_and_suffix_text() {
    let payload = "payload_alpha_text_0123456789";
    let suffix = "marker_tail_xyz";

    let mut buf = [0_u8; 20];
    let mut writer = BoundedWriter::with_suffix(&mut buf, suffix);
    let debug_initial = format!("{writer:?}");
    let debug_initial_pretty = format!("{writer:#?}");

    writer.write_str(payload).unwrap();
    let debug_after_write = format!("{writer:?}");
    let debug_after_write_pretty = format!("{writer:#?}");

    let result = writer.finish();
    let debug_result = format!("{result:?}");
    let debug_result_pretty = format!("{result:#?}");

    assert_eq!(result.text(), "paylomarker_tail_xyz");
    assert!(result.suffix_applied());

    // Also verify untruncated writer and result redact stored text and unused suffix.
    let mut fit_buf = [0_u8; 64];
    let mut fit_writer = BoundedWriter::with_suffix(&mut fit_buf, suffix);
    fit_writer.write_str("payload_alpha_short").unwrap();
    let debug_fit_writer = format!("{fit_writer:?}");
    let fit_result = fit_writer.finish();
    let debug_fit_result = format!("{fit_result:?}");
    assert_eq!(fit_result.text(), "payload_alpha_short");

    for output in [
        &debug_initial,
        &debug_initial_pretty,
        &debug_after_write,
        &debug_after_write_pretty,
        &debug_result,
        &debug_result_pretty,
        &debug_fit_writer,
        &debug_fit_result,
    ] {
        assert!(!output.contains("payload_alpha"));
        assert!(!output.contains("paylo"));
        assert!(!output.contains("marker_tail"));
        assert!(!output.contains("xyz"));
        assert!(output.contains(".."));
    }

    assert!(debug_after_write.contains("BoundedWriter"));
    assert!(debug_after_write.contains("capacity: 20"));
    assert!(debug_after_write.contains("suffix_len: 15"));
    assert!(debug_after_write.contains("was_truncated: true"));

    assert!(debug_result.contains("BoundedWriteResult"));
    assert!(debug_result.contains("written_bytes: 20"));
    assert!(debug_result.contains("retained_prefix_bytes: 5"));
    assert!(debug_result.contains("original_len: 29"));
    assert!(debug_result.contains("was_truncated: true"));
    assert!(debug_result.contains("suffix_applied: true"));
}

//! Deterministic cross-module property and adversarial invariant test suite.
//!
//! Zero third-party dependencies: uses a self-contained `SplitMix64` PRNG and
//! fixed domain-separated seeds so every run is 100% reproducible, fast in both
//! debug and release builds, and compatible with both `--no-default-features`
//! and `--all-features` on Rust 1.85+ and stable.
//!
//! # Layout (designed for easy extension when new modules are added)
//!
//! 1. Deterministic PRNG & adversarial UTF-8 / invalid-byte / schedule generators.
//! 2. Shared invariant helpers (`assert_borrowed_prefix`, `assert_utf8_error_parity`,
//!    `assert_debug_redacts_secret`, reference encoders).
//! 3. Clamping tightness, monotonicity, suffix, and writer parity across all modules.
//! 4. Exact `core::str::from_utf8` error parity across every `*_utf8*` entrypoint.
//! 5. Lossless chunking & streaming equivalence (plus `#[cfg(feature = "std")]` adapters).
//! 6. `BoundedWriter` arbitrary-fragmentation equivalence.
//! 7. Universal metadata-only `Debug` privacy invariant across every public Debug type.

use std::fmt::{self, Write as _};
use std::str::Utf8Error;

use strfence::cstr::{
    NulSanitizedWriteResult, UntilNulPlan, clamp_str_nul_sanitized,
    clamp_str_nul_sanitized_for_suffix, clamp_str_until_nul, clamp_str_until_nul_for_suffix,
    clamp_str_until_nul_plan, clamp_utf8_nul_sanitized, clamp_utf8_nul_sanitized_for_suffix,
    clamp_utf8_until_nul, clamp_utf8_until_nul_for_suffix, clamp_utf8_until_nul_plan,
    write_cstr_prefix, write_cstr_prefix_for_suffix, write_nul_sanitized, write_nul_sanitized_fmt,
};
use strfence::csv::{
    clamp_str_csv_field, clamp_str_csv_field_for_suffix, clamp_utf8_csv_field,
    clamp_utf8_csv_field_for_suffix, csv_field_len, needs_csv_quoting, write_csv_field,
    write_csv_field_into,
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
use strfence::markdown::{
    MarkdownChunk, MarkdownChunkError, chunk_str_markdown, chunk_utf8_markdown, clamp_str_markdown,
    clamp_str_markdown_for_suffix, clamp_utf8_markdown, clamp_utf8_markdown_for_suffix,
};
use strfence::preview::{
    clamp_str_lines, clamp_str_lines_for_suffix, clamp_str_max_lines,
    clamp_str_max_lines_for_suffix, clamp_str_words, clamp_str_words_for_suffix, clamp_utf8_lines,
    clamp_utf8_lines_for_suffix, clamp_utf8_max_lines, clamp_utf8_max_lines_for_suffix,
    clamp_utf8_words, clamp_utf8_words_for_suffix,
};
use strfence::stream::{
    StreamChunkError, StreamChunker, StreamClamper, StreamUtf8Error, Utf8StreamValidator,
};
use strfence::stream_encode::{
    BoundedCStrResult, BoundedCStrWriter, BoundedJsonWriter, BoundedUrlWriter, BoundedXmlWriter,
    EncodedWriteResult,
};
use strfence::url::{
    clamp_str_percent_encoded, clamp_str_percent_encoded_for_suffix, clamp_utf8_percent_encoded,
    clamp_utf8_percent_encoded_for_suffix, percent_encoded_len, write_percent_encoded,
    write_percent_encoded_into,
};
use strfence::utf16::{
    clamp_str_utf16, clamp_str_utf16_for_suffix, clamp_utf8_utf16, clamp_utf8_utf16_for_suffix,
    utf16_len,
};
use strfence::writer::BoundedWriter;
use strfence::xml::{
    clamp_str_xml_escaped, clamp_str_xml_escaped_for_suffix, clamp_utf8_xml_escaped,
    clamp_utf8_xml_escaped_for_suffix, write_xml_escaped, write_xml_escaped_into, xml_escaped_len,
};
use strfence::{
    ChunkError, chunk_str, chunk_utf8, clamp_str, clamp_str_chars, clamp_str_chars_for_suffix,
    clamp_str_for_suffix, clamp_utf8, clamp_utf8_chars, clamp_utf8_chars_for_suffix,
    clamp_utf8_for_suffix, floor_char_boundary, truncate_str, truncate_utf8,
};

#[cfg(feature = "std")]
use std::cell::Cell;
#[cfg(feature = "std")]
use std::io::{self, Read, Write as _};

#[cfg(feature = "std")]
use strfence::stream::{ChunkWriter, StreamReadError, clamp_reader, read_utf8_stream};

// ============================================================================
// 1. Deterministic PRNG & Adversarial Input / Schedule Generators
// ============================================================================

/// Self-contained `SplitMix64` PRNG (zero external dependencies, deterministic).
#[derive(Clone, Copy)]
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    const fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        assert!(bound > 0);
        let bound_u64 = u64::try_from(bound).expect("usize fits in u64");
        usize::try_from(self.next_u64() % bound_u64).expect("remainder fits in usize")
    }

    fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn choose<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.next_usize(items.len())]
    }

    fn gen_adversarial_string(&mut self, max_atoms: usize) -> String {
        const ATOMS: &[&str] = &[
            // Unreserved ASCII
            "a",
            "Z",
            "0",
            "-",
            ".",
            "_",
            "~",
            "plain",
            // Escapable / wire-special ASCII
            "\"",
            "\\",
            "&",
            "<",
            ">",
            "'",
            "%",
            " ",
            "/",
            "?",
            "#",
            ",",
            "=",
            // Control bytes & line endings
            "\0",
            "\x01",
            "\x08",
            "\t",
            "\n",
            "\x0B",
            "\x0C",
            "\r",
            "\r\n",
            "\x1B",
            "\x1F",
            "\x7F",
            // 2-byte UTF-8 (BMP, 1 UTF-16 unit, 6 URL bytes)
            "é",
            "ß",
            "Ω",
            "Я",
            "\u{0080}",
            "\u{0085}",
            "\u{009F}",
            "\u{061C}",
            "\u{07FF}",
            // 3-byte UTF-8 (BMP, 1 UTF-16 unit, 9 URL bytes; combining marks, bidi, separators)
            "€",
            "日",
            "本",
            "語",
            "\u{0800}",
            "\u{0301}",
            "\u{0308}",
            "\u{200D}",
            "\u{200E}",
            "\u{200F}",
            "\u{2028}",
            "\u{2029}",
            "\u{202A}",
            "\u{202C}",
            "\u{202E}",
            "\u{2066}",
            "\u{2069}",
            "\u{FFFD}",
            "\u{FFFF}",
            // 4-byte UTF-8 (supplementary, 2 UTF-16 units, 12 URL bytes; emoji & ZWJ)
            "🦀",
            "🚁",
            "😀",
            "\u{10000}",
            "\u{10FFFF}",
            "e\u{0301}",
            "👩\u{200D}💻",
            "👨\u{200D}👩\u{200D}👧\u{200D}👦",
            "👍🏽",
        ];

        let atom_count = if max_atoms == 0 {
            0
        } else {
            self.next_usize(max_atoms + 1)
        };
        let mut out = String::new();
        for _ in 0..atom_count {
            if self.next_usize(12) == 0 {
                out.push(self.gen_random_scalar());
            } else {
                out.push_str(self.choose(ATOMS));
            }
        }
        out
    }

    fn gen_random_scalar(&mut self) -> char {
        loop {
            let raw = u32::try_from(self.next_u64() % 0x11_0000).expect("codepoint fits in u32");
            if let Some(ch) = char::from_u32(raw) {
                return ch;
            }
        }
    }
}

/// Curated adversarial valid UTF-8 strings plus seeded randomized cases.
fn build_valid_corpus(seed: u64, random_count: usize, max_atoms: usize) -> Vec<String> {
    let mut rng = SplitMix64::new(seed);
    let mut corpus = vec![
        String::new(),
        "a".to_owned(),
        "é".to_owned(),
        "€".to_owned(),
        "🦀".to_owned(),
        "\0".to_owned(),
        "\0\0\0".to_owned(),
        "\"\\&<>'%".to_owned(),
        "\x00\x01\x08\t\n\x0b\x0c\r\x1b\x1f\x7f".to_owned(),
        "café! 日本語 🦀".to_owned(),
        "e\u{0301}\u{0327}👩\u{200D}💻👨\u{200D}👩\u{200D}👧\u{200D}👦".to_owned(),
        "ok\r\nfake\rspoof\u{2028}ls\u{2029}ps\u{202e}bidi\u{202c}".to_owned(),
        "\u{007f}\u{0080}\u{07ff}\u{0800}\u{d7ff}\u{e000}\u{ffff}\u{10000}\u{10ffff}".to_owned(),
        "a\0b\"c<d>e&f'g%h\\i\nj\rk".to_owned(),
        // >64-byte ASCII + non-ASCII strings to hit chunked SIMD / 64-byte paths.
        "A".repeat(131),
        "café<&>\"'%\0🦀".repeat(15),
    ];

    for _ in 0..random_count {
        let len_cap = match rng.next_usize(4) {
            0 => 6,
            1 => 16,
            2 => 32,
            _ => max_atoms,
        };
        corpus.push(rng.gen_adversarial_string(len_cap));
    }
    corpus
}

/// Generates a sorted, deduplicated list of caps covering boundaries and random points.
fn build_caps(budget: usize, rng: &mut SplitMix64) -> Vec<usize> {
    if budget <= 24 {
        let mut caps: Vec<usize> = (0..=budget + 2).collect();
        caps.push(usize::MAX);
        return caps;
    }

    let mut caps = vec![
        0,
        1,
        2,
        3,
        4,
        5,
        6,
        7,
        8,
        11,
        12,
        15,
        16,
        budget.saturating_sub(4),
        budget.saturating_sub(3),
        budget.saturating_sub(2),
        budget.saturating_sub(1),
        budget,
        budget.saturating_add(1),
        budget.saturating_add(4),
        usize::MAX,
    ];
    for _ in 0..10 {
        caps.push(rng.next_usize(budget + 3));
    }
    caps.sort_unstable();
    caps.dedup();
    caps
}

/// Adversarial invalid UTF-8 byte patterns covering every RFC 3629 failure class.
const INVALID_UTF8_PATTERNS: &[&[u8]] = &[
    // Bare continuation bytes
    b"\x80",
    b"\xBF",
    // Overlong 2-byte encodings
    b"\xC0\x80",
    b"\xC0\xAF",
    b"\xC1\xBF",
    // Overlong 3-byte encodings
    b"\xE0\x80\x80",
    b"\xE0\x9F\xBF",
    // UTF-16 surrogate halves (U+D800..=U+DFFF)
    b"\xED\xA0\x80",
    b"\xED\xAD\xBF",
    b"\xED\xBF\xBF",
    // Overlong 4-byte encodings
    b"\xF0\x80\x80\x80",
    b"\xF0\x8F\xBF\xBF",
    // Code points above U+10FFFF
    b"\xF4\x90\x80\x80",
    b"\xF5\x80\x80\x80",
    // Illegal bytes
    b"\xFE",
    b"\xFF",
    // Truncated multi-byte sequences (EOF -> error_len() == None; mid-slice -> Some(_))
    b"\xC2",
    b"\xE2",
    b"\xE2\x82",
    b"\xF0",
    b"\xF0\x9F",
    b"\xF0\x9F\xA6",
    // Lead followed by non-continuation ASCII
    b"\xC2a",
    b"\xE2\x82a",
    b"\xF0\x9Fa",
    b"\xF0\x9F\xA6a",
];

/// Produces deterministic chunk-read split schedules for a byte slice of length `len`.
/// Each schedule is a list of `(start, end)` half-open ranges (possibly empty `start == end`)
/// whose concatenation equals `0..len`.
fn build_split_schedules(len: usize, rng: &mut SplitMix64) -> Vec<Vec<(usize, usize)>> {
    let mut schedules = Vec::new();

    // Fixed-step schedules: 1-byte, 2-byte, 3-byte, prime sizes 5 and 7.
    for step in [1_usize, 2, 3, 5, 7] {
        let mut sched = Vec::new();
        let mut pos = 0;
        while pos < len {
            let end = (pos + step).min(len);
            sched.push((pos, end));
            pos = end;
        }
        schedules.push(sched);
    }

    // Random-size schedule with interleaved empty chunks before, between, and after.
    for _ in 0..3 {
        let mut sched = vec![(0, 0)];
        let mut pos = 0;
        while pos < len {
            if rng.next_usize(4) == 0 {
                sched.push((pos, pos));
            }
            let max_step = (len - pos).min(11);
            let step = 1 + rng.next_usize(max_step);
            sched.push((pos, pos + step));
            pos += step;
        }
        sched.push((len, len));
        schedules.push(sched);
    }

    schedules
}

// ============================================================================
// 2. Shared Invariant Helpers & Reference Encoders
// ============================================================================

/// Asserts `prefix` is a valid prefix of `input` borrowed at the same base pointer when non-empty.
fn assert_borrowed_prefix(input: &str, prefix: &str, ctx: &str) {
    assert!(
        input.starts_with(prefix),
        "{ctx}: returned text is not a prefix of input"
    );
    assert!(
        input.is_char_boundary(prefix.len()),
        "{ctx}: prefix end is not a scalar boundary"
    );
    if !prefix.is_empty() {
        assert_eq!(
            prefix.as_ptr(),
            input.as_ptr(),
            "{ctx}: non-empty prefix must borrow input directly"
        );
    }
}

/// Asserts `actual` returned the exact `Utf8Error` produced by `core::str::from_utf8`.
fn assert_utf8_error_parity<T: fmt::Debug>(
    label: &str,
    actual: Result<T, Utf8Error>,
    expected: Utf8Error,
) {
    let err = actual.expect_err(&format!("{label}: expected Utf8Error, got Ok"));
    assert_eq!(
        err.valid_up_to(),
        expected.valid_up_to(),
        "{label}: valid_up_to mismatch"
    );
    assert_eq!(
        err.error_len(),
        expected.error_len(),
        "{label}: error_len mismatch"
    );
}

/// Asserts that neither `{:?}` nor `{:#?}` leaks `secret` (or its core fragment).
fn assert_debug_redacts_secret<T: fmt::Debug>(label: &str, value: &T, secret: &str) {
    let compact = format!("{value:?}");
    let pretty = format!("{value:#?}");
    let core_fragment = &secret[..secret.len().min(12)];
    for rendered in [&compact, &pretty] {
        assert!(
            !rendered.contains(secret) && !rendered.contains(core_fragment),
            "{label}: Debug output leaked secret payload: {rendered}"
        );
    }
}

fn ref_json_escape_char(ch: char, out: &mut String) {
    match ch {
        '"' => out.push_str("\\\""),
        '\\' => out.push_str("\\\\"),
        '\u{0008}' => out.push_str("\\b"),
        '\t' => out.push_str("\\t"),
        '\n' => out.push_str("\\n"),
        '\u{000C}' => out.push_str("\\f"),
        '\r' => out.push_str("\\r"),
        c if u32::from(c) < 0x20 => {
            let _ = write!(out, "\\u{:04x}", u32::from(c));
        }
        other => out.push(other),
    }
}

fn ref_json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        ref_json_escape_char(ch, &mut out);
    }
    out
}

fn ref_json_char_cost(ch: char) -> usize {
    let mut tmp = String::with_capacity(6);
    ref_json_escape_char(ch, &mut tmp);
    tmp.len()
}

const fn ref_is_unreserved_url_byte(b: u8) -> bool {
    matches!(
        b,
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~'
    )
}

fn ref_percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if ref_is_unreserved_url_byte(b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn ref_percent_char_cost(ch: char) -> usize {
    let mut buf = [0_u8; 4];
    let s = ch.encode_utf8(&mut buf);
    if s.len() == 1 && ref_is_unreserved_url_byte(s.as_bytes()[0]) {
        1
    } else {
        s.len() * 3
    }
}

fn ref_xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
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

const fn ref_xml_char_cost(ch: char) -> usize {
    match ch {
        '"' => 6,
        '&' | '\'' => 5,
        '<' | '>' => 4,
        other => other.len_utf8(),
    }
}

fn ref_csv_encode(input: &str) -> String {
    let needs_quote = input
        .as_bytes()
        .iter()
        .any(|&b| matches!(b, b',' | b'"' | b'\r' | b'\n'));
    if !needs_quote {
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

fn ref_nul_sanitize(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch == '\0' {
            out.push('\u{FFFD}');
        } else {
            out.push(ch);
        }
    }
    out
}

const fn ref_nul_sanitized_char_cost(ch: char) -> usize {
    if ch == '\0' { 3 } else { ch.len_utf8() }
}

fn expected_stream_err(err: Utf8Error) -> (u64, Option<u8>) {
    let valid_up_to = u64::try_from(err.valid_up_to()).expect("usize fits in u64");
    let error_len = err
        .error_len()
        .map(|n| u8::try_from(n).expect("utf8 error_len fits in u8"));
    (valid_up_to, error_len)
}

fn assert_stream_err_matches(label: &str, actual: StreamUtf8Error, expected: Utf8Error) {
    let (exp_valid, exp_len) = expected_stream_err(expected);
    assert_eq!(
        actual.valid_up_to(),
        exp_valid,
        "{label}: StreamUtf8Error::valid_up_to mismatch"
    );
    assert_eq!(
        actual.error_len(),
        exp_len,
        "{label}: StreamUtf8Error::error_len mismatch"
    );
}

// ============================================================================
// 3. Tightness, Monotonicity, Suffix & Writer Parity Across All Clamping APIs
// ============================================================================

#[test]
fn core_byte_clamping_invariants() {
    let corpus = build_valid_corpus(0x57AF_0001, 220, 48);
    let mut rng = SplitMix64::new(0x57AF_0002);
    let suffixes = [0_usize, 1, 2, 3, 4, 7, 16, usize::MAX];

    for sample in &corpus {
        let total_bytes = sample.len();
        let byte_caps = build_caps(total_bytes, &mut rng);
        let mut prev_len = 0_usize;
        for &cap in &byte_caps {
            let res = truncate_str(sample, cap);
            assert_eq!(res, clamp_str(sample, cap));
            assert_eq!(
                res,
                truncate_utf8(sample.as_bytes(), cap).expect("valid UTF-8")
            );
            assert_eq!(
                res,
                clamp_utf8(sample.as_bytes(), cap).expect("valid UTF-8")
            );
            assert_eq!(res.text().len(), floor_char_boundary(sample, cap));

            assert_borrowed_prefix(sample, res.text(), "truncate_str");
            assert!(res.text().len() <= cap);
            assert!(res.text().len() >= prev_len, "non-monotonic byte clamp");
            prev_len = res.text().len();

            assert_eq!(res.original_len(), total_bytes);
            assert_eq!(res.was_truncated(), res.text().len() < total_bytes);
            assert_eq!(res.dropped_bytes(), total_bytes - res.text().len());
            assert_eq!(
                <strfence::ClampResult<'_> as AsRef<str>>::as_ref(&res),
                res.text()
            );
            assert_eq!(
                <strfence::ClampResult<'_> as AsRef<[u8]>>::as_ref(&res),
                res.text().as_bytes()
            );

            if res.was_truncated() {
                let next_ch = sample[res.text().len()..].chars().next().unwrap();
                assert!(
                    res.text().len() + next_ch.len_utf8() > cap,
                    "truncate_str not tight at cap={cap}"
                );
            } else {
                assert_eq!(res.text(), sample);
            }

            for &suffix in &suffixes {
                let str_res = clamp_str_for_suffix(sample, cap, suffix);
                let utf8_res =
                    clamp_utf8_for_suffix(sample.as_bytes(), cap, suffix).expect("valid UTF-8");
                assert_eq!(str_res, utf8_res);
                assert_borrowed_prefix(sample, str_res.text(), "clamp_str_for_suffix");

                if total_bytes <= cap {
                    assert!(!str_res.was_truncated());
                    assert_eq!(str_res.text(), sample);
                } else {
                    assert!(str_res.was_truncated());
                    if suffix <= cap {
                        assert!(str_res.text().len() + suffix <= cap);
                        let next_ch = sample[str_res.text().len()..].chars().next().unwrap();
                        assert!(str_res.text().len() + next_ch.len_utf8() + suffix > cap);
                    } else {
                        assert_eq!(str_res.text(), "");
                    }
                }
            }
        }
    }
}

#[test]
fn core_char_clamping_invariants() {
    let corpus = build_valid_corpus(0x57AF_0101, 220, 48);
    let mut rng = SplitMix64::new(0x57AF_0102);
    let suffixes = [0_usize, 1, 2, 3, 4, 7, 16, usize::MAX];

    for sample in &corpus {
        let total_bytes = sample.len();
        let total_chars = sample.chars().count();
        let char_caps = build_caps(total_chars, &mut rng);
        let mut prev_chars = 0_usize;
        let mut prev_char_bytes = 0_usize;
        for &cap in &char_caps {
            let res = clamp_str_chars(sample, cap);
            let retained_chars = res.text().chars().count();
            assert_borrowed_prefix(sample, res.text(), "clamp_str_chars");
            assert_eq!(clamp_utf8_chars(sample.as_bytes(), cap), Ok(res));
            assert!(retained_chars <= cap);
            assert!(retained_chars >= prev_chars, "non-monotonic char clamp");
            assert!(res.text().len() >= prev_char_bytes);
            prev_chars = retained_chars;
            prev_char_bytes = res.text().len();
            assert_eq!(res.original_len(), total_bytes);
            assert_eq!(res.was_truncated(), res.text().len() < total_bytes);
            assert_eq!(res.dropped_bytes(), total_bytes - res.text().len());

            if res.was_truncated() {
                assert_eq!(retained_chars, cap, "clamp_str_chars not tight");
            } else {
                assert_eq!(res.text(), sample);
            }

            for &suffix in &suffixes {
                let str_res = clamp_str_chars_for_suffix(sample, cap, suffix);
                let retained = str_res.text().chars().count();
                assert_borrowed_prefix(sample, str_res.text(), "clamp_str_chars_for_suffix");
                assert_eq!(
                    clamp_utf8_chars_for_suffix(sample.as_bytes(), cap, suffix),
                    Ok(str_res)
                );
                if total_chars <= cap {
                    assert!(!str_res.was_truncated());
                    assert_eq!(str_res.text(), sample);
                } else {
                    assert!(str_res.was_truncated());
                    if suffix <= cap {
                        assert_eq!(retained + suffix, cap);
                    } else {
                        assert_eq!(str_res.text(), "");
                    }
                }
            }
        }
    }
}

#[test]
fn utf16_clamping_invariants() {
    let corpus = build_valid_corpus(0x57AF_0003, 220, 48);
    let mut rng = SplitMix64::new(0x57AF_0004);
    let suffixes = [0_usize, 1, 2, 3, 5, 16, usize::MAX];

    for sample in &corpus {
        let total_units = sample.encode_utf16().count();
        assert_eq!(utf16_len(sample), total_units);

        let caps = build_caps(total_units, &mut rng);
        let mut prev_bytes = 0_usize;
        let mut prev_units = 0_usize;
        for &cap in &caps {
            let res = clamp_str_utf16(sample, cap);
            let bres = clamp_utf8_utf16(sample.as_bytes(), cap).expect("valid UTF-8");
            assert_eq!(res, bres);
            assert_borrowed_prefix(sample, res.text(), "clamp_str_utf16");

            let actual_units = res.text().encode_utf16().count();
            assert_eq!(res.utf16_len(), actual_units);
            assert_eq!(utf16_len(res.text()), actual_units);
            assert!(res.utf16_len() <= cap);
            assert!(res.text().len() >= prev_bytes);
            assert!(res.utf16_len() >= prev_units);
            prev_bytes = res.text().len();
            prev_units = res.utf16_len();

            assert_eq!(res.original_len(), sample.len());
            assert_eq!(res.was_truncated(), res.text().len() < sample.len());
            assert_eq!(res.dropped_bytes(), sample.len() - res.text().len());

            if res.was_truncated() {
                let next_ch = sample[res.text().len()..].chars().next().unwrap();
                assert!(
                    res.utf16_len() + next_ch.len_utf16() > cap,
                    "clamp_str_utf16 not tight at cap={cap}"
                );
            } else {
                assert_eq!(res.text(), sample);
            }

            for &suffix in &suffixes {
                let str_res = clamp_str_utf16_for_suffix(sample, cap, suffix);
                let utf8_res = clamp_utf8_utf16_for_suffix(sample.as_bytes(), cap, suffix)
                    .expect("valid UTF-8");
                assert_eq!(str_res, utf8_res);
                assert_borrowed_prefix(sample, str_res.text(), "clamp_str_utf16_for_suffix");
                assert_eq!(str_res.utf16_len(), str_res.text().encode_utf16().count());

                if total_units <= cap {
                    assert!(!str_res.was_truncated());
                    assert_eq!(str_res.text(), sample);
                } else {
                    assert!(str_res.was_truncated());
                    if suffix <= cap {
                        assert!(str_res.utf16_len() + suffix <= cap);
                        let next_ch = sample[str_res.text().len()..].chars().next().unwrap();
                        assert!(str_res.utf16_len() + next_ch.len_utf16() + suffix > cap);
                    } else {
                        assert_eq!(str_res.text(), "");
                        assert_eq!(str_res.utf16_len(), 0);
                    }
                }
            }
        }
    }
}

#[test]
fn json_clamping_and_writer_invariants() {
    let corpus = build_valid_corpus(0x57AF_0005, 180, 40);
    let mut rng = SplitMix64::new(0x57AF_0006);
    let suffixes = [0_usize, 1, 3, 6, 12, usize::MAX];

    for sample in &corpus {
        let full_escaped = ref_json_escape(sample);
        assert_eq!(json_escaped_len(sample), full_escaped.len());

        let mut streamed_full = String::new();
        write_json_escaped(&mut streamed_full, sample).unwrap();
        assert_eq!(streamed_full, full_escaped);

        let caps = build_caps(full_escaped.len(), &mut rng);
        let mut prev_raw = 0_usize;
        let mut prev_esc = 0_usize;
        for &cap in &caps {
            let res = clamp_str_json_escaped(sample, cap);
            let bres = clamp_utf8_json_escaped(sample.as_bytes(), cap).expect("valid UTF-8");
            assert_eq!(res, bres);
            assert_borrowed_prefix(sample, res.text(), "clamp_str_json_escaped");

            let mut out = String::new();
            write_json_escaped(&mut out, res.text()).unwrap();
            assert_eq!(out, ref_json_escape(res.text()));
            assert_eq!(res.escaped_len(), out.len());
            assert!(res.escaped_len() <= cap);
            assert!(res.text().len() >= prev_raw);
            assert!(res.escaped_len() >= prev_esc);
            prev_raw = res.text().len();
            prev_esc = res.escaped_len();

            assert_eq!(res.original_len(), sample.len());
            assert_eq!(res.was_truncated(), res.text().len() < sample.len());
            assert_eq!(res.dropped_bytes(), sample.len() - res.text().len());

            if res.was_truncated() {
                let next_ch = sample[res.text().len()..].chars().next().unwrap();
                assert!(
                    res.escaped_len() + ref_json_char_cost(next_ch) > cap,
                    "clamp_str_json_escaped not tight at cap={cap}"
                );
            } else {
                assert_eq!(res.text(), sample);
            }

            if cap <= 2048 {
                let mut dst = vec![0xA5_u8; cap];
                let w = write_json_escaped_into(&mut dst, sample);
                assert_eq!(w.written_bytes(), res.escaped_len());
                assert_eq!(w.raw_prefix_len(), res.text().len());
                assert_eq!(w.original_len(), sample.len());
                assert_eq!(w.was_truncated(), res.was_truncated());
                assert_eq!(w.dropped_bytes(), res.dropped_bytes());
                assert_eq!(
                    std::str::from_utf8(&dst[..w.written_bytes()]).expect("valid UTF-8"),
                    out
                );
                assert!(dst[w.written_bytes()..].iter().all(|&b| b == 0xA5));
            }

            for &suffix in &suffixes {
                let str_res = clamp_str_json_escaped_for_suffix(sample, cap, suffix);
                let utf8_res = clamp_utf8_json_escaped_for_suffix(sample.as_bytes(), cap, suffix)
                    .expect("valid UTF-8");
                assert_eq!(str_res, utf8_res);
                assert_borrowed_prefix(sample, str_res.text(), "clamp_str_json_escaped_for_suffix");
                assert_eq!(str_res.escaped_len(), json_escaped_len(str_res.text()));

                if full_escaped.len() <= cap {
                    assert!(!str_res.was_truncated());
                    assert_eq!(str_res.text(), sample);
                } else {
                    assert!(str_res.was_truncated());
                    if suffix <= cap {
                        assert!(str_res.escaped_len() + suffix <= cap);
                        let next_ch = sample[str_res.text().len()..].chars().next().unwrap();
                        assert!(str_res.escaped_len() + ref_json_char_cost(next_ch) + suffix > cap);
                    } else {
                        assert_eq!(str_res.text(), "");
                        assert_eq!(str_res.escaped_len(), 0);
                    }
                }
            }
        }
    }
}

#[test]
fn url_clamping_and_writer_invariants() {
    let corpus = build_valid_corpus(0x57AF_0007, 180, 36);
    let mut rng = SplitMix64::new(0x57AF_0008);
    let suffixes = [0_usize, 1, 3, 9, 12, usize::MAX];

    for sample in &corpus {
        let full_encoded = ref_percent_encode(sample);
        assert_eq!(percent_encoded_len(sample), full_encoded.len());

        let mut streamed_full = String::new();
        write_percent_encoded(&mut streamed_full, sample).unwrap();
        assert_eq!(streamed_full, full_encoded);

        let caps = build_caps(full_encoded.len(), &mut rng);
        let mut prev_raw = 0_usize;
        let mut prev_enc = 0_usize;
        for &cap in &caps {
            let res = clamp_str_percent_encoded(sample, cap);
            let bres = clamp_utf8_percent_encoded(sample.as_bytes(), cap).expect("valid UTF-8");
            assert_eq!(res, bres);
            assert_borrowed_prefix(sample, res.text(), "clamp_str_percent_encoded");

            let mut out = String::new();
            write_percent_encoded(&mut out, res.text()).unwrap();
            assert_eq!(out, ref_percent_encode(res.text()));
            assert!(out.is_ascii());
            assert_eq!(res.encoded_len(), out.len());
            assert!(res.encoded_len() <= cap);
            assert!(res.text().len() >= prev_raw);
            assert!(res.encoded_len() >= prev_enc);
            prev_raw = res.text().len();
            prev_enc = res.encoded_len();

            assert_eq!(res.original_len(), sample.len());
            assert_eq!(res.was_truncated(), res.text().len() < sample.len());
            assert_eq!(res.dropped_bytes(), sample.len() - res.text().len());

            if res.was_truncated() {
                let next_ch = sample[res.text().len()..].chars().next().unwrap();
                assert!(
                    res.encoded_len() + ref_percent_char_cost(next_ch) > cap,
                    "clamp_str_percent_encoded not tight at cap={cap}"
                );
            } else {
                assert_eq!(res.text(), sample);
            }

            if cap <= 2048 {
                let mut dst = vec![0x5A_u8; cap];
                let w = write_percent_encoded_into(&mut dst, sample);
                assert_eq!(w.written_bytes(), res.encoded_len());
                assert_eq!(w.raw_prefix_len(), res.text().len());
                assert_eq!(w.original_len(), sample.len());
                assert_eq!(w.was_truncated(), res.was_truncated());
                assert_eq!(w.dropped_bytes(), res.dropped_bytes());
                assert_eq!(
                    std::str::from_utf8(&dst[..w.written_bytes()]).expect("valid UTF-8"),
                    out
                );
                assert!(dst[w.written_bytes()..].iter().all(|&b| b == 0x5A));
            }

            for &suffix in &suffixes {
                let str_res = clamp_str_percent_encoded_for_suffix(sample, cap, suffix);
                let utf8_res =
                    clamp_utf8_percent_encoded_for_suffix(sample.as_bytes(), cap, suffix)
                        .expect("valid UTF-8");
                assert_eq!(str_res, utf8_res);
                assert_borrowed_prefix(
                    sample,
                    str_res.text(),
                    "clamp_str_percent_encoded_for_suffix",
                );
                assert_eq!(str_res.encoded_len(), percent_encoded_len(str_res.text()));

                if full_encoded.len() <= cap {
                    assert!(!str_res.was_truncated());
                    assert_eq!(str_res.text(), sample);
                } else {
                    assert!(str_res.was_truncated());
                    if suffix <= cap {
                        assert!(str_res.encoded_len() + suffix <= cap);
                        let next_ch = sample[str_res.text().len()..].chars().next().unwrap();
                        assert!(
                            str_res.encoded_len() + ref_percent_char_cost(next_ch) + suffix > cap
                        );
                    } else {
                        assert_eq!(str_res.text(), "");
                        assert_eq!(str_res.encoded_len(), 0);
                    }
                }
            }
        }
    }
}

#[test]
fn xml_clamping_and_writer_invariants() {
    let corpus = build_valid_corpus(0x57AF_0009, 180, 40);
    let mut rng = SplitMix64::new(0x57AF_000A);
    let suffixes = [0_usize, 1, 3, 5, 6, 12, usize::MAX];

    for sample in &corpus {
        let full_escaped = ref_xml_escape(sample);
        assert_eq!(xml_escaped_len(sample), full_escaped.len());

        let mut streamed_full = String::new();
        write_xml_escaped(&mut streamed_full, sample).unwrap();
        assert_eq!(streamed_full, full_escaped);

        let caps = build_caps(full_escaped.len(), &mut rng);
        let mut prev_raw = 0_usize;
        let mut prev_esc = 0_usize;
        for &cap in &caps {
            let res = clamp_str_xml_escaped(sample, cap);
            let bres = clamp_utf8_xml_escaped(sample.as_bytes(), cap).expect("valid UTF-8");
            assert_eq!(res, bres);
            assert_borrowed_prefix(sample, res.text(), "clamp_str_xml_escaped");

            let mut out = String::new();
            write_xml_escaped(&mut out, res.text()).unwrap();
            assert_eq!(out, ref_xml_escape(res.text()));
            assert_eq!(res.escaped_len(), out.len());
            assert!(res.escaped_len() <= cap);
            assert!(res.text().len() >= prev_raw);
            assert!(res.escaped_len() >= prev_esc);
            prev_raw = res.text().len();
            prev_esc = res.escaped_len();

            assert_eq!(res.original_len(), sample.len());
            assert_eq!(res.was_truncated(), res.text().len() < sample.len());
            assert_eq!(res.dropped_bytes(), sample.len() - res.text().len());

            if res.was_truncated() {
                let next_ch = sample[res.text().len()..].chars().next().unwrap();
                assert!(
                    res.escaped_len() + ref_xml_char_cost(next_ch) > cap,
                    "clamp_str_xml_escaped not tight at cap={cap}"
                );
            } else {
                assert_eq!(res.text(), sample);
            }

            if cap <= 2048 {
                let mut dst = vec![0x3C_u8; cap];
                let w = write_xml_escaped_into(&mut dst, sample);
                assert_eq!(w.written_bytes(), res.escaped_len());
                assert_eq!(w.raw_prefix_len(), res.text().len());
                assert_eq!(w.original_len(), sample.len());
                assert_eq!(w.was_truncated(), res.was_truncated());
                assert_eq!(w.dropped_bytes(), res.dropped_bytes());
                assert_eq!(
                    std::str::from_utf8(&dst[..w.written_bytes()]).expect("valid UTF-8"),
                    out
                );
                assert!(dst[w.written_bytes()..].iter().all(|&b| b == 0x3C));
            }

            for &suffix in &suffixes {
                let str_res = clamp_str_xml_escaped_for_suffix(sample, cap, suffix);
                let utf8_res = clamp_utf8_xml_escaped_for_suffix(sample.as_bytes(), cap, suffix)
                    .expect("valid UTF-8");
                assert_eq!(str_res, utf8_res);
                assert_borrowed_prefix(sample, str_res.text(), "clamp_str_xml_escaped_for_suffix");
                assert_eq!(str_res.escaped_len(), xml_escaped_len(str_res.text()));

                if full_escaped.len() <= cap {
                    assert!(!str_res.was_truncated());
                    assert_eq!(str_res.text(), sample);
                } else {
                    assert!(str_res.was_truncated());
                    if suffix <= cap {
                        assert!(str_res.escaped_len() + suffix <= cap);
                        let next_ch = sample[str_res.text().len()..].chars().next().unwrap();
                        assert!(str_res.escaped_len() + ref_xml_char_cost(next_ch) + suffix > cap);
                    } else {
                        assert_eq!(str_res.text(), "");
                        assert_eq!(str_res.escaped_len(), 0);
                    }
                }
            }
        }
    }
}

/// Checks the unreserved [`UntilNulPlan`] of `sample` at `cap` against the
/// `ClampResult` projections, the raw-byte planner, and the `write_cstr_prefix`
/// stop-reason rule.
fn verify_cstr_until_nul_plan<'a>(
    sample: &'a str,
    cap: usize,
    prev_nul_len: &mut usize,
) -> UntilNulPlan<'a> {
    let plan = clamp_str_until_nul_plan(sample, cap);
    let bplan = clamp_utf8_until_nul_plan(sample.as_bytes(), cap).expect("valid UTF-8");
    let res = clamp_str_until_nul(sample, cap);
    let bres = clamp_utf8_until_nul(sample.as_bytes(), cap).expect("valid UTF-8");
    assert_eq!(plan, bplan);
    assert_eq!(res, bres);
    assert_eq!(res.text(), plan.text());
    assert_eq!(res.original_len(), plan.original_len());
    assert_eq!(res.was_truncated(), plan.was_truncated());
    assert_eq!(res.dropped_bytes(), plan.dropped_bytes());
    assert_borrowed_prefix(sample, res.text(), "clamp_str_until_nul");
    assert!(res.text().len() <= cap);
    assert!(!res.text().as_bytes().contains(&0));
    assert!(res.text().len() >= *prev_nul_len);
    *prev_nul_len = res.text().len();
    assert_eq!(res.original_len(), sample.len());
    assert_eq!(res.was_truncated(), res.text().len() < sample.len());
    assert_eq!(res.dropped_bytes(), sample.len() - res.text().len());

    // The stop reason is the `write_cstr_prefix` rule: the byte at the cut is `\0`.
    assert_eq!(
        plan.stopped_at_nul(),
        sample.as_bytes().get(plan.text().len()) == Some(&0),
        "stopped_at_nul must mirror input[text.len()] == 0 at cap={cap}"
    );
    assert_eq!(
        plan.was_truncated(),
        plan.text().len() < plan.original_len()
    );
    assert_eq!(plan.dropped_bytes(), sample.len() - plan.text().len());

    if plan.was_truncated() && !plan.stopped_at_nul() {
        let next_ch = sample[plan.text().len()..].chars().next().unwrap();
        assert!(
            plan.text().len() + next_ch.len_utf8() > cap,
            "clamp_str_until_nul not tight when not stopped by NUL"
        );
    } else if !plan.was_truncated() {
        assert_eq!(plan.text(), sample);
    }
    plan
}

/// Checks the suffix-reserving planners of `sample` at `cap` against the unreserved
/// `plan`: room is carved out only after a capacity stop, never after a NUL stop.
fn verify_cstr_until_nul_suffix_plans(
    sample: &str,
    cap: usize,
    plan: &UntilNulPlan<'_>,
    suffixes: &[usize],
) {
    for &suffix in suffixes {
        let str_plan = clamp_str_until_nul_for_suffix(sample, cap, suffix);
        let utf8_plan =
            clamp_utf8_until_nul_for_suffix(sample.as_bytes(), cap, suffix).expect("valid UTF-8");
        assert_eq!(str_plan, utf8_plan);
        assert_borrowed_prefix(sample, str_plan.text(), "clamp_str_until_nul_for_suffix");
        assert_eq!(str_plan.original_len(), sample.len());
        assert_eq!(
            str_plan.was_truncated(),
            str_plan.text().len() < sample.len()
        );
        assert_eq!(
            str_plan.dropped_bytes(),
            sample.len() - str_plan.text().len()
        );
        assert!(
            str_plan.text().len() <= plan.text().len(),
            "reserving a suffix never lengthens the prefix"
        );
        // Reserving a suffix never changes the stop reason.
        assert_eq!(str_plan.stopped_at_nul(), plan.stopped_at_nul());
        if suffix == 0 || !plan.was_truncated() || plan.stopped_at_nul() {
            // An untruncated or NUL-stopped prefix is the complete NUL-fenced string.
            assert_eq!(
                str_plan, *plan,
                "suffix reservation must not touch a NUL-stopped prefix at cap={cap} suffix={suffix}"
            );
        } else {
            // Capacity truncation: room for the suffix is carved out of the cap.
            assert!(str_plan.was_truncated() && !str_plan.stopped_at_nul());
            assert_eq!(
                str_plan.text(),
                clamp_str_until_nul_plan(sample, cap.saturating_sub(suffix)).text()
            );
            if suffix <= cap {
                assert!(
                    str_plan.text().len() + suffix <= cap,
                    "suffix not reserved at cap={cap} suffix={suffix}"
                );
            } else {
                assert_eq!(str_plan.text(), "");
            }
        }
    }
}

/// Checks `write_cstr_prefix` against its plan and `write_cstr_prefix_for_suffix`
/// against the suffix-reserving plan for a few marker strings.
fn verify_cstr_until_nul_writes(sample: &str, cap: usize) {
    let mut dst = vec![0xEE_u8; cap];
    let w = write_cstr_prefix(&mut dst, sample);
    if cap == 0 {
        assert_eq!(w.written_bytes(), 0);
        assert_eq!(w.retained_prefix_bytes(), 0);
        assert!(!w.nul_terminated());
        assert!(!w.truncated_at_nul());
        assert!(!w.suffix_applied());
        assert_eq!(w.original_len(), sample.len());
    } else {
        let expected = clamp_str_until_nul(sample, cap - 1);
        let expected_plan = clamp_str_until_nul_plan(sample, cap - 1);
        assert!(w.nul_terminated());
        assert_eq!(w.written_bytes(), expected.text().len());
        assert_eq!(dst[w.written_bytes()], 0);
        assert_eq!(
            std::str::from_utf8(&dst[..w.written_bytes()]).expect("valid UTF-8"),
            expected.text()
        );
        assert!(!dst[..w.written_bytes()].contains(&0));
        assert_eq!(
            w.truncated_at_nul(),
            sample.as_bytes().get(w.written_bytes()) == Some(&0)
        );
        assert_eq!(w.truncated_at_nul(), expected_plan.stopped_at_nul());
        assert!(!w.suffix_applied());
        assert_eq!(w.retained_prefix_bytes(), w.written_bytes());
        assert_eq!(w.was_truncated(), expected.was_truncated());
        assert_eq!(w.dropped_bytes(), expected.dropped_bytes());
        assert!(dst[w.written_bytes() + 1..].iter().all(|&b| b == 0xEE));
    }

    // The suffix writer reserves room only for a capacity truncation and is
    // byte-identical to the plain writer without a suffix.
    let mut plain_dst = vec![0xEE_u8; cap];
    let plain_write = write_cstr_prefix(&mut plain_dst, sample);
    for suffix in ["", "...", ".....", "\u{2026}"] {
        let mut dst = vec![0xEE_u8; cap];
        let w = write_cstr_prefix_for_suffix(&mut dst, sample, suffix);
        if suffix.is_empty() {
            assert_eq!(w, plain_write);
        }
        if cap == 0 {
            continue;
        }
        let payload_cap = cap - 1;
        let plan = clamp_str_until_nul_for_suffix(sample, payload_cap, suffix.len());
        let expect_suffix = plan.was_truncated()
            && !plan.stopped_at_nul()
            && !suffix.is_empty()
            && suffix.len() <= payload_cap;
        assert!(w.nul_terminated());
        assert_eq!(w.original_len(), sample.len());
        assert_eq!(w.suffix_applied(), expect_suffix);
        assert_eq!(w.retained_prefix_bytes(), plan.text().len());
        assert_eq!(
            w.written_bytes(),
            plan.text().len() + if expect_suffix { suffix.len() } else { 0 }
        );
        assert!(w.written_bytes() < cap);
        assert_eq!(dst[w.written_bytes()], 0);
        assert_eq!(
            std::str::from_utf8(&dst[..w.written_bytes()]).expect("valid UTF-8"),
            format!("{}{}", plan.text(), if expect_suffix { suffix } else { "" })
        );
        assert!(!dst[..w.retained_prefix_bytes()].contains(&0));
        assert_eq!(w.truncated_at_nul(), plan.stopped_at_nul());
        assert_eq!(w.was_truncated(), plan.was_truncated());
        assert_eq!(w.dropped_bytes(), plan.dropped_bytes());
        assert!(dst[w.written_bytes() + 1..].iter().all(|&b| b == 0xEE));
        if suffix.is_empty() {
            assert_eq!(dst, plain_dst);
        }
    }
}

#[test]
fn cstr_until_nul_invariants() {
    let corpus = build_valid_corpus(0x57AF_000B, 180, 40);
    let mut rng = SplitMix64::new(0x57AF_000C);
    let suffixes = [0_usize, 1, 2, 3, 4, 10, usize::MAX];

    // The stop reason separates a NUL stop from a byte-cap stop with the same text.
    let stopped: UntilNulPlan<'_> = clamp_str_until_nul_plan("ab\0c", 10);
    assert_eq!(stopped.text(), "ab");
    assert!(stopped.stopped_at_nul());
    assert!(stopped.was_truncated());
    assert_eq!(stopped.dropped_bytes(), 2);
    let capped = clamp_str_until_nul_plan("abcdef", 2);
    assert_eq!(capped.text(), "ab");
    assert!(!capped.stopped_at_nul());
    assert!(capped.was_truncated());
    // A `\0` exactly at the cap counts as a NUL stop; the end of the input does not.
    assert!(clamp_str_until_nul_plan("ab\0c", 2).stopped_at_nul());
    assert!(!clamp_str_until_nul_plan("abc", 2).stopped_at_nul());
    assert!(!clamp_str_until_nul_plan("abc", 10).stopped_at_nul());
    assert!(!clamp_str_until_nul_plan("abc", 10).was_truncated());
    assert_eq!(
        clamp_utf8_until_nul_plan(b"ab\0c", 2).unwrap(),
        clamp_str_until_nul_plan("ab\0c", 2)
    );
    let as_str: &str = stopped.as_ref();
    let as_bytes: &[u8] = stopped.as_ref();
    assert_eq!(as_str, "ab");
    assert_eq!(as_bytes, b"ab");
    assert_eq!(format!("{stopped}"), "ab");
    assert_eq!(stopped, stopped.clone());
    assert_ne!(stopped, capped);

    // Suffix reservation follows a capacity stop only.
    let nul_stop = clamp_str_until_nul_for_suffix("abcdef\0gh", 8, 3);
    assert_eq!(nul_stop.text(), "abcdef");
    assert!(nul_stop.stopped_at_nul());
    assert_eq!(nul_stop, clamp_str_until_nul_plan("abcdef\0gh", 8));
    assert_eq!(clamp_str_until_nul_for_suffix("ab\0c", 2, 3).text(), "ab");
    assert_eq!(
        clamp_str_until_nul_for_suffix("abcdef", 20, 3),
        clamp_str_until_nul_plan("abcdef", 20)
    );
    let cap_stop = clamp_str_until_nul_for_suffix("abcdefghij", 8, 3);
    assert_eq!(cap_stop.text(), "abcde");
    assert!(cap_stop.was_truncated());
    assert!(!cap_stop.stopped_at_nul());
    assert_eq!(cap_stop.dropped_bytes(), 5);
    assert_eq!(
        clamp_utf8_until_nul_for_suffix(b"abcdefghij", 8, 3).unwrap(),
        cap_stop
    );

    for sample in &corpus {
        let nul_caps = build_caps(sample.len(), &mut rng);
        let mut prev_nul_len = 0_usize;
        for &cap in &nul_caps {
            let plan = verify_cstr_until_nul_plan(sample, cap, &mut prev_nul_len);
            verify_cstr_until_nul_suffix_plans(sample, cap, &plan, &suffixes);
            if cap <= 2048 {
                verify_cstr_until_nul_writes(sample, cap);
            }
        }
    }
}

fn verify_write_nul_sanitized_buffers(sample: &str, cap: usize) {
    for nul_terminate in [false, true] {
        let mut dst = vec![0xDD_u8; cap];
        let w = write_nul_sanitized(&mut dst, sample, nul_terminate);
        if nul_terminate && cap == 0 {
            assert_eq!(w.written_bytes(), 0);
            assert_eq!(w.raw_prefix_len(), 0);
            assert!(!w.had_nul());
            assert!(!w.nul_terminated());
            continue;
        }
        let payload_cap = if nul_terminate { cap - 1 } else { cap };
        let expected_plan = clamp_str_nul_sanitized(sample, payload_cap);
        let expected_out = ref_nul_sanitize(expected_plan.text());
        assert_eq!(w.written_bytes(), expected_plan.sanitized_len());
        assert_eq!(w.raw_prefix_len(), expected_plan.text().len());
        assert_eq!(w.had_nul(), expected_plan.had_nul());
        assert_eq!(w.nul_terminated(), nul_terminate);
        assert_eq!(w.was_truncated(), expected_plan.was_truncated());
        assert_eq!(w.dropped_bytes(), expected_plan.dropped_bytes());
        assert_eq!(
            std::str::from_utf8(&dst[..w.written_bytes()]).expect("valid UTF-8"),
            expected_out
        );
        assert!(!dst[..w.written_bytes()].contains(&0));
        if nul_terminate {
            assert_eq!(dst[w.written_bytes()], 0);
            assert!(dst[w.written_bytes() + 1..].iter().all(|&b| b == 0xDD));
        } else {
            assert!(dst[w.written_bytes()..].iter().all(|&b| b == 0xDD));
        }
    }
}

#[test]
fn cstr_nul_sanitized_invariants() {
    let corpus = build_valid_corpus(0x57AF_001B, 180, 40);
    let mut rng = SplitMix64::new(0x57AF_001C);
    let suffixes = [0_usize, 1, 3, 4, 10, usize::MAX];

    for sample in &corpus {
        let full_sanitized = ref_nul_sanitize(sample);
        let san_caps = build_caps(full_sanitized.len(), &mut rng);
        let mut prev_raw = 0_usize;
        let mut prev_san = 0_usize;
        for &cap in &san_caps {
            let plan = clamp_str_nul_sanitized(sample, cap);
            let bplan = clamp_utf8_nul_sanitized(sample.as_bytes(), cap).expect("valid UTF-8");
            assert_eq!(plan, bplan);
            assert_borrowed_prefix(sample, plan.text(), "clamp_str_nul_sanitized");

            let mut out = String::new();
            write_nul_sanitized_fmt(&mut out, plan.text()).unwrap();
            assert_eq!(out, ref_nul_sanitize(plan.text()));
            assert!(!out.as_bytes().contains(&0));
            assert_eq!(plan.sanitized_len(), out.len());
            assert_eq!(plan.had_nul(), plan.text().as_bytes().contains(&0));
            assert!(plan.sanitized_len() <= cap);
            assert!(plan.text().len() >= prev_raw);
            assert!(plan.sanitized_len() >= prev_san);
            prev_raw = plan.text().len();
            prev_san = plan.sanitized_len();

            assert_eq!(plan.original_len(), sample.len());
            assert_eq!(plan.was_truncated(), plan.text().len() < sample.len());
            assert_eq!(plan.dropped_bytes(), sample.len() - plan.text().len());

            if plan.was_truncated() {
                let next_ch = sample[plan.text().len()..].chars().next().unwrap();
                assert!(
                    plan.sanitized_len() + ref_nul_sanitized_char_cost(next_ch) > cap,
                    "clamp_str_nul_sanitized not tight at cap={cap}"
                );
            } else {
                assert_eq!(plan.text(), sample);
            }

            if cap <= 2048 {
                verify_write_nul_sanitized_buffers(sample, cap);
            }

            for &suffix in &suffixes {
                let str_plan = clamp_str_nul_sanitized_for_suffix(sample, cap, suffix);
                let utf8_plan = clamp_utf8_nul_sanitized_for_suffix(sample.as_bytes(), cap, suffix)
                    .expect("valid UTF-8");
                assert_eq!(str_plan, utf8_plan);
                assert_borrowed_prefix(
                    sample,
                    str_plan.text(),
                    "clamp_str_nul_sanitized_for_suffix",
                );
                assert_eq!(
                    str_plan.sanitized_len(),
                    ref_nul_sanitize(str_plan.text()).len()
                );
                assert_eq!(str_plan.had_nul(), str_plan.text().as_bytes().contains(&0));

                if full_sanitized.len() <= cap {
                    assert!(!str_plan.was_truncated());
                    assert_eq!(str_plan.text(), sample);
                } else {
                    assert!(str_plan.was_truncated());
                    if suffix <= cap {
                        assert!(str_plan.sanitized_len() + suffix <= cap);
                        let next_ch = sample[str_plan.text().len()..].chars().next().unwrap();
                        assert!(
                            str_plan.sanitized_len()
                                + ref_nul_sanitized_char_cost(next_ch)
                                + suffix
                                > cap
                        );
                    } else {
                        assert_eq!(str_plan.text(), "");
                        assert_eq!(str_plan.sanitized_len(), 0);
                        assert!(!str_plan.had_nul());
                    }
                }
            }
        }
    }
}

#[test]
fn hygiene_predicates_and_clamping_monotonicity() {
    let corpus = build_valid_corpus(0x57AF_000D, 160, 40);
    let mut rng = SplitMix64::new(0x57AF_000E);

    for ch in BIDI_CONTROLS {
        assert!(is_bidi_control(ch));
        assert!(is_unsafe_display_control(ch));
    }
    for ch in LINE_SEPARATOR_CONTROLS {
        assert!(is_line_separator_control(ch));
    }

    for sample in &corpus {
        let exp_bidi = sample.char_indices().find(|&(_, c)| is_bidi_control(c));
        assert_eq!(first_bidi_control(sample), exp_bidi);
        assert_eq!(contains_bidi_control(sample), exp_bidi.is_some());

        let exp_unsafe = sample
            .char_indices()
            .find(|&(_, c)| is_unsafe_display_control(c));
        assert_eq!(first_unsafe_display_control(sample), exp_unsafe);
        assert_eq!(
            contains_unsafe_display_control(sample),
            exp_unsafe.is_some()
        );

        let exp_ls = sample
            .char_indices()
            .find(|&(_, c)| is_line_separator_control(c));
        assert_eq!(first_line_separator_control(sample), exp_ls);
        assert_eq!(contains_line_separator_control(sample), exp_ls.is_some());

        let bytes = sample.as_bytes();
        let exp_cr = bytes
            .iter()
            .enumerate()
            .find_map(|(i, &b)| (b == b'\r' && bytes.get(i + 1) != Some(&b'\n')).then_some(i));
        assert_eq!(first_bare_cr(sample), exp_cr);
        assert_eq!(contains_bare_cr(sample), exp_cr.is_some());

        // Clamping a clean string never introduces bidi, unsafe display, or line-separator controls.
        let cap = if sample.is_empty() {
            0
        } else {
            rng.next_usize(sample.len() + 1)
        };
        let clamped = truncate_str(sample, cap).text();
        if !contains_bidi_control(sample) {
            assert!(!contains_bidi_control(clamped));
        }
        if !contains_unsafe_display_control(sample) {
            assert!(!contains_unsafe_display_control(clamped));
        }
        if !contains_line_separator_control(sample) {
            assert!(!contains_line_separator_control(clamped));
        }
    }
}

fn verify_csv_suffix_invariants(
    sample: &str,
    cap: usize,
    expected_encoded_len: usize,
    expected_quoted: bool,
    suffixes: &[usize],
) {
    for &suffix in suffixes {
        let suf = clamp_str_csv_field_for_suffix(sample, cap, suffix);
        assert_borrowed_prefix(sample, suf.text(), "clamp_str_csv_field_for_suffix");
        assert_eq!(suf.original_len(), sample.len());
        assert_eq!(
            clamp_utf8_csv_field_for_suffix(sample.as_bytes(), cap, suffix).unwrap(),
            suf
        );

        if expected_encoded_len <= cap {
            assert!(!suf.was_truncated());
            assert_eq!(suf.text(), sample);
            assert_eq!(suf.encoded_len(), expected_encoded_len);
            assert_eq!(suf.needs_quoting(), expected_quoted);
        } else {
            let budget = cap.saturating_sub(suffix);
            let expected_suf = clamp_str_csv_field(sample, budget);
            assert!(suf.was_truncated());
            assert_eq!(suf.text(), expected_suf.text());
            assert_eq!(suf.encoded_len(), expected_suf.encoded_len());
            assert_eq!(suf.needs_quoting(), expected_suf.needs_quoting());
            if suffix <= cap {
                assert!(suf.encoded_len() + suffix <= cap);
                if suffix <= 8 {
                    let plain_suffix = ".".repeat(suffix);
                    let combined = format!("{}{plain_suffix}", suf.text());
                    assert_eq!(ref_csv_encode(&combined).len(), suf.encoded_len() + suffix);
                }
            } else {
                assert_eq!(suf.text(), "");
                assert_eq!(suf.encoded_len(), 0);
                assert!(!suf.needs_quoting());
            }
        }
    }
}

#[test]
fn csv_field_clamping_tightness_suffix_and_writer_parity() {
    let corpus = build_valid_corpus(0x57AF_0070, 180, 40);
    let mut rng = SplitMix64::new(0x57AF_0071);
    let suffixes = [0_usize, 1, 2, 3, 4, 8, usize::MAX];

    for sample in &corpus {
        let expected_encoded = ref_csv_encode(sample);
        let expected_quoted = sample
            .as_bytes()
            .iter()
            .any(|&b| matches!(b, b',' | b'"' | b'\r' | b'\n'));
        assert_eq!(needs_csv_quoting(sample), expected_quoted);
        assert_eq!(csv_field_len(sample), expected_encoded.len());

        let mut fmt_out = String::new();
        write_csv_field(&mut fmt_out, sample).unwrap();
        assert_eq!(fmt_out, expected_encoded);

        let caps = build_caps(expected_encoded.len(), &mut rng);
        let mut prev_raw = 0_usize;
        let mut prev_enc = 0_usize;

        for &cap in &caps {
            let res = clamp_str_csv_field(sample, cap);
            assert_borrowed_prefix(sample, res.text(), "clamp_str_csv_field");
            assert_eq!(res.original_len(), sample.len());
            assert_eq!(res.dropped_bytes(), sample.len() - res.text().len());
            assert_eq!(res.was_truncated(), res.text().len() < sample.len());
            assert!(res.encoded_len() <= cap);
            assert_eq!(res.needs_quoting(), needs_csv_quoting(res.text()));

            let expected_prefix_encoded = ref_csv_encode(res.text());
            assert_eq!(res.encoded_len(), expected_prefix_encoded.len());
            assert_eq!(csv_field_len(res.text()), res.encoded_len());

            assert!(res.text().len() >= prev_raw);
            assert!(res.encoded_len() >= prev_enc);
            prev_raw = res.text().len();
            prev_enc = res.encoded_len();

            if res.was_truncated() {
                let next_char = sample[res.text().len()..]
                    .chars()
                    .next()
                    .expect("truncated prefix has a next scalar");
                let extended = &sample[..res.text().len() + next_char.len_utf8()];
                assert!(
                    csv_field_len(extended) > cap,
                    "csv not tight for cap={cap} on {sample:?}: extended={extended:?}"
                );
            } else {
                assert_eq!(res.text(), sample);
                assert!(expected_encoded.len() <= cap);
            }

            assert_eq!(clamp_utf8_csv_field(sample.as_bytes(), cap).unwrap(), res);

            if cap <= 1024 {
                let mut buf = vec![0xA5_u8; cap + 4];
                let written = write_csv_field_into(&mut buf[..cap], sample);
                assert_eq!(written.written_bytes(), res.encoded_len());
                assert_eq!(written.raw_prefix_len(), res.text().len());
                assert_eq!(written.original_len(), sample.len());
                assert_eq!(written.quoted(), res.needs_quoting());
                assert_eq!(written.was_truncated(), res.was_truncated());
                assert_eq!(written.dropped_bytes(), res.dropped_bytes());
                assert_eq!(
                    &buf[..written.written_bytes()],
                    expected_prefix_encoded.as_bytes()
                );
                assert!(
                    buf[written.written_bytes()..].iter().all(|&b| b == 0xA5),
                    "write_csv_field_into clobbered trailing bytes"
                );
            }

            verify_csv_suffix_invariants(
                sample,
                cap,
                expected_encoded.len(),
                expected_quoted,
                &suffixes,
            );
        }
    }
}

fn verify_preview_lines_invariants(sample: &str, cap: usize, total_lines: usize) {
    let bytes = sample.as_bytes();
    let lines = clamp_str_lines(sample, cap);
    assert_borrowed_prefix(sample, lines.text(), "clamp_str_lines");
    assert_eq!(lines.original_len(), sample.len());
    assert_eq!(lines.dropped_bytes(), sample.len() - lines.text().len());
    assert_eq!(lines.was_truncated(), lines.text().len() < sample.len());
    assert!(lines.text().len() <= cap);
    assert_eq!(clamp_utf8_lines(bytes, cap).unwrap(), lines);

    if sample.len() <= cap {
        assert!(!lines.was_truncated());
        assert_eq!(lines.text(), sample);
    } else {
        let limit = floor_char_boundary(sample, cap);
        assert!(lines.text().len() <= limit);
        let end = lines.text().len();
        if bytes.get(end) == Some(&b'\n') {
            assert!(
                !lines.text().ends_with('\r'),
                "clamp_str_lines left orphan CR at cap={cap} for {sample:?}"
            );
        }
        if end < limit {
            let rest = &bytes[end..];
            assert!(
                rest.starts_with(b"\n") || rest.starts_with(b"\r\n"),
                "line clamp backoff must align with LF/CRLF: cap={cap} sample={sample:?}"
            );
            let after_term = if rest.starts_with(b"\r\n") {
                end + 2
            } else {
                end + 1
            };
            if after_term < limit {
                assert!(
                    !bytes[after_term..limit].contains(&b'\n'),
                    "line clamp skipped a later newline within limit"
                );
            }
        }
    }

    for max_lines in [0_usize, 1, 2, 3, total_lines, total_lines + 1, usize::MAX] {
        let ml = clamp_str_max_lines(sample, max_lines, cap);
        assert_borrowed_prefix(sample, ml.text(), "clamp_str_max_lines");
        assert_eq!(ml.original_len(), sample.len());
        assert!(ml.text().len() <= cap);
        assert!(ml.text().lines().count() <= max_lines);
        assert_eq!(clamp_utf8_max_lines(bytes, max_lines, cap).unwrap(), ml);

        if max_lines == 0 || cap == 0 {
            assert_eq!(ml.text(), "");
        } else if total_lines <= max_lines && sample.len() <= cap {
            assert!(!ml.was_truncated());
            assert_eq!(ml.text(), sample);
        } else if bytes.get(ml.text().len()) == Some(&b'\n') {
            assert!(
                !ml.text().ends_with('\r'),
                "clamp_str_max_lines left orphan CR"
            );
        }

        for suffix in [0_usize, 1, 3, 7, usize::MAX] {
            let ms = clamp_str_max_lines_for_suffix(sample, max_lines, cap, suffix);
            assert_borrowed_prefix(sample, ms.text(), "clamp_str_max_lines_for_suffix");
            assert_eq!(
                clamp_utf8_max_lines_for_suffix(bytes, max_lines, cap, suffix),
                Ok(ms)
            );
            assert!(ml.text().starts_with(ms.text()));
            if ml.was_truncated() {
                let reserved = cap.saturating_sub(suffix);
                assert_eq!(ms, clamp_str_max_lines(sample, max_lines, reserved));
                assert!(ms.was_truncated() && ms.text().len() <= reserved);
            } else {
                assert_eq!(ms, ml, "a whole input must not reserve suffix room");
            }
        }
    }
}

fn verify_preview_words_invariants(sample: &str, cap: usize) {
    let bytes = sample.as_bytes();
    let words = clamp_str_words(sample, cap);
    assert_borrowed_prefix(sample, words.text(), "clamp_str_words");
    assert_eq!(words.original_len(), sample.len());
    assert_eq!(words.dropped_bytes(), sample.len() - words.text().len());
    assert_eq!(words.was_truncated(), words.text().len() < sample.len());
    assert!(words.text().len() <= cap);
    assert_eq!(clamp_utf8_words(bytes, cap).unwrap(), words);

    if sample.len() <= cap {
        assert!(!words.was_truncated());
        assert_eq!(words.text(), sample);
        return;
    }

    let limit = floor_char_boundary(sample, cap);
    assert!(words.text().len() <= limit);
    let end = words.text().len();
    if end < limit {
        assert!(
            !words.text().is_empty(),
            "word backoff should fall back to limit rather than empty"
        );
        assert!(
            !words
                .text()
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace),
            "word backoff must trim trailing whitespace"
        );
        assert!(
            sample[end..]
                .chars()
                .next()
                .is_some_and(char::is_whitespace),
            "word backoff must stop immediately before whitespace"
        );
        let trimmed_lead = sample[end..limit].trim_start();
        if !trimmed_lead.is_empty() {
            assert!(
                !trimmed_lead.chars().any(char::is_whitespace),
                "word clamp missed a later word boundary inside limit"
            );
            assert!(
                !sample[limit..]
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace),
                "word ending right at limit should have been retained"
            );
        }
    }
}

#[test]
fn preview_line_and_word_clamping_invariants() {
    let mut corpus = build_valid_corpus(0x57AF_0074, 160, 40);
    corpus.extend([
        "alpha\nbeta\ngamma".to_owned(),
        "alpha\r\nbeta\r\ngamma\r\n".to_owned(),
        "\nleading\nsecond".to_owned(),
        "\r\nleading_crlf\r\nsecond".to_owned(),
        "café\u{00A0}latte\u{3000}espresso\tmocha\nend".to_owned(),
        "   leading_spaces_only_long_token".to_owned(),
        "single-unbroken-café-🦀-token".to_owned(),
    ]);
    let mut rng = SplitMix64::new(0x57AF_0075);
    let suffixes = [0_usize, 1, 3, 4, 10, usize::MAX];

    for sample in &corpus {
        let caps = build_caps(sample.len(), &mut rng);
        let bytes = sample.as_bytes();
        let total_lines = sample.lines().count();

        for &cap in &caps {
            verify_preview_lines_invariants(sample, cap, total_lines);
            verify_preview_words_invariants(sample, cap);

            for &suffix in &suffixes {
                let ls = clamp_str_lines_for_suffix(sample, cap, suffix);
                let ws = clamp_str_words_for_suffix(sample, cap, suffix);
                assert_eq!(clamp_utf8_lines_for_suffix(bytes, cap, suffix).unwrap(), ls);
                assert_eq!(clamp_utf8_words_for_suffix(bytes, cap, suffix).unwrap(), ws);
                if sample.len() <= cap {
                    assert!(!ls.was_truncated());
                    assert_eq!(ls.text(), sample);
                    assert!(!ws.was_truncated());
                    assert_eq!(ws.text(), sample);
                } else {
                    let budget = cap.saturating_sub(suffix);
                    assert!(ls.was_truncated());
                    assert_eq!(ls.text(), clamp_str_lines(sample, budget).text());
                    assert!(ws.was_truncated());
                    assert_eq!(ws.text(), clamp_str_words(sample, budget).text());
                    if suffix <= cap {
                        assert!(ls.text().len() + suffix <= cap);
                        assert!(ws.text().len() + suffix <= cap);
                    }
                }
            }
        }
    }
}

fn verify_markdown_clamp_invariants(document: &str, cap: usize, suffix: usize) {
    let ctx = format!("markdown clamp, cap {cap}, suffix {suffix}, {document:?}");
    let piece = clamp_str_markdown_for_suffix(document, cap, suffix);
    let rendered = piece.to_string();

    assert_borrowed_prefix(document, piece.body(), &ctx);
    assert_eq!(piece.original_len(), document.len(), "{ctx}");
    assert_eq!(
        piece.dropped_bytes(),
        document.len() - piece.body().len(),
        "{ctx}"
    );
    assert_eq!(piece.was_truncated(), piece.dropped_bytes() > 0, "{ctx}");
    assert_eq!(piece.rendered_len(), rendered.len(), "{ctx}");
    assert_eq!(
        piece.closes_fence(),
        rendered.len() > piece.body().len(),
        "{ctx}"
    );
    assert!(rendered.starts_with(piece.body()), "{ctx}");
    if document.len() <= cap {
        assert_eq!(rendered, document, "{ctx}: an input that fits is unchanged");
    } else {
        let budget = cap.saturating_sub(suffix);
        assert!(piece.was_truncated(), "{ctx}");
        assert!(rendered.len() <= budget, "{ctx}");
        assert_eq!(piece, clamp_str_markdown(document, budget), "{ctx}");
    }
    assert_eq!(
        clamp_utf8_markdown_for_suffix(document.as_bytes(), cap, suffix),
        Ok(piece),
        "{ctx}"
    );
}

fn verify_markdown_chunk_invariants(document: &str, limit: usize) {
    let ctx = format!("markdown chunks, limit {limit}, {document:?}");
    let chunks = chunk_str_markdown(document, limit);
    assert_eq!(
        chunk_utf8_markdown(document.as_bytes(), limit).map(Iterator::collect::<Vec<_>>),
        chunks.clone().map(Iterator::collect::<Vec<_>>),
        "{ctx}"
    );
    let chunks: Vec<MarkdownChunk<'_>> = match chunks {
        Ok(chunks) => chunks.collect(),
        Err(MarkdownChunkError::ZeroLimit) => return assert_eq!(limit, 0, "{ctx}"),
        Err(MarkdownChunkError::LimitTooSmall {
            offset,
            required,
            limit: reported,
        }) => {
            assert_eq!(reported, limit, "{ctx}");
            assert!(limit < required && limit < document.len(), "{ctx}");
            assert!(document.is_char_boundary(offset), "{ctx}");
            return;
        }
        Err(MarkdownChunkError::InvalidUtf8(_)) => panic!("{ctx}: the input is valid"),
    };
    let mut rest = document;
    for chunk in &chunks {
        assert!(!chunk.body().is_empty(), "{ctx}");
        assert_eq!(chunk.offset(), document.len() - rest.len(), "{ctx}");
        assert_borrowed_prefix(rest, chunk.body(), &ctx);
        rest = &rest[chunk.body().len()..];

        let rendered = chunk.to_string();
        assert!(rendered.len() <= limit, "{ctx}: {rendered:?}");
        assert!(rendered.contains(chunk.body()), "{ctx}: {rendered:?}");
        let mut exact = vec![0; chunk.rendered_len()];
        assert_eq!(chunk.write_into(&mut exact), Some(rendered.len()), "{ctx}");
        assert_eq!(exact, rendered.as_bytes(), "{ctx}");
    }
    assert!(rest.is_empty(), "{ctx}: {rest:?} is missing");
}

#[test]
fn markdown_clamping_and_chunking_invariants() {
    let mut rng = SplitMix64::new(0x57AF_0A11);
    for sample in build_valid_corpus(0x57AF_0A12, 60, 48) {
        for document in [
            sample.clone(),
            format!("Intro.\n\n```text\n{sample}\n{sample}\n```\n\nEnd.\n"),
            format!("1. One\n\n   ~~~~\n   {sample}\n   {sample}\n   ~~~~\n\n> # {sample}\n"),
        ] {
            for cap in build_caps(document.len(), &mut rng) {
                verify_markdown_clamp_invariants(&document, cap, 0);
                verify_markdown_clamp_invariants(&document, cap, 1 + rng.next_usize(9));
                verify_markdown_chunk_invariants(&document, cap);
            }
        }
    }
}

fn verify_stream_encode_text_writers(sample: &str, cap: usize, fragmentations: &[Vec<&str>]) {
    let mut ref_json_buf = vec![0xCC_u8; cap];
    let ref_json = write_json_escaped_into(&mut ref_json_buf, sample);
    let ref_json_bytes = &ref_json_buf[..ref_json.written_bytes()];

    let mut ref_url_buf = vec![0xCC_u8; cap];
    let ref_url = write_percent_encoded_into(&mut ref_url_buf, sample);
    let ref_url_bytes = &ref_url_buf[..ref_url.written_bytes()];

    let mut ref_xml_buf = vec![0xCC_u8; cap];
    let ref_xml = write_xml_escaped_into(&mut ref_xml_buf, sample);
    let ref_xml_bytes = &ref_xml_buf[..ref_xml.written_bytes()];

    for frags in fragmentations {
        let mut buf = vec![0xAA_u8; cap];
        let mut w = BoundedJsonWriter::new(&mut buf);
        assert_eq!(w.capacity(), cap);
        for &frag in frags {
            w.write_str(frag).unwrap();
        }
        let r = w.finish();
        assert_eq!(r.text().as_bytes(), ref_json_bytes);
        assert_eq!(r.written_bytes(), ref_json.written_bytes());
        assert_eq!(r.retained_raw_bytes(), ref_json.raw_prefix_len());
        assert_eq!(r.raw_prefix_len(), ref_json.raw_prefix_len());
        assert_eq!(r.original_len(), ref_json.original_len());
        assert_eq!(r.dropped_bytes(), ref_json.dropped_bytes());
        assert_eq!(r.was_truncated(), ref_json.was_truncated());
        assert_eq!(<EncodedWriteResult<'_> as AsRef<str>>::as_ref(&r), r.text());
        assert_eq!(
            <EncodedWriteResult<'_> as AsRef<[u8]>>::as_ref(&r),
            ref_json_bytes
        );

        let mut buf = vec![0xAA_u8; cap];
        let mut w = BoundedUrlWriter::new(&mut buf);
        assert_eq!(w.capacity(), cap);
        for &frag in frags {
            w.write_str(frag).unwrap();
        }
        let r = w.finish();
        assert_eq!(r.text().as_bytes(), ref_url_bytes);
        assert_eq!(r.written_bytes(), ref_url.written_bytes());
        assert_eq!(r.retained_raw_bytes(), ref_url.raw_prefix_len());
        assert_eq!(r.raw_prefix_len(), ref_url.raw_prefix_len());
        assert_eq!(r.original_len(), ref_url.original_len());
        assert_eq!(r.dropped_bytes(), ref_url.dropped_bytes());
        assert_eq!(r.was_truncated(), ref_url.was_truncated());

        let mut buf = vec![0xAA_u8; cap];
        let mut w = BoundedXmlWriter::new(&mut buf);
        assert_eq!(w.capacity(), cap);
        for &frag in frags {
            w.write_str(frag).unwrap();
        }
        let r = w.finish();
        assert_eq!(r.text().as_bytes(), ref_xml_bytes);
        assert_eq!(r.written_bytes(), ref_xml.written_bytes());
        assert_eq!(r.retained_raw_bytes(), ref_xml.raw_prefix_len());
        assert_eq!(r.raw_prefix_len(), ref_xml.raw_prefix_len());
        assert_eq!(r.original_len(), ref_xml.original_len());
        assert_eq!(r.dropped_bytes(), ref_xml.dropped_bytes());
        assert_eq!(r.was_truncated(), ref_xml.was_truncated());
    }
}

/// Checks one suffixed result: the encoded prefix its `*_for_suffix` planner keeps, then
/// the suffix exactly when the planner truncated and the suffix fits.
fn assert_encoded_suffix_result(
    r: &EncodedWriteResult<'_>,
    sample: &str,
    cap: usize,
    suffix: &str,
    plan: (usize, bool),
    encode: fn(&str) -> String,
) {
    let (retained, truncated) = plan;
    let applied = truncated && !suffix.is_empty() && suffix.len() <= cap;
    let ctx = format!("sample={sample:?} cap={cap} suffix={suffix:?}");
    let expected = encode(&sample[..retained]) + if applied { suffix } else { "" };
    assert_eq!(r.text(), expected, "{ctx}");
    assert_eq!(r.written_bytes(), expected.len(), "{ctx}");
    assert!(r.written_bytes() <= cap, "{ctx}");
    assert_eq!(r.retained_raw_bytes(), retained, "{ctx}");
    assert_eq!(r.original_len(), sample.len(), "{ctx}");
    assert_eq!(r.was_truncated(), truncated, "{ctx}");
    assert_eq!(r.suffix_applied(), applied, "{ctx}");
}

fn verify_stream_encode_text_suffix_writers(
    sample: &str,
    cap: usize,
    fragmentations: &[Vec<&str>],
) {
    for suffix in ["...", "", "\u{2026}", ".........."] {
        let json = clamp_str_json_escaped_for_suffix(sample, cap, suffix.len());
        let json = (json.text().len(), json.was_truncated());
        let url = clamp_str_percent_encoded_for_suffix(sample, cap, suffix.len());
        let url = (url.text().len(), url.was_truncated());
        let xml = clamp_str_xml_escaped_for_suffix(sample, cap, suffix.len());
        let xml = (xml.text().len(), xml.was_truncated());

        for frags in fragmentations {
            let mut buf = vec![0xAA_u8; cap];
            let mut w = BoundedJsonWriter::with_suffix(&mut buf, suffix);
            for &frag in frags {
                w.write_str(frag).unwrap();
            }
            assert_encoded_suffix_result(&w.finish(), sample, cap, suffix, json, ref_json_escape);

            let mut w = BoundedUrlWriter::with_suffix(&mut buf, suffix);
            for &frag in frags {
                w.write_str(frag).unwrap();
            }
            assert_encoded_suffix_result(&w.finish(), sample, cap, suffix, url, ref_percent_encode);

            let mut w = BoundedXmlWriter::with_suffix(&mut buf, suffix);
            for &frag in frags {
                w.write_str(frag).unwrap();
            }
            assert_encoded_suffix_result(&w.finish(), sample, cap, suffix, xml, ref_xml_escape);
        }
    }
}

fn verify_stream_encode_cstr_writers(sample: &str, cap: usize, fragmentations: &[Vec<&str>]) {
    let mut ref_cstr_buf = vec![0xCC_u8; cap];
    let ref_cstr = write_cstr_prefix(&mut ref_cstr_buf, sample);
    let ref_cstr_bytes = &ref_cstr_buf[..ref_cstr.written_bytes()];

    let mut ref_san_buf = vec![0xCC_u8; cap];
    let ref_san = write_nul_sanitized(&mut ref_san_buf, sample, true);
    let ref_san_bytes = &ref_san_buf[..ref_san.written_bytes()];

    let ref_san_text = std::str::from_utf8(ref_san_bytes).expect("valid UTF-8");

    for frags in fragmentations {
        let mut buf = vec![0xAA_u8; cap];
        let mut w = BoundedCStrWriter::until_nul(&mut buf);
        assert_eq!(w.capacity(), cap);
        assert_eq!(w.payload_capacity(), cap.saturating_sub(1));
        for &frag in frags {
            w.write_str(frag).unwrap();
        }
        let r = w.finish();
        assert_eq!(r.text().as_bytes(), ref_cstr_bytes);
        assert_eq!(r.written_bytes(), ref_cstr.written_bytes());
        assert_eq!(r.retained_raw_bytes(), ref_cstr.written_bytes());
        assert_eq!(r.original_len(), ref_cstr.original_len());
        assert_eq!(r.dropped_bytes(), ref_cstr.dropped_bytes());
        assert_eq!(r.was_truncated(), ref_cstr.was_truncated());
        assert_eq!(r.nul_terminated(), ref_cstr.nul_terminated());
        assert_eq!(r.had_nul(), ref_cstr.truncated_at_nul());
        if cap > 0 {
            assert_eq!(
                r.bytes_with_nul(),
                &ref_cstr_buf[..=ref_cstr.written_bytes()]
            );
        } else {
            assert_eq!(r.bytes_with_nul(), &[]);
        }
        assert_eq!(<BoundedCStrResult<'_> as AsRef<str>>::as_ref(&r), r.text());
        assert_eq!(
            <BoundedCStrResult<'_> as AsRef<[u8]>>::as_ref(&r),
            ref_cstr_bytes
        );

        let mut buf = vec![0xAA_u8; cap];
        let mut w = BoundedCStrWriter::nul_sanitized(&mut buf);
        for &frag in frags {
            w.write_str(frag).unwrap();
        }
        let r = w.finish();
        assert_eq!(r.text().as_bytes(), ref_san_bytes);
        assert_eq!(r.written_bytes(), ref_san.written_bytes());
        assert_eq!(r.retained_raw_bytes(), ref_san.raw_prefix_len());
        assert_eq!(r.original_len(), ref_san.original_len());
        assert_eq!(r.dropped_bytes(), ref_san.dropped_bytes());
        assert_eq!(r.was_truncated(), ref_san.was_truncated());
        assert_eq!(r.nul_terminated(), ref_san.nul_terminated());
        assert_eq!(r.had_nul(), ref_san.had_nul());
        assert!(!r.suffix_applied());
        if cap > 0 {
            assert_eq!(r.bytes_with_nul(), &ref_san_buf[..=ref_san.written_bytes()]);
        } else {
            assert_eq!(r.bytes_with_nul(), &[]);
        }

        verify_stream_encode_cstr_suffix_writers(sample, cap, frags, &ref_san, ref_san_text);
    }
}

/// Suffix-reserving C-FFI writers match the single-shot suffix write (`until_nul`)
/// and the unsuffixed sanitized output backed off to the reserved boundary
/// (`nul_sanitized`) across one fragmentation.
fn verify_stream_encode_cstr_suffix_writers(
    sample: &str,
    cap: usize,
    frags: &[&str],
    ref_san: &NulSanitizedWriteResult,
    ref_san_text: &str,
) {
    // Suffix-reserving writers match the single-shot suffix write (until_nul) and
    // the unsuffixed output backed off to the reserved boundary (nul_sanitized).
    let payload_cap = cap.saturating_sub(1);
    for suffix in ["", "...", ".....", "\u{2026}"] {
        let mut ref_suf_buf = vec![0xCC_u8; cap];
        let ref_suf = write_cstr_prefix_for_suffix(&mut ref_suf_buf, sample, suffix);
        let mut buf = vec![0xAA_u8; cap];
        let mut w = BoundedCStrWriter::until_nul_with_suffix(&mut buf, suffix);
        for &frag in frags {
            w.write_str(frag).unwrap();
        }
        let r = w.finish();
        assert_eq!(
            r.text().as_bytes(),
            &ref_suf_buf[..ref_suf.written_bytes()],
            "until_nul_with_suffix mismatch sample={sample:?} cap={cap} suffix={suffix:?} chunks={frags:?}"
        );
        assert_eq!(r.written_bytes(), ref_suf.written_bytes());
        assert_eq!(r.retained_raw_bytes(), ref_suf.retained_prefix_bytes());
        assert_eq!(r.original_len(), ref_suf.original_len());
        assert_eq!(r.dropped_bytes(), ref_suf.dropped_bytes());
        assert_eq!(r.was_truncated(), ref_suf.was_truncated());
        assert_eq!(r.nul_terminated(), ref_suf.nul_terminated());
        assert_eq!(r.had_nul(), ref_suf.truncated_at_nul());
        assert_eq!(r.suffix_applied(), ref_suf.suffix_applied());
        if cap > 0 {
            assert_eq!(r.bytes_with_nul(), &ref_suf_buf[..=ref_suf.written_bytes()]);
        } else {
            assert_eq!(r.bytes_with_nul(), &[]);
        }

        let expect_suffix =
            ref_san.was_truncated() && !suffix.is_empty() && suffix.len() <= payload_cap;
        let retained = if ref_san.was_truncated() {
            &ref_san_text
                [..floor_char_boundary(ref_san_text, payload_cap.saturating_sub(suffix.len()))]
        } else {
            ref_san_text
        };
        let expected_text = format!("{retained}{}", if expect_suffix { suffix } else { "" });
        let expected_raw = if ref_san.was_truncated() {
            clamp_str_nul_sanitized(sample, retained.len()).text().len()
        } else {
            ref_san.raw_prefix_len()
        };
        let mut buf = vec![0xAA_u8; cap];
        let mut w = BoundedCStrWriter::nul_sanitized_with_suffix(&mut buf, suffix);
        for &frag in frags {
            w.write_str(frag).unwrap();
        }
        let r = w.finish();
        assert_eq!(
            r.text(),
            expected_text,
            "nul_sanitized_with_suffix mismatch sample={sample:?} cap={cap} suffix={suffix:?} chunks={frags:?}"
        );
        assert_eq!(r.written_bytes(), expected_text.len());
        assert_eq!(r.retained_raw_bytes(), expected_raw);
        assert_eq!(r.original_len(), ref_san.original_len());
        assert_eq!(r.dropped_bytes(), ref_san.original_len() - expected_raw);
        assert_eq!(r.was_truncated(), ref_san.was_truncated());
        assert_eq!(r.had_nul(), sample[..expected_raw].contains('\0'));
        assert_eq!(r.nul_terminated(), ref_san.nul_terminated());
        assert_eq!(r.suffix_applied(), expect_suffix);
        if cap > 0 {
            let mut expected_with_nul = expected_text.into_bytes();
            expected_with_nul.push(0);
            assert_eq!(r.bytes_with_nul(), expected_with_nul.as_slice());
        } else {
            assert_eq!(r.bytes_with_nul(), &[]);
        }
    }
}

#[test]
fn stream_encode_writers_match_single_shot_across_arbitrary_splits() {
    let corpus = build_valid_corpus(0x57AF_0078, 110, 32);
    let mut rng = SplitMix64::new(0x57AF_0079);

    for sample in &corpus {
        let fragmentations = build_str_fragments(sample, &mut rng);
        let max_budget = percent_encoded_len(sample).min(256);
        let caps = build_caps(max_budget, &mut rng);

        for &cap in &caps {
            if cap > 256 {
                continue;
            }
            verify_stream_encode_text_writers(sample, cap, &fragmentations);
            verify_stream_encode_text_suffix_writers(sample, cap, &fragmentations);
            verify_stream_encode_cstr_writers(sample, cap, &fragmentations);
        }
    }
}

// ============================================================================
// 4. Exact `core::str::from_utf8` Error Parity Across Every `*_utf8*` API
// ============================================================================

fn assert_preview_utf8_rejects(input: &[u8], cap: usize, suffix: usize, expected: Utf8Error) {
    assert_utf8_error_parity("clamp_utf8_lines", clamp_utf8_lines(input, cap), expected);
    assert_utf8_error_parity(
        "clamp_utf8_lines_for_suffix",
        clamp_utf8_lines_for_suffix(input, cap, suffix),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_max_lines(0)",
        clamp_utf8_max_lines(input, 0, cap),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_max_lines(3)",
        clamp_utf8_max_lines(input, 3, cap),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_max_lines_for_suffix",
        clamp_utf8_max_lines_for_suffix(input, 3, cap, suffix),
        expected,
    );
    assert_utf8_error_parity("clamp_utf8_words", clamp_utf8_words(input, cap), expected);
    assert_utf8_error_parity(
        "clamp_utf8_words_for_suffix",
        clamp_utf8_words_for_suffix(input, cap, suffix),
        expected,
    );
}

fn assert_chunk_utf8_rejects(input: &[u8], cap: usize, expected: Utf8Error) {
    let markdown = chunk_utf8_markdown(input, cap).unwrap_err();
    if cap == 0 {
        assert_eq!(chunk_utf8(input, 0).unwrap_err(), ChunkError::ZeroLimit);
        assert_eq!(markdown, MarkdownChunkError::ZeroLimit);
    } else {
        match chunk_utf8(input, cap).unwrap_err() {
            ChunkError::InvalidUtf8(err) => assert_eq!(err, expected),
            other => panic!("chunk_utf8: expected InvalidUtf8({expected:?}), got {other:?}"),
        }
        assert_eq!(markdown, MarkdownChunkError::InvalidUtf8(expected));
    }
}

fn check_all_utf8_clamping_entrypoints_reject(input: &[u8], cap: usize, suffix: usize) {
    let expected = std::str::from_utf8(input).expect_err("input must be invalid UTF-8");

    assert_utf8_error_parity("truncate_utf8", truncate_utf8(input, cap), expected);
    assert_utf8_error_parity(
        "clamp_utf8_for_suffix",
        clamp_utf8_for_suffix(input, cap, suffix),
        expected,
    );
    assert_utf8_error_parity("clamp_utf8_chars", clamp_utf8_chars(input, cap), expected);
    assert_utf8_error_parity(
        "clamp_utf8_chars_for_suffix",
        clamp_utf8_chars_for_suffix(input, cap, suffix),
        expected,
    );
    assert_utf8_error_parity("clamp_utf8_utf16", clamp_utf8_utf16(input, cap), expected);
    assert_utf8_error_parity(
        "clamp_utf8_utf16_for_suffix",
        clamp_utf8_utf16_for_suffix(input, cap, suffix),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_json_escaped",
        clamp_utf8_json_escaped(input, cap),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_json_escaped_for_suffix",
        clamp_utf8_json_escaped_for_suffix(input, cap, suffix),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_percent_encoded",
        clamp_utf8_percent_encoded(input, cap),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_percent_encoded_for_suffix",
        clamp_utf8_percent_encoded_for_suffix(input, cap, suffix),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_xml_escaped",
        clamp_utf8_xml_escaped(input, cap),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_xml_escaped_for_suffix",
        clamp_utf8_xml_escaped_for_suffix(input, cap, suffix),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_until_nul",
        clamp_utf8_until_nul(input, cap),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_nul_sanitized",
        clamp_utf8_nul_sanitized(input, cap),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_nul_sanitized_for_suffix",
        clamp_utf8_nul_sanitized_for_suffix(input, cap, suffix),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_csv_field",
        clamp_utf8_csv_field(input, cap),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_csv_field_for_suffix",
        clamp_utf8_csv_field_for_suffix(input, cap, suffix),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_markdown",
        clamp_utf8_markdown(input, cap),
        expected,
    );
    assert_utf8_error_parity(
        "clamp_utf8_markdown_for_suffix",
        clamp_utf8_markdown_for_suffix(input, cap, suffix),
        expected,
    );
    assert_preview_utf8_rejects(input, cap, suffix, expected);
    assert_chunk_utf8_rejects(input, cap, expected);
}

#[test]
fn all_utf8_entrypoints_match_core_from_utf8_errors_adversarially() {
    let mut rng = SplitMix64::new(0x57AF_0010);

    // Every invalid pattern at start, mid (including after '\0'), and EOF.
    for &bad in INVALID_UTF8_PATTERNS {
        for (prefix, tail) in [
            ("", ""),
            ("a", ""),
            ("café\0", "tail"),
            ("🦀&\"%", "日本語\0end"),
        ] {
            let mut bytes = Vec::with_capacity(prefix.len() + bad.len() + tail.len());
            bytes.extend_from_slice(prefix.as_bytes());
            bytes.extend_from_slice(bad);
            bytes.extend_from_slice(tail.as_bytes());

            let err_pos = prefix.len();
            let caps = [
                0,
                err_pos.saturating_sub(2),
                err_pos.saturating_sub(1),
                err_pos,
                err_pos + 1,
                bytes.len(),
                usize::MAX,
            ];
            for cap in caps {
                check_all_utf8_clamping_entrypoints_reject(&bytes, cap, 3);
            }
        }
    }

    // Randomized adversarial injections across varying prefix/tail sizes (incl. >64B SIMD loops).
    for _ in 0..160 {
        let prefix = rng.gen_adversarial_string(24);
        let tail = if rng.next_usize(4) == 0 {
            String::new()
        } else {
            rng.gen_adversarial_string(24)
        };
        let bad = rng.choose(INVALID_UTF8_PATTERNS);
        let mut bytes = Vec::with_capacity(prefix.len() + bad.len() + tail.len());
        bytes.extend_from_slice(prefix.as_bytes());
        bytes.extend_from_slice(bad);
        bytes.extend_from_slice(tail.as_bytes());

        let err_pos = prefix.len();
        let suffix = rng.next_usize(10);
        for cap in [
            0,
            err_pos.saturating_sub(1),
            err_pos,
            err_pos + 2,
            usize::MAX,
        ] {
            check_all_utf8_clamping_entrypoints_reject(&bytes, cap, suffix);
        }
    }

    // Large buffers crossing the 2 KiB SIMD checkpoint stride and 64 KiB prefix-first threshold.
    for (prefix_len, tail_len) in [(17, 2200), (2100, 31), (128, 66_000), (66_000, 17)] {
        let mut bytes = vec![b'a'; prefix_len + tail_len + 4];
        // Sprinkle valid multi-byte scalars so non-ASCII SIMD validator runs too.
        bytes[0..4].copy_from_slice("🦀".as_bytes());
        let bad_offset = prefix_len + 4;
        bytes[bad_offset..bad_offset + 3].copy_from_slice(b"\xED\xA0\x80");

        for cap in [
            0,
            3,
            64,
            bad_offset.saturating_sub(1),
            bad_offset,
            bad_offset + 5,
        ] {
            check_all_utf8_clamping_entrypoints_reject(&bytes, cap, 3);
        }
    }
}

// ============================================================================
// 5. Lossless Chunking & Streaming Equivalence
// ============================================================================

fn verify_stream_chunker_schedule(
    input: &str,
    cap: usize,
    schedule: &[(usize, usize)],
    expected_chunks: &[&str],
    flush_every: usize,
) {
    let bytes = input.as_bytes();
    let mut storage = vec![0_u8; cap];
    let mut chunker = StreamChunker::new(&mut storage).expect("cap >= 4");
    assert_eq!(chunker.max_bytes(), cap);

    let mut delivered = Vec::new();
    for (step_idx, &(start, end)) in schedule.iter().enumerate() {
        chunker
            .push(&bytes[start..end], |chunk| {
                assert!(!chunk.is_empty() && chunk.len() <= cap);
                delivered.push(chunk.to_owned());
            })
            .expect("valid UTF-8");
        if flush_every > 0 && (step_idx + 1) % flush_every == 0 {
            chunker
                .flush(|chunk| {
                    assert!(!chunk.is_empty() && chunk.len() <= cap);
                    delivered.push(chunk.to_owned());
                })
                .expect("valid flush");
        }
    }
    chunker
        .finish(|chunk| {
            assert!(!chunk.is_empty() && chunk.len() <= cap);
            delivered.push(chunk.to_owned());
        })
        .expect("valid finish");

    let reassembled: String = delivered.iter().map(String::as_str).collect();
    assert_eq!(reassembled, input, "lossless reassembly mismatch");
    if flush_every == 0 {
        let delivered_refs: Vec<&str> = delivered.iter().map(String::as_str).collect();
        assert_eq!(delivered_refs, expected_chunks);
    }

    // Post-finish calls stay closed and recover() returns None.
    assert_eq!(chunker.recover(), None);
    assert_eq!(
        chunker.push(b"x", |_| panic!("no emit after finish")),
        Err(StreamChunkError::Finished)
    );
    assert_eq!(
        chunker.flush(|_| panic!("no emit after finish")),
        Err(StreamChunkError::Finished)
    );
    assert_eq!(
        chunker.finish(|_| panic!("no emit after finish")),
        Err(StreamChunkError::Finished)
    );
}

#[cfg(feature = "std")]
fn verify_chunk_writer_schedule(
    input: &str,
    cap: usize,
    schedule: &[(usize, usize)],
    expected_chunks: &[&str],
    flush_every: usize,
) {
    let bytes = input.as_bytes();
    let mut storage = vec![0_u8; cap];
    let mut delivered = Vec::new();
    let mut writer = ChunkWriter::new(&mut storage, |chunk| {
        assert!(!chunk.is_empty() && chunk.len() <= cap);
        delivered.push(chunk.to_owned());
        Ok(())
    })
    .expect("cap >= 4");
    assert_eq!(writer.max_bytes(), cap);

    for (step_idx, &(start, end)) in schedule.iter().enumerate() {
        let slice = &bytes[start..end];
        let written = writer.write(slice).expect("valid write");
        assert_eq!(written, slice.len());
        if flush_every > 0 && (step_idx + 1) % flush_every == 0 {
            writer.flush().expect("valid flush");
        }
    }
    writer.finish().expect("valid finish");

    assert_eq!(writer.recover(), None);
    for err in [
        writer.write(b"x").unwrap_err(),
        writer.flush().unwrap_err(),
        writer.finish().unwrap_err(),
    ] {
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert_eq!(
            err.get_ref()
                .and_then(|e| e.downcast_ref::<StreamChunkError>()),
            Some(&StreamChunkError::Finished)
        );
    }
    let _ = writer.into_inner();

    let reassembled: String = delivered.iter().map(String::as_str).collect();
    assert_eq!(
        reassembled, input,
        "ChunkWriter lossless reassembly mismatch"
    );
    if flush_every == 0 {
        let delivered_refs: Vec<&str> = delivered.iter().map(String::as_str).collect();
        assert_eq!(delivered_refs, expected_chunks);
    }
}

#[cfg(feature = "std")]
struct ScheduledReader<'a> {
    data: &'a [u8],
    schedule: Vec<(usize, usize)>,
    idx: usize,
    interrupt_every: usize,
    calls: usize,
}

#[cfg(feature = "std")]
impl<'a> ScheduledReader<'a> {
    fn new(data: &'a [u8], schedule: Vec<(usize, usize)>, interrupt_every: usize) -> Self {
        Self {
            data,
            schedule,
            idx: 0,
            interrupt_every,
            calls: 0,
        }
    }
}

#[cfg(feature = "std")]
impl Read for ScheduledReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.calls += 1;
        if self.interrupt_every > 0 && self.calls % self.interrupt_every == 0 {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "retry"));
        }
        while self.idx < self.schedule.len() {
            let (start, end) = self.schedule[self.idx];
            if start == end {
                // Skip zero-length entries because `Read::read` returning 0 signals EOF.
                self.idx += 1;
                continue;
            }
            let avail = end - start;
            let take = avail.min(buf.len());
            buf[..take].copy_from_slice(&self.data[start..start + take]);
            if take == avail {
                self.idx += 1;
            } else {
                self.schedule[self.idx] = (start + take, end);
            }
            return Ok(take);
        }
        Ok(0)
    }
}

#[test]
fn chunking_lossless_equivalence() {
    // Rejects zero limit and buffer < 4 upfront.
    assert_eq!(chunk_str("", 0).unwrap_err(), ChunkError::ZeroLimit);
    assert_eq!(chunk_utf8(b"", 0).unwrap_err(), ChunkError::ZeroLimit);
    for small in 0..4 {
        let mut buf = [0_u8; 4];
        assert_eq!(
            StreamChunker::new(&mut buf[..small]).unwrap_err(),
            StreamChunkError::BufferTooSmall { provided: small }
        );
    }

    let corpus = build_valid_corpus(0x57AF_0020, 90, 32);
    let mut rng = SplitMix64::new(0x57AF_0021);

    for sample in &corpus {
        let bytes = sample.as_bytes();

        // Small limits 1..=3: either CharacterTooWide on first oversized scalar, or lossless tight chunks.
        for small_cap in 1..=3_usize {
            let first_too_wide = sample
                .char_indices()
                .find(|&(_, ch)| ch.len_utf8() > small_cap);
            if let Some((offset, ch)) = first_too_wide {
                let expected = ChunkError::CharacterTooWide {
                    offset,
                    required: ch.len_utf8(),
                    limit: small_cap,
                };
                assert_eq!(chunk_str(sample, small_cap).unwrap_err(), expected);
                assert_eq!(chunk_utf8(bytes, small_cap).unwrap_err(), expected);
            } else {
                let c_str: Vec<&str> = chunk_str(sample, small_cap).unwrap().collect();
                let c_u8: Vec<&str> = chunk_utf8(bytes, small_cap).unwrap().collect();
                assert_eq!(c_str, c_u8);
                assert_eq!(c_str.concat(), *sample);
                assert!(c_str.iter().all(|c| !c.is_empty() && c.len() <= small_cap));
            }
        }

        let schedules = build_split_schedules(bytes.len(), &mut rng);

        // Chunker & ChunkWriter equivalence for caps >= 4.
        for cap in [4_usize, 5, 7, 16, bytes.len().max(4)] {
            let expected_chunks: Vec<&str> = chunk_str(sample, cap).unwrap().collect();
            let utf8_chunks: Vec<&str> = chunk_utf8(bytes, cap).unwrap().collect();
            assert_eq!(expected_chunks, utf8_chunks);
            assert_eq!(expected_chunks.concat(), *sample);

            for (idx, sched) in schedules.iter().enumerate() {
                verify_stream_chunker_schedule(sample, cap, sched, &expected_chunks, 0);
                if idx % 3 == 0 {
                    verify_stream_chunker_schedule(sample, cap, sched, &expected_chunks, 2);
                }
                #[cfg(feature = "std")]
                {
                    verify_chunk_writer_schedule(sample, cap, sched, &expected_chunks, 0);
                    if idx % 3 == 0 {
                        verify_chunk_writer_schedule(sample, cap, sched, &expected_chunks, 2);
                    }
                }
            }
        }

        #[cfg(feature = "std")]
        {
            // Verify io::copy into ChunkWriter across fragmented Interrupted reads.
            let mut copy_buf = [0_u8; 7];
            let mut copied_chunks = Vec::new();
            let mut writer = ChunkWriter::new(&mut copy_buf, |chunk| {
                copied_chunks.push(chunk.to_owned());
                Ok(())
            })
            .unwrap();
            let mut reader = ScheduledReader::new(bytes, schedules[1].clone(), 4);
            let copied = io::copy(&mut reader, &mut writer).expect("io::copy valid UTF-8");
            assert_eq!(
                copied,
                u64::try_from(bytes.len()).expect("usize fits in u64")
            );
            writer.finish().unwrap();
            let _ = writer.into_inner();
            let expected_7: Vec<&str> = chunk_str(sample, 7).unwrap().collect();
            let actual_7: Vec<&str> = copied_chunks.iter().map(String::as_str).collect();
            assert_eq!(actual_7, expected_7);
        }
    }
}

fn verify_suffix_clamper_schedule(sample: &str, cap: usize, sched: &[(usize, usize)]) {
    for suffix in ["", "...", "\u{2026}", ".........."] {
        let expected = clamp_str_for_suffix(sample, cap, suffix.len());
        let applied = expected.was_truncated() && !suffix.is_empty() && suffix.len() <= cap;
        let mut storage = vec![0_u8; cap];
        let mut clamper = StreamClamper::with_suffix(&mut storage, suffix);
        for &(start, end) in sched {
            clamper
                .push(&sample.as_bytes()[start..end])
                .expect("valid UTF-8");
        }
        let streamed = clamper.finish().expect("valid finish");
        let (prefix, tail) = streamed.text().split_at(streamed.retained_prefix_bytes());
        assert_eq!(prefix, expected.text());
        assert_eq!(tail, if applied { suffix } else { "" });
        assert!(streamed.text().len() <= cap);
        assert_eq!(streamed.was_truncated(), expected.was_truncated());
        assert_eq!(streamed.suffix_applied(), applied);
        assert_eq!(
            streamed.dropped_bytes(),
            u64::try_from(expected.dropped_bytes()).expect("usize fits in u64")
        );
    }
}

#[test]
fn streaming_clamper_and_validator_equivalence() {
    let corpus = build_valid_corpus(0x57AF_0025, 90, 32);
    let mut rng = SplitMix64::new(0x57AF_0026);

    for sample in &corpus {
        let bytes = sample.as_bytes();
        let schedules = build_split_schedules(bytes.len(), &mut rng);

        let clamp_caps = [
            0_usize,
            1,
            2,
            3,
            4,
            7,
            bytes.len() / 2,
            bytes.len(),
            bytes.len() + 3,
        ];
        for cap in clamp_caps {
            let expected = truncate_utf8(bytes, cap).expect("valid UTF-8");
            for sched in &schedules {
                let mut validator = Utf8StreamValidator::new();
                let mut storage = vec![0_u8; cap];
                let mut clamper = StreamClamper::new(&mut storage);
                assert_eq!(clamper.max_bytes(), cap);

                let mut fed = 0_u64;
                for &(start, end) in sched {
                    let slice = &bytes[start..end];
                    validator.push(slice).expect("valid UTF-8");
                    clamper.push(slice).expect("valid UTF-8");
                    fed += u64::try_from(slice.len()).expect("usize fits in u64");
                    assert_eq!(validator.total_bytes(), fed);
                    assert_eq!(clamper.total_bytes(), fed);
                }
                assert_eq!(
                    validator.finish().expect("valid finish"),
                    u64::try_from(bytes.len()).expect("usize fits in u64")
                );
                let streamed = clamper.finish().expect("valid finish");
                assert_eq!(streamed.text(), expected.text());
                assert_eq!(
                    streamed.original_len(),
                    u64::try_from(expected.original_len()).expect("usize fits in u64")
                );
                assert_eq!(streamed.was_truncated(), expected.was_truncated());
                assert_eq!(
                    streamed.dropped_bytes(),
                    u64::try_from(expected.dropped_bytes()).expect("usize fits in u64")
                );
                verify_suffix_clamper_schedule(sample, cap, sched);
            }

            #[cfg(feature = "std")]
            {
                for sched in [
                    schedules[0].clone(),
                    schedules[2].clone(),
                    schedules[schedules.len() - 1].clone(),
                ] {
                    let reader = ScheduledReader::new(bytes, sched, 4);
                    let owned = clamp_reader(reader, cap, None).expect("valid clamp_reader");
                    assert_eq!(owned.text(), expected.text());
                    assert_eq!(
                        owned.original_len(),
                        u64::try_from(expected.original_len()).expect("usize fits in u64")
                    );
                    assert_eq!(owned.was_truncated(), expected.was_truncated());
                    assert_eq!(
                        owned.dropped_bytes(),
                        u64::try_from(expected.dropped_bytes()).expect("usize fits in u64")
                    );
                }
                let exact_limit = u64::try_from(bytes.len()).expect("usize fits in u64");
                let reader = ScheduledReader::new(bytes, schedules[1].clone(), 5);
                let bounded =
                    clamp_reader(reader, cap, Some(exact_limit)).expect("exact limit must succeed");
                assert_eq!(bounded.text(), expected.text());
                assert_eq!(bounded.original_len(), exact_limit);
            }
        }

        #[cfg(feature = "std")]
        {
            let full = read_utf8_stream(
                ScheduledReader::new(bytes, schedules[schedules.len() - 1].clone(), 3),
                bytes.len(),
            )
            .expect("exact max_input_bytes must succeed");
            assert_eq!(full, *sample);

            if !bytes.is_empty() {
                let err = read_utf8_stream(
                    ScheduledReader::new(bytes, schedules[0].clone(), 3),
                    bytes.len() - 1,
                )
                .unwrap_err();
                assert!(matches!(
                    err,
                    StreamReadError::InputLimitExceeded { max_input_bytes }
                        if max_input_bytes == u64::try_from(bytes.len() - 1).expect("usize fits in u64")
                ));
            }
        }
    }
}

fn build_invalid_stream_corpus(seed: u64, random_count: usize) -> Vec<Vec<u8>> {
    let mut rng = SplitMix64::new(seed);
    let mut cases = Vec::new();

    for &bad in INVALID_UTF8_PATTERNS {
        cases.push(bad.to_vec());
        for (prefix, tail) in [("café", ""), ("abc🦀def", "ghi"), ("a€b", "\0tail")] {
            let mut v = Vec::with_capacity(prefix.len() + bad.len() + tail.len());
            v.extend_from_slice(prefix.as_bytes());
            v.extend_from_slice(bad);
            v.extend_from_slice(tail.as_bytes());
            cases.push(v);
        }
    }

    for _ in 0..random_count {
        let prefix = rng.gen_adversarial_string(16);
        let tail = if rng.next_usize(3) == 0 {
            String::new()
        } else {
            rng.gen_adversarial_string(12)
        };
        let bad = rng.choose(INVALID_UTF8_PATTERNS);
        let mut v = Vec::with_capacity(prefix.len() + bad.len() + tail.len());
        v.extend_from_slice(prefix.as_bytes());
        v.extend_from_slice(bad);
        v.extend_from_slice(tail.as_bytes());
        cases.push(v);
    }

    cases
}

#[test]
fn utf8_stream_validator_and_clamper_error_parity_and_fail_closed() {
    let cases = build_invalid_stream_corpus(0x57AF_0030, 120);
    let mut rng = SplitMix64::new(0x57AF_0031);

    for bytes in &cases {
        let expected = std::str::from_utf8(bytes).expect_err("must be invalid UTF-8");
        let schedules = build_split_schedules(bytes.len(), &mut rng);

        for sched in &schedules {
            let mut validator = Utf8StreamValidator::new();
            let mut buf = [0_u8; 8];
            let mut clamper = StreamClamper::new(&mut buf);

            let mut val_err = None;
            let mut clamp_err = None;
            for &(start, end) in sched {
                let slice = &bytes[start..end];
                if val_err.is_none() {
                    if let Err(err) = validator.push(slice) {
                        val_err = Some(err);
                    }
                }
                if clamp_err.is_none() {
                    if let Err(err) = clamper.push(slice) {
                        clamp_err = Some(err);
                    }
                }
            }

            if let Some(err) = val_err {
                assert_stream_err_matches("validator push", err, expected);
                // Fail-closed latching across empty, valid, and invalid subsequent pushes + finish.
                assert_eq!(validator.push(b""), Err(err));
                assert_eq!(validator.push(b"valid ascii"), Err(err));
                assert_eq!(validator.push(b"\xff"), Err(err));
                assert_eq!(validator.finish(), Err(err));
            } else {
                let err = validator.finish().expect_err("incomplete EOF must fail");
                assert_stream_err_matches("validator finish", err, expected);
            }

            if let Some(err) = clamp_err {
                assert_stream_err_matches("clamper push", err, expected);
                assert_eq!(clamper.push(b""), Err(err));
                assert_eq!(clamper.push(b"valid"), Err(err));
                assert_eq!(clamper.finish(), Err(err));
            } else {
                let err = clamper.finish().expect_err("incomplete EOF must fail");
                assert_stream_err_matches("clamper finish", err, expected);
            }
        }

        #[cfg(feature = "std")]
        {
            let reader = ScheduledReader::new(bytes, schedules[0].clone(), 5);
            match clamp_reader(reader, 16, None).unwrap_err() {
                StreamReadError::InvalidUtf8(err) => {
                    assert_stream_err_matches("clamp_reader", err, expected);
                }
                other => panic!("expected InvalidUtf8 from clamp_reader, got {other:?}"),
            }
        }
    }
}

#[test]
fn stream_chunker_invalid_utf8_recovery_and_fail_closed() {
    let cases = build_invalid_stream_corpus(0x57AF_0040, 100);
    let mut rng = SplitMix64::new(0x57AF_0041);

    for bytes in &cases {
        let expected = std::str::from_utf8(bytes).expect_err("must be invalid UTF-8");
        let expected_prefix =
            std::str::from_utf8(&bytes[..expected.valid_up_to()]).expect("valid prefix");
        let schedules = build_split_schedules(bytes.len(), &mut rng);

        for cap in [4_usize, 5, 7, 16] {
            for (idx, sched) in schedules.iter().enumerate() {
                let mut storage = vec![0_u8; cap];
                let mut chunker = StreamChunker::new(&mut storage).unwrap();
                let mut delivered = String::new();
                let mut latched_err = None;

                for (step, &(start, end)) in sched.iter().enumerate() {
                    if let Err(err) = chunker.push(&bytes[start..end], |chunk| {
                        assert!(!chunk.is_empty() && chunk.len() <= cap);
                        delivered.push_str(chunk);
                    }) {
                        latched_err = Some(err);
                        break;
                    }
                    if idx % 3 == 0 && step % 2 == 1 {
                        chunker
                            .flush(|chunk| {
                                assert!(!chunk.is_empty() && chunk.len() <= cap);
                                delivered.push_str(chunk);
                            })
                            .expect("flush before error");
                    }
                }

                let err = match latched_err {
                    Some(err) => err,
                    None => chunker
                        .finish(|chunk| {
                            assert!(!chunk.is_empty() && chunk.len() <= cap);
                            delivered.push_str(chunk);
                        })
                        .expect_err("incomplete EOF must fail finish"),
                };

                let StreamChunkError::InvalidUtf8(stream_err) = err else {
                    panic!("expected InvalidUtf8, got {err:?}");
                };
                assert_stream_err_matches("StreamChunker", stream_err, expected);

                // Recovery invariant: delivered + recover() == exact valid prefix before error.
                let recovered = chunker.recover().unwrap_or("").to_owned();
                assert_eq!(
                    format!("{delivered}{recovered}"),
                    expected_prefix,
                    "StreamChunker recovery mismatch (cap={cap})"
                );
                // Second recover() must return None.
                assert_eq!(chunker.recover(), None);

                // Fail-closed latching across push, flush, finish, and subsequent recover().
                assert_eq!(
                    chunker.push(b"", |_| panic!("no emit after error")),
                    Err(err)
                );
                assert_eq!(
                    chunker.push(b"abc", |_| panic!("no emit after error")),
                    Err(err)
                );
                assert_eq!(chunker.flush(|_| panic!("no emit after error")), Err(err));
                assert_eq!(chunker.finish(|_| panic!("no emit after error")), Err(err));
                assert_eq!(chunker.recover(), None);
            }
        }
    }
}

#[cfg(feature = "std")]
#[test]
fn std_chunk_writer_invalid_utf8_recovery_and_sink_latching() {
    let cases = build_invalid_stream_corpus(0x57AF_0050, 80);
    let mut rng = SplitMix64::new(0x57AF_0051);

    for bytes in &cases {
        let expected = std::str::from_utf8(bytes).expect_err("must be invalid UTF-8");
        let expected_prefix =
            std::str::from_utf8(&bytes[..expected.valid_up_to()]).expect("valid prefix");
        let schedules = build_split_schedules(bytes.len(), &mut rng);

        for cap in [4_usize, 7, 16] {
            for sched in schedules.iter().take(4) {
                let mut storage = vec![0_u8; cap];
                let mut delivered = String::new();
                let failed = Cell::new(false);
                let sink_calls_after_err = Cell::new(0_usize);

                let mut writer = ChunkWriter::new(&mut storage, |chunk| {
                    if failed.get() {
                        sink_calls_after_err.set(sink_calls_after_err.get() + 1);
                    }
                    assert!(!chunk.is_empty() && chunk.len() <= cap);
                    delivered.push_str(chunk);
                    Ok(())
                })
                .unwrap();

                let mut first_io_err = None;
                for &(start, end) in sched {
                    if let Err(err) = writer.write(&bytes[start..end]) {
                        first_io_err = Some(err);
                        break;
                    }
                }
                let io_err = match first_io_err {
                    Some(err) => err,
                    None => writer
                        .finish()
                        .expect_err("incomplete EOF must fail ChunkWriter::finish"),
                };
                failed.set(true);

                assert_eq!(io_err.kind(), io::ErrorKind::InvalidData);
                let stream_err = io_err
                    .get_ref()
                    .and_then(|e| e.downcast_ref::<StreamUtf8Error>())
                    .copied()
                    .expect("InvalidData wraps StreamUtf8Error");
                assert_stream_err_matches("ChunkWriter", stream_err, expected);

                let recovered = writer.recover().unwrap_or("").to_owned();
                assert_eq!(writer.recover(), None);

                for follow_up in [
                    writer.write(b"").map(|_| ()),
                    writer.write(b"abc").map(|_| ()),
                    writer.flush(),
                    writer.finish(),
                ] {
                    let err = follow_up.expect_err("ChunkWriter must stay fail-closed");
                    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                    assert_eq!(
                        err.get_ref()
                            .and_then(|e| e.downcast_ref::<StreamUtf8Error>())
                            .copied(),
                        Some(stream_err)
                    );
                }
                assert_eq!(writer.recover(), None);
                let _ = writer.into_inner();

                assert_eq!(format!("{delivered}{recovered}"), expected_prefix);
                assert_eq!(sink_calls_after_err.get(), 0);
            }
        }
    }

    // Verify sink error (including Interrupted) latches without re-invoking sink or returning Interrupted.
    let mut storage = [0_u8; 4];
    let calls = Cell::new(0_usize);
    let mut writer = ChunkWriter::new(&mut storage, |_chunk| {
        calls.set(calls.get() + 1);
        Err(io::Error::new(io::ErrorKind::Interrupted, "sink retry"))
    })
    .unwrap();
    let err1 = writer.write(b"abcd").unwrap_err();
    assert_eq!(err1.kind(), io::ErrorKind::Interrupted);
    assert_eq!(calls.get(), 1);
    assert_eq!(writer.recover(), None);

    let err2 = writer.write(b"efgh").unwrap_err();
    assert_eq!(err2.kind(), io::ErrorKind::Other);
    assert_eq!(writer.flush().unwrap_err().kind(), io::ErrorKind::Other);
    assert_eq!(writer.finish().unwrap_err().kind(), io::ErrorKind::Other);
    assert_eq!(calls.get(), 1);
}

// ============================================================================
// 6. `BoundedWriter` Arbitrary-Fragmentation Equivalence
// ============================================================================

fn build_str_fragments<'a>(input: &'a str, rng: &mut SplitMix64) -> Vec<Vec<&'a str>> {
    let boundaries: Vec<usize> = input
        .char_indices()
        .map(|(i, _)| i)
        .chain(core::iter::once(input.len()))
        .collect();

    let mut fragmentations = Vec::new();

    // 1. Single-shot write with leading/trailing empty writes.
    fragmentations.push(vec!["", input, ""]);

    // 2. One scalar per write_str call with empty fragments interleaved.
    let mut per_scalar = vec![""];
    for pair in boundaries.windows(2) {
        per_scalar.push(&input[pair[0]..pair[1]]);
        per_scalar.push("");
    }
    fragmentations.push(per_scalar);

    // 3. Randomized scalar-aligned multi-fragment splits with empty fragments.
    let num_scalars = boundaries.len() - 1;
    for _ in 0..3 {
        let mut frags = Vec::new();
        let mut idx = 0_usize;
        while idx < num_scalars {
            if rng.next_bool() {
                frags.push("");
            }
            let max_take = (num_scalars - idx).min(6);
            let take = 1 + rng.next_usize(max_take);
            frags.push(&input[boundaries[idx]..boundaries[idx + take]]);
            idx += take;
        }
        frags.push("");
        fragmentations.push(frags);
    }

    fragmentations
}

#[test]
fn bounded_writer_matches_clamp_str_for_suffix_across_arbitrary_splits() {
    let corpus = build_valid_corpus(0x57AF_0060, 140, 36);
    let mut rng = SplitMix64::new(0x57AF_0061);
    let suffixes = ["", ".", "...", "…", "[trunc]", "🦀!"];

    for sample in &corpus {
        let fragmentations = build_str_fragments(sample, &mut rng);
        let caps = build_caps(sample.len(), &mut rng);

        for &cap in &caps {
            if cap > 512 {
                continue;
            }
            for &suffix in &suffixes {
                let plan = clamp_str_for_suffix(sample, cap, suffix.len());
                let exp_suffix_applied =
                    plan.was_truncated() && !suffix.is_empty() && suffix.len() <= cap;
                let exp_text = if exp_suffix_applied {
                    format!("{}{suffix}", plan.text())
                } else {
                    plan.text().to_owned()
                };

                for frags in &fragmentations {
                    let mut buf = vec![0x77_u8; cap];
                    let mut writer = if suffix.is_empty() {
                        BoundedWriter::new(&mut buf)
                    } else {
                        BoundedWriter::with_suffix(&mut buf, suffix)
                    };
                    assert_eq!(writer.capacity(), cap);

                    let mut fed = 0_usize;
                    let mut saw_trunc = false;
                    for &frag in frags {
                        writer.write_str(frag).expect("BoundedWriter is infallible");
                        fed += frag.len();
                        assert_eq!(writer.original_len(), fed);
                        if saw_trunc {
                            assert!(writer.was_truncated(), "was_truncated must be sticky");
                        }
                        saw_trunc = writer.was_truncated();
                    }

                    let result = writer.finish();
                    assert_eq!(result.text(), exp_text);
                    assert_eq!(result.written_bytes(), exp_text.len());
                    assert!(result.written_bytes() <= cap);
                    assert_eq!(result.retained_prefix_bytes(), plan.text().len());
                    assert_eq!(result.original_len(), plan.original_len());
                    assert_eq!(result.dropped_bytes(), plan.dropped_bytes());
                    assert_eq!(result.was_truncated(), plan.was_truncated());
                    assert_eq!(result.suffix_applied(), exp_suffix_applied);
                    assert_eq!(format!("{result}"), exp_text);
                    assert_eq!(
                        <strfence::writer::BoundedWriteResult<'_> as AsRef<str>>::as_ref(&result),
                        exp_text.as_str()
                    );
                }

                // Empty suffix via `with_suffix(&mut buf, "")` must match `BoundedWriter::new`.
                if suffix.is_empty() {
                    let mut buf_empty_suf = vec![0x77_u8; cap];
                    let mut writer_empty_suf = BoundedWriter::with_suffix(&mut buf_empty_suf, "");
                    write!(writer_empty_suf, "{sample}").unwrap();
                    let res_empty_suf = writer_empty_suf.finish();
                    assert_eq!(res_empty_suf.text(), exp_text);
                    assert_eq!(res_empty_suf.original_len(), plan.original_len());
                    assert_eq!(res_empty_suf.was_truncated(), plan.was_truncated());
                    assert!(!res_empty_suf.suffix_applied());
                }
            }
        }
    }
}

// ============================================================================
// 7. Universal Metadata-Only `Debug` Privacy Invariant
// ============================================================================

fn verify_debug_redaction_v004_modules(payload: &str, secret: &str) {
    // csv::CsvClampResult & CsvWriteResult
    let csv_res = clamp_str_csv_field(payload, 128);
    assert_debug_redacts_secret("csv::CsvClampResult", &csv_res, secret);
    let mut csv_buf = [0_u8; 64];
    let csv_w = write_csv_field_into(&mut csv_buf, payload);
    assert_debug_redacts_secret("csv::CsvWriteResult", &csv_w, secret);

    // preview::* (returns ClampResult)
    let prev_lines = clamp_str_lines(payload, 64);
    assert_debug_redacts_secret("preview::clamp_str_lines", &prev_lines, secret);
    let prev_words = clamp_str_words(payload, 64);
    assert_debug_redacts_secret("preview::clamp_str_words", &prev_words, secret);

    // markdown::MarkdownPiece, MarkdownChunks & MarkdownChunk, which also hold the text before
    // and after the marker run of an open fence
    let code = format!("> ```{secret}\n> {secret}\n").repeat(2) + payload;
    let piece = clamp_str_markdown(&code, code.len() - 1);
    assert!(piece.closes_fence());
    assert_debug_redacts_secret("markdown::MarkdownPiece", &piece, secret);
    let mut chunks = chunk_str_markdown(&code, 96).unwrap();
    assert!(chunks.next().unwrap().closes_fence());
    assert_debug_redacts_secret("markdown::MarkdownChunks", &chunks, secret);
    let chunk = chunks.next().unwrap();
    assert!(chunk.reopens_fence());
    assert_debug_redacts_secret("markdown::MarkdownChunk", &chunk, secret);

    // stream_encode writers & results
    let mut enc_buf = [0_u8; 64];
    let mut jw = BoundedJsonWriter::new(&mut enc_buf);
    jw.write_str(payload).unwrap();
    assert_debug_redacts_secret("stream_encode::BoundedJsonWriter", &jw, secret);
    let jw_res = jw.finish();
    assert_debug_redacts_secret("stream_encode::EncodedWriteResult(json)", &jw_res, secret);

    let mut enc_buf = [0_u8; 64];
    let mut uw = BoundedUrlWriter::new(&mut enc_buf);
    uw.write_str(payload).unwrap();
    assert_debug_redacts_secret("stream_encode::BoundedUrlWriter", &uw, secret);
    let uw_res = uw.finish();
    assert_debug_redacts_secret("stream_encode::EncodedWriteResult(url)", &uw_res, secret);

    let mut enc_buf = [0_u8; 64];
    let mut xw = BoundedXmlWriter::new(&mut enc_buf);
    xw.write_str(payload).unwrap();
    assert_debug_redacts_secret("stream_encode::BoundedXmlWriter", &xw, secret);
    let xw_res = xw.finish();
    assert_debug_redacts_secret("stream_encode::EncodedWriteResult(xml)", &xw_res, secret);

    let mut enc_buf = [0_u8; 64];
    let mut cw_until = BoundedCStrWriter::until_nul(&mut enc_buf);
    cw_until.write_str(payload).unwrap();
    assert_debug_redacts_secret(
        "stream_encode::BoundedCStrWriter(until_nul)",
        &cw_until,
        secret,
    );
    let cw_until_res = cw_until.finish();
    assert_debug_redacts_secret(
        "stream_encode::BoundedCStrResult(until_nul)",
        &cw_until_res,
        secret,
    );

    let mut enc_buf = [0_u8; 64];
    let mut cw_san = BoundedCStrWriter::nul_sanitized(&mut enc_buf);
    cw_san.write_str(payload).unwrap();
    assert_debug_redacts_secret(
        "stream_encode::BoundedCStrWriter(nul_sanitized)",
        &cw_san,
        secret,
    );
    let cw_san_res = cw_san.finish();
    assert_debug_redacts_secret(
        "stream_encode::BoundedCStrResult(nul_sanitized)",
        &cw_san_res,
        secret,
    );

    // A secret used as the truncation suffix never reaches Debug output either.
    let mut enc_buf = [0_u8; 64];
    let mut cw_suf = BoundedCStrWriter::until_nul_with_suffix(&mut enc_buf, secret);
    cw_suf
        .write_str("plain overflow payload 0123456789 abcdefghijklmnopqrstuvwxyz")
        .unwrap();
    cw_suf.write_str("0123456789").unwrap();
    assert_debug_redacts_secret(
        "stream_encode::BoundedCStrWriter(until_nul_with_suffix)",
        &cw_suf,
        secret,
    );
    let cw_suf_res = cw_suf.finish();
    assert_debug_redacts_secret(
        "stream_encode::BoundedCStrResult(until_nul_with_suffix)",
        &cw_suf_res,
        secret,
    );
    assert!(cw_suf_res.was_truncated());
    assert!(cw_suf_res.suffix_applied());

    verify_debug_redaction_of_stream_suffixes(secret);
}

fn verify_debug_redaction_of_stream_suffixes(secret: &str) {
    let overflow = "plain overflow payload ".repeat(4);

    let mut buf = [0_u8; 64];
    let mut w = BoundedJsonWriter::with_suffix(&mut buf, secret);
    w.write_str(&overflow).unwrap();
    assert_debug_redacts_secret("BoundedJsonWriter(suffix)", &w, secret);
    let r = w.finish();
    assert!(r.suffix_applied());
    assert_debug_redacts_secret("EncodedWriteResult(json suffix)", &r, secret);

    let mut w = BoundedUrlWriter::with_suffix(&mut buf, secret);
    w.write_str(&overflow).unwrap();
    assert_debug_redacts_secret("BoundedUrlWriter(suffix)", &w, secret);
    let r = w.finish();
    assert!(r.suffix_applied());
    assert_debug_redacts_secret("EncodedWriteResult(url suffix)", &r, secret);

    let mut w = BoundedXmlWriter::with_suffix(&mut buf, secret);
    w.write_str(&overflow).unwrap();
    assert_debug_redacts_secret("BoundedXmlWriter(suffix)", &w, secret);
    let r = w.finish();
    assert!(r.suffix_applied());
    assert_debug_redacts_secret("EncodedWriteResult(xml suffix)", &r, secret);

    let mut clamper = StreamClamper::with_suffix(&mut buf, secret);
    clamper.push(overflow.as_bytes()).unwrap();
    assert_debug_redacts_secret("StreamClamper(suffix)", &clamper, secret);
    let r = clamper.finish().unwrap();
    assert!(r.suffix_applied());
    assert_debug_redacts_secret("StreamClampResult(suffix)", &r, secret);
}

#[test]
fn all_public_debug_types_redact_secret_payloads() {
    const SECRET: &str = "SYNTHETIC_SECRET_TOKEN_987654";
    const SECRET_SUFFIX: &str = "SYNTHETIC_SUFFIX_TOKEN_543210";

    let payload = format!("{SECRET}\0\"<&>%'café🦀");
    let payload_bytes = payload.as_bytes();

    // ClampResult & Chunks
    let clamp_res = truncate_str(&payload, 64);
    assert_debug_redacts_secret("ClampResult", &clamp_res, SECRET);

    let chunks = chunk_str(&payload, 8).unwrap();
    assert_debug_redacts_secret("Chunks", &chunks, SECRET);

    // Utf8StreamValidator (in-flight with carried scalar bytes, and after error)
    let mut validator = Utf8StreamValidator::new();
    let mut carried_input = payload_bytes.to_vec();
    carried_input.extend_from_slice(b"\xF0\x9F");
    validator.push(&carried_input).unwrap();
    assert_debug_redacts_secret("Utf8StreamValidator(active)", &validator, SECRET);
    let _ = validator.push(b"\xFF");
    assert_debug_redacts_secret("Utf8StreamValidator(failed)", &validator, SECRET);

    // StreamChunker (buffered secret + partial carry, and after failure)
    let mut chunk_buf = [0_u8; 64];
    let mut chunker = StreamChunker::new(&mut chunk_buf).unwrap();
    chunker.push(&carried_input, |_| {}).unwrap();
    assert_debug_redacts_secret("StreamChunker(active)", &chunker, SECRET);
    let _ = chunker.push(b"\xFF", |_| {});
    assert_debug_redacts_secret("StreamChunker(failed)", &chunker, SECRET);

    // StreamClamper & StreamClampResult
    let mut clamp_buf = [0_u8; 64];
    let mut clamper = StreamClamper::new(&mut clamp_buf);
    clamper.push(payload_bytes).unwrap();
    assert_debug_redacts_secret("StreamClamper", &clamper, SECRET);
    let stream_clamp_res = clamper.finish().unwrap();
    assert_debug_redacts_secret("StreamClampResult", &stream_clamp_res, SECRET);

    // Utf16ClampResult
    let utf16_res = clamp_str_utf16(&payload, 64);
    assert_debug_redacts_secret("Utf16ClampResult", &utf16_res, SECRET);

    // BoundedWriter & BoundedWriteResult (check BOTH secret payload AND secret suffix)
    let mut bw_buf = [0_u8; 40];
    let mut bw = BoundedWriter::with_suffix(&mut bw_buf, SECRET_SUFFIX);
    bw.write_str(&payload).unwrap();
    assert_debug_redacts_secret("BoundedWriter(payload)", &bw, SECRET);
    assert_debug_redacts_secret("BoundedWriter(suffix)", &bw, SECRET_SUFFIX);
    let bw_res = bw.finish();
    assert_debug_redacts_secret("BoundedWriteResult(payload)", &bw_res, SECRET);
    assert_debug_redacts_secret("BoundedWriteResult(suffix)", &bw_res, SECRET_SUFFIX);

    // json::EscapedClampResult & EscapedWriteResult
    let json_res = clamp_str_json_escaped(&payload, 128);
    assert_debug_redacts_secret("json::EscapedClampResult", &json_res, SECRET);
    let mut json_buf = [0_u8; 64];
    let json_w = write_json_escaped_into(&mut json_buf, &payload);
    assert_debug_redacts_secret("json::EscapedWriteResult", &json_w, SECRET);

    // url::UrlClampResult & UrlWriteResult
    let url_res = clamp_str_percent_encoded(&payload, 128);
    assert_debug_redacts_secret("url::UrlClampResult", &url_res, SECRET);
    let mut url_buf = [0_u8; 64];
    let url_w = write_percent_encoded_into(&mut url_buf, &payload);
    assert_debug_redacts_secret("url::UrlWriteResult", &url_w, SECRET);

    // xml::XmlClampResult & XmlWriteResult
    let xml_res = clamp_str_xml_escaped(&payload, 128);
    assert_debug_redacts_secret("xml::XmlClampResult", &xml_res, SECRET);
    let mut xml_buf = [0_u8; 64];
    let xml_w = write_xml_escaped_into(&mut xml_buf, &payload);
    assert_debug_redacts_secret("xml::XmlWriteResult", &xml_w, SECRET);

    // cstr::NulSanitizedPlan, NulSanitizedWriteResult, CStrWriteResult & UntilNulPlan
    let cstr_plan = clamp_str_nul_sanitized(&payload, 128);
    assert_debug_redacts_secret("cstr::NulSanitizedPlan", &cstr_plan, SECRET);
    let until_plan = clamp_str_until_nul_plan(&payload, 128);
    assert_debug_redacts_secret("cstr::UntilNulPlan", &until_plan, SECRET);
    let until_suffix_plan = clamp_str_until_nul_for_suffix(&payload, 8, 3);
    assert_debug_redacts_secret("cstr::UntilNulPlan(suffix)", &until_suffix_plan, SECRET);
    let mut cstr_buf = [0_u8; 64];
    let cstr_san_w = write_nul_sanitized(&mut cstr_buf, &payload, true);
    assert_debug_redacts_secret("cstr::NulSanitizedWriteResult", &cstr_san_w, SECRET);
    let cstr_prefix_w = write_cstr_prefix(&mut cstr_buf, &payload);
    assert_debug_redacts_secret("cstr::CStrWriteResult", &cstr_prefix_w, SECRET);
    let cstr_suffix_w = write_cstr_prefix_for_suffix(&mut cstr_buf, &payload, SECRET_SUFFIX);
    assert_debug_redacts_secret("cstr::CStrWriteResult(suffix)", &cstr_suffix_w, SECRET);

    // csv, preview, and stream_encode public Debug types
    verify_debug_redaction_v004_modules(&payload, SECRET);

    // Std-only public Debug types
    #[cfg(feature = "std")]
    {
        let owned = clamp_reader(io::Cursor::new(payload_bytes), 64, None).unwrap();
        assert_debug_redacts_secret("OwnedStreamClamp", &owned, SECRET);

        let mut cw_buf = [0_u8; 64];
        let mut cw = ChunkWriter::new(&mut cw_buf, |_| {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("sink error carrying {SECRET}"),
            ))
        })
        .unwrap();
        cw.write_all(&payload_bytes[..SECRET.len()]).unwrap();
        assert_debug_redacts_secret("ChunkWriter(buffered)", &cw, SECRET);
        let _ = cw.flush();
        assert_debug_redacts_secret("ChunkWriter(sink_failed)", &cw, SECRET);

        let mut cw_utf8_buf = [0_u8; 64];
        let mut cw_utf8 = ChunkWriter::new(&mut cw_utf8_buf, |_| Ok(())).unwrap();
        let _ = cw_utf8.write(payload_bytes);
        let _ = cw_utf8.write(b"\xFF");
        assert_debug_redacts_secret("ChunkWriter(utf8_failed)", &cw_utf8, SECRET);

        let io_err = StreamReadError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("io error carrying {SECRET}"),
        ));
        assert_debug_redacts_secret("StreamReadError::Io", &io_err, SECRET);
    }
}

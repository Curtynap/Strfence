use strfence::clamp_utf8;
use strfence::stream::{StreamClamper, StreamUtf8Error, Utf8StreamValidator};

#[test]
fn counters_follow_accepted_reads_while_error_offsets_follow_the_input() {
    // A failed push can complete a pending scalar before encountering
    // malformed bytes. A malformed continuation can also leave the counter
    // past the start of the incomplete scalar.
    let cases: &[(&[u8], &[u8], u64, u64)] = &[
        (b"", b"abcdefgh\xff", 0, 8),
        (b"abcde", b"fgh\xff", 5, 8),
        (b"abc\xc3", b"\xa9fgh\xff", 5, 8),
        (b"abc\xc3", b"X", 4, 3),
    ];
    for &(first, last, count, offset) in cases {
        let mut validator = Utf8StreamValidator::new();
        let mut buf = [0; 4];
        let mut clamper = StreamClamper::new(&mut buf);
        validator.push(first).unwrap();
        clamper.push(first).unwrap();
        assert_eq!(validator.total_bytes(), first.len() as u64);
        assert_eq!(clamper.total_bytes(), first.len() as u64);
        let error = validator.push(last).unwrap_err();
        assert_eq!(error.valid_up_to(), offset);
        assert_eq!(clamper.push(last), Err(error));
        assert_eq!(validator.push(b"extra"), Err(error));
        assert_eq!(clamper.push(b"extra"), Err(error));
        assert_eq!(validator.total_bytes(), count);
        assert_eq!(clamper.total_bytes(), count);
    }
}

#[test]
fn debug_hides_partial_characters_reused_buffers_and_dropped_bytes() {
    fn snapshot(value: &impl std::fmt::Debug) -> String {
        format!("{value:?} {value:#?}")
    }

    let mut first = Utf8StreamValidator::new();
    let mut second = Utf8StreamValidator::new();
    first.push(b"\xf0\x9f").unwrap();
    second.push(b"\xe2\x82").unwrap();
    assert_eq!(snapshot(&first), snapshot(&second));

    let mut a = [0xaa; 8];
    let mut b = [0xbb; 8];
    let mut left = StreamClamper::new(&mut a);
    let mut right = StreamClamper::new(&mut b);
    left.push(b"x").unwrap();
    right.push(b"y").unwrap();
    // Seven untouched bytes in each buffer, all of them different.
    assert_eq!(snapshot(&left), snapshot(&right));
    left.push(b"abcdefgh").unwrap();
    right.push(b"ABCDEFGH").unwrap();
    // Now the entire buffer and first dropped byte differ.
    assert_eq!(snapshot(&left), snapshot(&right));
    let left = left.finish().unwrap();
    let right = right.finish().unwrap();
    assert_eq!(snapshot(&left), snapshot(&right));
    assert_eq!(left.text(), "xabcdefg");
    assert_eq!(right.text(), "yABCDEFG");
}

fn assert_stream_matches_std(input: &[u8], chunks: &[&[u8]], caps: &[usize]) {
    let std_res = std::str::from_utf8(input);

    // 1. Utf8StreamValidator differential check.
    let mut validator = Utf8StreamValidator::new();
    let mut first_err: Option<StreamUtf8Error> = None;
    for &chunk in chunks {
        let res = validator.push(chunk);
        match (first_err, res) {
            (None, Ok(())) => {}
            (None, Err(err)) => first_err = Some(err),
            (Some(prev), Err(err)) => {
                // Fail-closed sticky error invariant: subsequent pushes return the exact same error.
                assert_eq!(err, prev, "sticky error drifted on subsequent push");
            }
            (Some(prev), Ok(())) => {
                panic!("validator recovered from latched error {prev:?}");
            }
        }
    }
    let final_res = validator.finish();
    if let Some(prev) = first_err {
        assert_eq!(final_res, Err(prev), "finish() must preserve latched error");
    }

    match std_res {
        Ok(valid_text) => {
            assert_eq!(
                final_res.expect("valid stream should finish Ok"),
                valid_text.len() as u64
            );
        }
        Err(std_err) => {
            let actual = final_res.expect_err("invalid stream must fail");
            assert_eq!(actual.valid_up_to(), std_err.valid_up_to() as u64);
            assert_eq!(
                actual.error_len().map(usize::from),
                std_err.error_len(),
                "input={input:?}"
            );
        }
    }

    // 2. StreamClamper differential check for each cap.
    for &cap in caps {
        let mut storage = vec![0xAA_u8; cap];
        let mut clamper = StreamClamper::new(&mut storage);
        assert_eq!(clamper.max_bytes(), cap);
        let mut clamper_err: Option<StreamUtf8Error> = None;
        for &chunk in chunks {
            let res = clamper.push(chunk);
            match (clamper_err, res) {
                (None, Ok(())) => {}
                (None, Err(err)) => clamper_err = Some(err),
                (Some(prev), Err(err)) => assert_eq!(err, prev),
                (Some(prev), Ok(())) => panic!("clamper recovered from latched error {prev:?}"),
            }
        }
        let result = clamper.finish();
        match clamp_utf8(input, cap) {
            Ok(expected) => {
                let actual = result.expect("valid stream clamper should succeed");
                assert_eq!(actual.text(), expected.text(), "cap={cap}");
                assert_eq!(actual.original_len(), expected.original_len() as u64);
                assert_eq!(actual.was_truncated(), expected.was_truncated());
                assert_eq!(actual.dropped_bytes(), expected.dropped_bytes() as u64);
                assert_eq!(actual.as_ref() as &str, actual.text());
                assert_eq!(actual.as_ref() as &[u8], actual.text().as_bytes());
                assert_eq!(format!("{actual}"), actual.text());
            }
            Err(expected_err) => {
                let actual_err = result.expect_err("invalid stream clamper must fail");
                assert_eq!(actual_err.valid_up_to(), expected_err.valid_up_to() as u64);
                assert_eq!(
                    actual_err.error_len().map(usize::from),
                    expected_err.error_len()
                );
            }
        }
    }
}

#[test]
fn exhaustive_splits_on_valid_and_adversarial_invalid_sequences() {
    let fixtures: &[&[u8]] = &[
        b"",
        b"a",
        "café".as_bytes(),
        "Aé€🦀z".as_bytes(),
        "👨‍👩‍👧‍👦🇺🇸e\u{0301}".as_bytes(),
        "\u{0080}\u{07ff}\u{0800}\u{d7ff}\u{e000}\u{ffff}\u{10000}\u{10ffff}".as_bytes(),
        // Adversarial invalid sequences at start, middle, and end.
        b"\x80",
        b"\xbf",
        b"\xc0\xaf",
        b"\xc1\xbf",
        b"\xe0\x80\x80",
        b"\xe0\x9f\xbf",
        b"\xed\xa0\x80",
        b"\xed\xbf\xbf",
        b"\xf0\x80\x80\x80",
        b"\xf0\x8f\xbf\xbf",
        b"\xf4\x90\x80\x80",
        b"\xf5\x80\x80\x80",
        b"\xfe",
        b"\xff",
        // Truncated tails.
        b"\xc2",
        b"\xe2\x82",
        b"\xf0\x9f",
        b"\xf0\x9f\xa6",
        // Incomplete sequence immediately followed by another lead or valid scalar.
        b"\xc2\xc3",
        b"\xe2\x82\xc2",
        b"\xf0\x9f\xa6\xc2",
        b"\xe2\x82\xc3\xa9",
        b"ok\xf0\x9f\x41tail",
        b"ok\xe0\x80tail",
        b"ok\xed\xa0tail",
        b"ok\xf0\x80tail",
        b"ok\xf4\x90tail",
        // Valid 4-byte followed by invalid.
        b"\xf0\x9f\xa6\x80\x80",
        b"\xf0\x9f\xa6\x80\xe2\x82",
    ];

    for &input in fixtures {
        let caps = [
            0,
            1,
            2,
            3,
            4,
            input.len().saturating_sub(1),
            input.len(),
            input.len() + 1,
        ];

        // 1. Every single 2-way split (0..=len).
        for split in 0..=input.len() {
            assert_stream_matches_std(input, &[&input[..split], &input[split..]], &caps);
        }

        // 2. 1-byte chunks with interleaved empty chunks.
        let mut one_byte_chunks: Vec<&[u8]> = Vec::new();
        one_byte_chunks.push(b"");
        for i in 0..input.len() {
            one_byte_chunks.push(&input[i..=i]);
            one_byte_chunks.push(b"");
        }
        assert_stream_matches_std(input, &one_byte_chunks, &caps);

        // 3. Fixed small chunk sizes 2, 3, 4, 5.
        for step in [2_usize, 3, 4, 5] {
            let chunks: Vec<&[u8]> = input.chunks(step).collect();
            assert_stream_matches_std(input, &chunks, &caps);
        }
    }
}

#[test]
fn immediately_invalid_prefixes_fail_fast_before_finish() {
    // These prefixes are already provably invalid without waiting for more bytes.
    let immediate_failures: &[(&[u8], u64, u8)] = &[
        (b"\x80", 0, 1),
        (b"\xc0", 0, 1),
        (b"\xc1", 0, 1),
        (b"\xe0\x80", 0, 1),
        (b"\xe0\x9f", 0, 1),
        (b"\xed\xa0", 0, 1),
        (b"\xed\xbf", 0, 1),
        (b"\xf0\x80", 0, 1),
        (b"\xf0\x8f", 0, 1),
        (b"\xf4\x90", 0, 1),
        (b"\xf5", 0, 1),
        (b"\xff", 0, 1),
        (b"abc\xe0\x80", 3, 1),
        (b"abc\xed\xa0", 3, 1),
    ];

    for &(bad_chunk, expected_offset, expected_len) in immediate_failures {
        let mut v = Utf8StreamValidator::new();
        let err = v
            .push(bad_chunk)
            .expect_err("must reject provably invalid prefix immediately on push()");
        assert_eq!(err.valid_up_to(), expected_offset, "chunk={bad_chunk:?}");
        assert_eq!(err.error_len(), Some(expected_len), "chunk={bad_chunk:?}");
        // Sticky error on subsequent valid push and finish.
        assert_eq!(v.push(b"valid"), Err(err));
        assert_eq!(v.finish(), Err(err));
    }

    // Split across two chunks: valid lead in chunk 1, invalid 2nd byte in chunk 2 fails immediately.
    for &(c1, c2, expected_len) in &[
        (&b"\xe0"[..], &b"\x80"[..], 1_u8),
        (b"\xed", b"\xa0", 1),
        (b"\xf0", b"\x80", 1),
        (b"\xf4", b"\x90", 1),
        (b"\xf0\x90", b"A", 2),
        (b"\xf0\x90\x80", b"A", 3),
    ] {
        let mut v = Utf8StreamValidator::new();
        v.push(c1).unwrap();
        let err = v.push(c2).expect_err("second chunk must fail immediately");
        assert_eq!(err.valid_up_to(), 0);
        assert_eq!(err.error_len(), Some(expected_len));
        assert_eq!(v.finish(), Err(err));
    }
}

#[test]
fn large_multibyte_stream_matches_clamp_utf8_across_simd_and_prime_chunks() {
    let block = concat!(
        "error[E0308]: mismatched types in `render_café` (日本語 🦀)\n",
        "  ╭─[src/renderer/utf8_preview.rs:142:17]\n",
        "142 │     let preview: &str = clamp_utf8(input, 4096)?; // 境界: 雪 € β\n",
        "  ╰─ note: diagnostic spans include box-drawing (│─╭╰) and emoji (🦀)\n",
    );
    let mut payload = Vec::with_capacity(140_000);
    while payload.len() < 131_072 {
        payload.extend_from_slice(block.as_bytes());
    }

    for chunk_size in [13_usize, 61, 67, 2051, 8192] {
        let chunks: Vec<&[u8]> = payload.chunks(chunk_size).collect();
        assert_stream_matches_std(&payload, &chunks, &[0, 3, 4095, 4096]);
    }

    // Corrupt near 2 KiB, 64 KiB, and final byte.
    for corrupt_at in [0, 2047, 2048, 4095, 4096, 65_535, 65_536, payload.len() - 1] {
        let mut corrupted = payload.clone();
        corrupted[corrupt_at] = 0xFF;
        let chunks: Vec<&[u8]> = corrupted.chunks(2051).collect();
        assert_stream_matches_std(&corrupted, &chunks, &[0, 4096]);
    }
}

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % (bound as u64)).unwrap_or(0)
    }
}

#[test]
fn deterministic_fuzz_random_chunk_splits_match_std() {
    const VALID: &[&[u8]] = &[
        b"a",
        b"0123456789abcdef",
        b"\0\x1b\n",
        "é".as_bytes(),
        "€".as_bytes(),
        "│".as_bytes(),
        "🦀".as_bytes(),
        "\u{10ffff}".as_bytes(),
    ];
    const BAD: &[&[u8]] = &[
        b"\x80",
        b"\xc0\xaf",
        b"\xe0\x80\x80",
        b"\xed\xa0\x80",
        b"\xf0\x80\x80\x80",
        b"\xf4\x90\x80\x80",
        b"\xff",
        b"\xc2",
        b"\xe2\x82",
        b"\xf0\x9f\xa6",
    ];

    let mut rng = XorShift64(0x57F3_57EA_2026_1206);
    let mut buf = Vec::with_capacity(4200);

    for case_idx in 0..1500_usize {
        buf.clear();
        let target_len = match case_idx % 5 {
            0 => rng.next_usize(20),
            1 => 16 + rng.next_usize(70),
            2 => 2040 + rng.next_usize(30),
            3 => 4088 + rng.next_usize(24),
            _ => rng.next_usize(512),
        };
        if case_idx % 7 == 0 {
            while buf.len() < target_len {
                buf.push((rng.next() & 0xFF) as u8);
            }
        } else {
            while buf.len() < target_len {
                let atom = VALID[rng.next_usize(VALID.len())];
                if buf.len() + atom.len() > target_len {
                    buf.push(b'x');
                } else {
                    buf.extend_from_slice(atom);
                }
            }
            if case_idx % 3 == 0 && !buf.is_empty() {
                let pos = rng.next_usize(buf.len());
                let bad = BAD[rng.next_usize(BAD.len())];
                let take = bad.len().min(buf.len() - pos);
                buf[pos..pos + take].copy_from_slice(&bad[..take]);
            }
        }

        // Partition `buf` into random chunks including occasional empty chunks.
        let mut chunks: Vec<&[u8]> = Vec::new();
        let mut cursor = 0_usize;
        while cursor < buf.len() {
            if rng.next() % 6 == 0 {
                chunks.push(b"");
            }
            let max_step = match case_idx % 4 {
                0 => 4,
                1 => 19,
                2 => 70,
                _ => 300,
            };
            let step = (1 + rng.next_usize(max_step)).min(buf.len() - cursor);
            chunks.push(&buf[cursor..cursor + step]);
            cursor += step;
        }
        let rand_cap = if buf.is_empty() {
            0
        } else {
            rng.next_usize(buf.len() + 1)
        };
        assert_stream_matches_std(&buf, &chunks, &[0, 3, rand_cap, buf.len()]);
    }
}

#[cfg(feature = "std")]
mod std_reader_tests {
    use std::error::Error as _;
    use std::io::{self, Read};

    use strfence::stream::{StreamReadError, clamp_reader, read_utf8_stream};

    #[test]
    fn debug_hides_owned_text_and_reader_messages() {
        let result = clamp_reader("example".as_bytes(), 16, None).unwrap();
        let err = StreamReadError::Io(io::Error::other("example"));
        assert!(!format!("{result:?} {result:#?} {err:?} {err:#?}").contains("example"));
        assert_eq!(result.to_string(), "example");
        assert_eq!(err.to_string(), "example");
        assert_eq!(err.source().unwrap().to_string(), "example");
    }

    struct FragmentedInterruptedReader<'a> {
        data: &'a [u8],
        pos: usize,
        step: usize,
        interrupt_every: usize,
        calls: usize,
    }

    impl Read for FragmentedInterruptedReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            if self.interrupt_every > 0 && self.calls % self.interrupt_every == 0 {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "retry"));
            }
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let take = buf.len().min(self.step).min(self.data.len() - self.pos);
            buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
            self.pos += take;
            Ok(take)
        }
    }

    struct FailFastProbeReader {
        first_served: bool,
    }

    impl Read for FailFastProbeReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            assert!(
                !self.first_served,
                "reader must stop on first invalid UTF-8 chunk without reading further"
            );
            self.first_served = true;
            let payload = b"ok\xffinvalid";
            let take = buf.len().min(payload.len());
            buf[..take].copy_from_slice(&payload[..take]);
            Ok(take)
        }
    }

    #[test]
    fn clamp_reader_handles_interrupted_fragmented_streams_and_limits() {
        let sample = "error: café 日本語 🦀\n".repeat(600);
        let bytes = sample.as_bytes();

        let reader = FragmentedInterruptedReader {
            data: bytes,
            pos: 0,
            step: 3,
            interrupt_every: 2,
            calls: 0,
        };
        let clamped = clamp_reader(reader, 17, Some(bytes.len() as u64)).unwrap();
        let expected = strfence::clamp_utf8(bytes, 17).unwrap();
        assert_eq!(clamped.text(), expected.text());
        assert_eq!(clamped.original_len(), bytes.len() as u64);
        assert_eq!(clamped.dropped_bytes(), expected.dropped_bytes() as u64);
        assert!(clamped.was_truncated());
        assert_eq!(clamped.as_ref() as &str, expected.text());
        assert_eq!(clamped.as_ref() as &[u8], expected.text().as_bytes());
        assert_eq!(format!("{clamped}"), expected.text());
        assert_eq!(clamped.into_string(), expected.text());

        // Zero prefix cap validates entire stream without retaining prefix bytes.
        let zero = clamp_reader(bytes, 0, None).unwrap();
        assert_eq!(zero.text(), "");
        assert_eq!(zero.original_len(), bytes.len() as u64);
        assert!(zero.was_truncated());

        // Exact limit accepted vs limit + 1 rejected.
        let exact = read_utf8_stream(bytes, bytes.len()).unwrap();
        assert_eq!(exact, sample);
        let over = read_utf8_stream(bytes, bytes.len() - 1).unwrap_err();
        assert!(matches!(
            over,
            StreamReadError::InputLimitExceeded { max_input_bytes }
                if max_input_bytes == (bytes.len() - 1) as u64
        ));
        assert!(over.source().is_none());

        // Limit == 0 accepts empty and rejects 1 byte.
        assert_eq!(read_utf8_stream(&b""[..], 0).unwrap(), "");
        assert!(matches!(
            read_utf8_stream(&b"a"[..], 0).unwrap_err(),
            StreamReadError::InputLimitExceeded { max_input_bytes: 0 }
        ));

        // Huge max_prefix_bytes allocates lazily only for actual input bytes.
        let small = clamp_reader(&b"tiny"[..], usize::MAX, None).unwrap();
        assert_eq!(small.text(), "tiny");
        assert!(!small.was_truncated());
    }

    struct BrokenReader;

    impl Read for BrokenReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe broken"))
        }
    }

    #[test]
    fn clamp_reader_and_read_utf8_stream_fail_fast_on_invalid_first_chunk() {
        let err = read_utf8_stream(
            FailFastProbeReader {
                first_served: false,
            },
            1024 * 1024,
        )
        .unwrap_err();
        match &err {
            StreamReadError::InvalidUtf8(utf8_err) => {
                assert_eq!(utf8_err.valid_up_to(), 2);
                assert_eq!(utf8_err.error_len(), Some(1));
            }
            other => panic!("expected InvalidUtf8, got {other:?}"),
        }
        assert!(err.source().is_some());
        assert!(err.to_string().contains("invalid utf-8"));

        // Propagates underlying I/O errors cleanly.
        let io_err = clamp_reader(BrokenReader, 64, Some(1024)).unwrap_err();
        assert!(
            matches!(io_err, StreamReadError::Io(ref e) if e.kind() == io::ErrorKind::BrokenPipe)
        );
        assert!(io_err.source().is_some());
    }

    #[test]
    fn clamp_reader_documents_chunk_dependent_limit_vs_utf8_precedence() {
        // Input is 10 bytes with invalid UTF-8 at index 2 and max_input_bytes = 6:
        // - Single read returns 7 bytes (> 6), so InputLimitExceeded fires before UTF-8 validation.
        let single_read = read_utf8_stream(&b"ok\xff4567890"[..], 6).unwrap_err();
        assert!(matches!(
            single_read,
            StreamReadError::InputLimitExceeded { max_input_bytes: 6 }
        ));

        // - Chunked 3-byte reads see "ok\xff" while still within the 6-byte budget, so
        //   fail-fast per-chunk validation returns InvalidUtf8 without reading past byte 3.
        let chunked_reader = FragmentedInterruptedReader {
            data: b"ok\xff4567890",
            pos: 0,
            step: 3,
            interrupt_every: 0,
            calls: 0,
        };
        let chunked_err = read_utf8_stream(chunked_reader, 6).unwrap_err();
        assert!(matches!(
            chunked_err,
            StreamReadError::InvalidUtf8(err)
                if err.valid_up_to() == 2 && err.error_len() == Some(1)
        ));
    }
}

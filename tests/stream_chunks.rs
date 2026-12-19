use std::error::Error as _;

use strfence::chunk_str;
use strfence::stream::{StreamChunkError, StreamChunker};

fn unexpected(chunk: &str) {
    panic!("unexpected chunk {chunk:?}");
}

#[test]
fn rejects_every_limit_below_four_immediately() {
    for provided in 0..4 {
        let mut buf = [0; 4];
        let error = StreamChunker::new(&mut buf[..provided]).unwrap_err();
        assert_eq!(error, StreamChunkError::BufferTooSmall { provided });
        assert!(error.to_string().contains("at least 4 bytes"));
        assert!(error.source().is_none());
    }
}

fn check_reads<'a>(input: &str, cap: usize, reads: impl IntoIterator<Item = &'a [u8]>) {
    let mut storage = vec![0; cap];
    let mut stream = StreamChunker::new(&mut storage).unwrap();
    assert_eq!(stream.max_bytes(), cap);
    let mut expected = chunk_str(input, cap).unwrap();
    let mut check = |part: &str| {
        assert!(!part.is_empty() && part.len() <= cap);
        assert_eq!(expected.next(), Some(part));
    };
    for read in reads {
        stream.push(read, &mut check).unwrap();
        stream.push(b"", unexpected).unwrap();
    }
    stream.finish(check).unwrap();
    assert_eq!(expected.next(), None);
    assert_eq!(stream.recover(), None);
    let closed = Err(StreamChunkError::Finished);
    assert_eq!(stream.push(b"more", unexpected), closed);
    assert_eq!(stream.flush(unexpected), closed);
    assert_eq!(stream.finish(unexpected), closed);
}

#[test]
fn every_split_agrees_with_complete_input() {
    for input in [
        "",
        "abcdefgh",
        "café!",
        "🦀🦀🦀",
        "🚁\0雪 a\u{301}β\r\n\u{10ffff}",
    ] {
        let bytes = input.as_bytes();
        for cap in 4..=input.len() + 5 {
            check_reads(input, cap, bytes.chunks(1));
            for first in 0..=bytes.len() {
                for second in first..=bytes.len() {
                    check_reads(
                        input,
                        cap,
                        [&bytes[..first], &bytes[first..second], &bytes[second..]],
                    );
                }
            }
        }
    }
}

#[test]
fn large_reads_and_fragmented_reads_preserve_all_bytes() {
    let text = "a🦀雪é\0\r\n".repeat(8192);
    for cap in [4, 7, 4096] {
        for step in [1, 13, 8191, text.len()] {
            check_reads(&text, cap, text.as_bytes().chunks(step));
        }
    }
}

#[test]
fn sends_full_chunks_and_waits_for_a_complete_overflowing_scalar() {
    let mut buf = [0; 4];
    let mut stream = StreamChunker::new(&mut buf).unwrap();
    let mut parts = Vec::new();
    stream.push(b"abc", unexpected).unwrap();
    stream
        .push(b"dxy\xf0", |s| parts.push(s.to_owned()))
        .unwrap();
    assert_eq!(parts, ["abcd"]);
    stream.push(b"\x9f\xa6", unexpected).unwrap();
    stream.push(b"\x80!", |s| parts.push(s.to_owned())).unwrap();
    assert_eq!(parts, ["abcd", "xy", "🦀"]);
    stream.finish(|s| parts.push(s.to_owned())).unwrap();
    assert_eq!(parts, ["abcd", "xy", "🦀", "!"]);
}

#[test]
fn repeated_flushes_emit_only_complete_characters_and_retain_carry() {
    let mut buf = [0; 8];
    let mut stream = StreamChunker::new(&mut buf).unwrap();
    let mut parts = Vec::new();
    stream.flush(unexpected).unwrap();
    stream.push(b"Hello\xf0", unexpected).unwrap();
    assert_eq!(stream.recover(), None);
    stream.flush(|s| parts.push(s.to_owned())).unwrap();
    assert_eq!(parts, ["Hello"]);
    stream.push(b"\x9f\xa6", unexpected).unwrap();
    stream.flush(unexpected).unwrap();
    stream.push(b"\x80!", unexpected).unwrap();
    stream.flush(|s| parts.push(s.to_owned())).unwrap();
    assert_eq!(parts, ["Hello", "🦀!"]);
    stream.flush(unexpected).unwrap();
    stream.finish(unexpected).unwrap();
}

fn check_failure(input: &[u8], cap: usize, split: usize) {
    let expected = std::str::from_utf8(input).unwrap_err();
    let prefix = std::str::from_utf8(&input[..expected.valid_up_to()]).unwrap();
    let mut parts: Vec<_> = chunk_str(prefix, cap).unwrap().collect();
    let pending = if parts.last().is_some_and(|part| part.len() < cap) {
        parts.pop()
    } else {
        None
    };

    let mut buf = vec![0; cap];
    let mut stream = StreamChunker::new(&mut buf).unwrap();
    let mut delivered = Vec::new();
    let mut collect = |s: &str| delivered.push(s.to_owned());
    let first = stream.push(&input[..split], &mut collect);
    let first_bad = std::str::from_utf8(&input[..split]).is_err_and(|e| e.error_len().is_some());
    assert_eq!(first.is_err(), first_bad);
    let pushed = first.and_then(|()| stream.push(&input[split..], collect));
    assert_eq!(pushed.is_err(), expected.error_len().is_some());
    let error = pushed.and_then(|()| stream.finish(unexpected)).unwrap_err();
    let StreamChunkError::InvalidUtf8(detail) = error else {
        panic!("expected a UTF-8 error, got {error:?}");
    };
    assert_eq!(detail.valid_up_to(), expected.valid_up_to() as u64);
    assert_eq!(detail.error_len().map(usize::from), expected.error_len());
    assert_eq!(error.source().unwrap().to_string(), detail.to_string());
    assert_eq!(delivered, parts);
    assert_eq!(stream.flush(unexpected), Err(error));
    assert_eq!(stream.finish(unexpected), Err(error));
    assert_eq!(stream.recover(), pending);
    assert_eq!(stream.recover(), None);
    assert_eq!(stream.push(b"more", unexpected), Err(error));
    assert_eq!(stream.finish(unexpected), Err(error));
}

#[test]
fn failure_keeps_only_undelivered_valid_text_across_every_split() {
    // At cap 4 the first case must send "abcd", "efgh" and recover "ij"
    // exactly once, even when the entire input arrives in a single call.
    let cases: &[&[u8]] = &[
        b"abcdefghij\xffignored",
        b"abcd\xff",
        b"abc\xf0\x9f\xa6",
        b"abc\xf0\x9f\xa6!",
        b"\xff",
        b"\xc2",
        b"\xc2\xa2\xe2\x82",
        b"\xf0\x9f\xa6\x80\xc3\xa9\xed\xa0",
        b"ok\xe0\x80",
        b"ok\xf4\x90",
    ];
    for &input in cases {
        for cap in 4..=input.len() + 4 {
            for split in 0..=input.len() {
                check_failure(input, cap, split);
            }
        }
    }
}

#[test]
fn flushed_text_is_counted_in_stream_offset_but_never_recovered() {
    let mut buf = [0; 8];
    let mut stream = StreamChunker::new(&mut buf).unwrap();
    stream.push(b"sent\xc3", unexpected).unwrap();
    stream.flush(|part| assert_eq!(part, "sent")).unwrap();
    stream.push(b"\xa9\xe2", unexpected).unwrap();
    let Err(StreamChunkError::InvalidUtf8(err)) = stream.push(b"\x82!", unexpected) else {
        panic!("expected an immediate validation failure");
    };
    assert_eq!(err.valid_up_to(), 6);
    assert_eq!(err.error_len(), Some(2));
    assert_eq!(stream.recover(), Some("é"));
    assert_eq!(stream.recover(), None);
}

#![cfg(feature = "std")]

use std::cell::{Cell, RefCell};
use std::error::Error as _;
use std::io::{self, Cursor, IoSlice, Read, Write as _};

use strfence::chunk_str;
use strfence::stream::{ChunkWriter, StreamChunkError, StreamUtf8Error};

fn unexpected_chunk(chunk: &str) -> io::Result<()> {
    panic!("unexpected chunk {chunk:?}");
}

struct FragmentedReader<'a> {
    data: &'a [u8],
    pos: usize,
    step: usize,
    interrupt_every: usize,
    calls: usize,
}

impl Read for FragmentedReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.calls += 1;
        if self.interrupt_every > 0 && self.calls % self.interrupt_every == 0 {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "retry read"));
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

#[test]
fn rejects_every_buffer_below_four_bytes() {
    for provided in 0..4 {
        let mut buf = [0_u8; 4];
        let error = ChunkWriter::new(&mut buf[..provided], unexpected_chunk).unwrap_err();
        assert_eq!(error, StreamChunkError::BufferTooSmall { provided });
        assert!(error.to_string().contains("at least 4 bytes"));
        assert!(error.source().is_none());
    }
}

fn check_writes<'a>(input: &str, cap: usize, slices: impl IntoIterator<Item = &'a [u8]>) {
    let mut storage = vec![0_u8; cap];
    let mut expected = chunk_str(input, cap).unwrap();
    let mut writer = ChunkWriter::new(&mut storage, |part: &str| {
        assert!(!part.is_empty() && part.len() <= cap);
        assert_eq!(expected.next(), Some(part));
        Ok(())
    })
    .unwrap();
    assert_eq!(writer.max_bytes(), cap);

    for slice in slices {
        assert_eq!(writer.write(slice).unwrap(), slice.len());
        assert_eq!(writer.write(b"").unwrap(), 0);
        writer.write_all(b"").unwrap();
    }
    writer.finish().unwrap();
    assert_eq!(writer.recover(), None);

    for err in [
        writer.write(b"more").unwrap_err(),
        writer.write(b"").unwrap_err(),
        writer.write_all(b"more").unwrap_err(),
        writer.write_all(b"").unwrap_err(),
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

    assert_eq!(expected.next(), None);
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
            check_writes(input, cap, bytes.chunks(1));
            for first in 0..=bytes.len() {
                for second in first..=bytes.len() {
                    check_writes(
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
fn io_copy_preserves_multibyte_utf8_across_cursor_and_fragmented_reads() {
    let sample = "error: café 日本語 🦀\u{10ffff}\r\n".repeat(1200);
    assert!(sample.len() > 16 * 1024);

    for cap in [4, 7, 64, 4096] {
        let expected: Vec<&str> = chunk_str(&sample, cap).unwrap().collect();

        // Direct io::copy from Cursor (exercises std's internal 8 KiB copy buffer).
        let mut storage = vec![0_u8; cap];
        let mut actual = Vec::new();
        let mut writer = ChunkWriter::new(&mut storage, |chunk| {
            actual.push(chunk.to_owned());
            Ok(())
        })
        .unwrap();
        let copied = io::copy(&mut Cursor::new(sample.as_bytes()), &mut writer).unwrap();
        assert_eq!(copied, sample.len() as u64);
        writer.finish().unwrap();
        assert_eq!(actual, expected);

        // Fragmented reader with Interrupted retries splitting multi-byte scalars.
        let mut reader = FragmentedReader {
            data: sample.as_bytes(),
            pos: 0,
            step: 3,
            interrupt_every: 5,
            calls: 0,
        };
        let mut actual_frag = Vec::new();
        let mut writer = ChunkWriter::new(&mut storage, |chunk| {
            actual_frag.push(chunk.to_owned());
            Ok(())
        })
        .unwrap();
        let copied = io::copy(&mut reader, &mut writer).unwrap();
        assert_eq!(copied, sample.len() as u64);
        writer.finish().unwrap();
        assert_eq!(actual_frag, expected);
    }

    // io::copy stops immediately on malformed UTF-8 and allows one-time recovery.
    let mut storage = [0_u8; 4];
    let delivered = RefCell::new(Vec::new());
    let mut writer = ChunkWriter::new(&mut storage, |chunk| {
        delivered.borrow_mut().push(chunk.to_owned());
        Ok(())
    })
    .unwrap();
    let err = io::copy(&mut Cursor::new(b"abcdef\xfftrailing"), &mut writer).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    let detail = err
        .get_ref()
        .and_then(|e| e.downcast_ref::<StreamUtf8Error>())
        .copied()
        .unwrap();
    assert_eq!(detail.valid_up_to(), 6);
    assert_eq!(detail.error_len(), Some(1));
    assert_eq!(*delivered.borrow(), ["abcd"]);
    assert_eq!(writer.recover(), Some("ef"));
    assert_eq!(writer.recover(), None);
}

#[test]
fn write_and_writeln_format_directly_into_chunk_writer() {
    let mut storage = [0_u8; 6];
    let mut chunks = Vec::new();
    let mut writer = ChunkWriter::new(&mut storage, |chunk| {
        chunks.push(chunk.to_owned());
        Ok(())
    })
    .unwrap();

    write!(writer, "id={} ", 42).unwrap();
    writeln!(writer, "café 🦀").unwrap();
    write!(writer, "").unwrap();
    writer.finish().unwrap();

    let combined: String = chunks.iter().map(String::as_str).collect();
    assert_eq!(combined, "id=42 café 🦀\n");
    let expected: Vec<&str> = chunk_str(&combined, 6).unwrap().collect();
    assert_eq!(chunks, expected);

    // Also verify write_vectored delivers valid UTF-8 across slice boundaries.
    let mut vectored = Vec::new();
    let mut writer = ChunkWriter::new(&mut storage, |chunk| {
        vectored.push(chunk.to_owned());
        Ok(())
    })
    .unwrap();
    let slices = [
        IoSlice::new(b""),
        IoSlice::new(b"caf\xc3"),
        IoSlice::new(b"\xa9!"),
    ];
    let n = writer.write_vectored(&slices).unwrap();
    assert_eq!(n, 4);
    writer.write_all(b"\xa9!").unwrap();
    writer.finish().unwrap();
    assert_eq!(vectored, ["café!"]);

    // Verify write! propagates a sink io::Error and latches failure.
    let fmt_calls = Cell::new(0_usize);
    let mut writer = ChunkWriter::new(&mut storage, |_| {
        fmt_calls.set(fmt_calls.get() + 1);
        Err(io::Error::new(io::ErrorKind::WriteZero, "fmt sink full"))
    })
    .unwrap();
    let err = writeln!(writer, "hello world!").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WriteZero);
    assert_eq!(fmt_calls.get(), 1);
    assert_eq!(
        write!(writer, "next").unwrap_err().kind(),
        io::ErrorKind::WriteZero
    );
    assert_eq!(fmt_calls.get(), 1);
}

#[test]
fn explicit_flush_delivers_complete_characters_and_retains_partial_scalar() {
    let mut storage = [0_u8; 8];
    let parts = RefCell::new(Vec::new());
    let mut writer = ChunkWriter::new(&mut storage, |chunk| {
        parts.borrow_mut().push(chunk.to_owned());
        Ok(())
    })
    .unwrap();

    writer.flush().unwrap();
    writer.write_all(b"Hello\xf0").unwrap();
    assert_eq!(writer.recover(), None);
    writer.flush().unwrap();
    assert_eq!(*parts.borrow(), ["Hello"]);

    writer.write_all(b"\x9f\xa6").unwrap();
    writer.flush().unwrap();
    assert_eq!(*parts.borrow(), ["Hello"]);

    writer.write_all(b"\x80!").unwrap();
    writer.flush().unwrap();
    assert_eq!(*parts.borrow(), ["Hello", "🦀!"]);

    writer.flush().unwrap();
    writer.finish().unwrap();
    assert_eq!(*parts.borrow(), ["Hello", "🦀!"]);
}

#[test]
fn finish_rejects_incomplete_trailing_scalar_and_allows_one_time_recovery() {
    let mut storage = [0_u8; 4];
    let parts = RefCell::new(Vec::new());
    let mut writer = ChunkWriter::new(&mut storage, |chunk| {
        parts.borrow_mut().push(chunk.to_owned());
        Ok(())
    })
    .unwrap();

    writer.write_all(b"abcdxy\xc3").unwrap();
    assert_eq!(*parts.borrow(), ["abcd"]);

    let err = writer.finish().unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    let detail = err
        .get_ref()
        .and_then(|e| e.downcast_ref::<StreamUtf8Error>())
        .copied()
        .expect("InvalidData error must wrap StreamUtf8Error");
    assert_eq!(detail.valid_up_to(), 6);
    assert_eq!(detail.error_len(), None);
    assert_eq!(err.to_string(), detail.to_string());
    assert_eq!(
        *err.into_inner()
            .unwrap()
            .downcast::<StreamUtf8Error>()
            .unwrap(),
        detail
    );
    // Buffered text must NOT have been sent to the sink when finish failed.
    assert_eq!(*parts.borrow(), ["abcd"]);

    assert_eq!(writer.recover(), Some("xy"));
    assert_eq!(writer.recover(), None);

    // Subsequent calls remain fail-closed with the original StreamUtf8Error.
    for follow_up in [
        writer.write(b"more").map(|_| ()),
        writer.write(b"").map(|_| ()),
        writer.flush(),
        writer.finish(),
    ] {
        let err = follow_up.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        let again = err
            .get_ref()
            .and_then(|e| e.downcast_ref::<StreamUtf8Error>())
            .copied();
        assert_eq!(again, Some(detail));
    }
}

fn check_invalid_utf8_split(input: &[u8], cap: usize, split: usize) {
    let expected = std::str::from_utf8(input).unwrap_err();
    let prefix = std::str::from_utf8(&input[..expected.valid_up_to()]).unwrap();
    let mut expected_parts: Vec<_> = chunk_str(prefix, cap).unwrap().collect();
    let expected_pending = if expected_parts.last().is_some_and(|part| part.len() < cap) {
        expected_parts.pop()
    } else {
        None
    };

    let mut storage = vec![0_u8; cap];
    let delivered = RefCell::new(Vec::new());
    let mut writer = ChunkWriter::new(&mut storage, |chunk| {
        delivered.borrow_mut().push(chunk.to_owned());
        Ok(())
    })
    .unwrap();

    let first = writer.write(&input[..split]);
    let first_bad = std::str::from_utf8(&input[..split]).is_err_and(|e| e.error_len().is_some());
    assert_eq!(first.is_err(), first_bad);
    let written = first.and_then(|n| {
        assert_eq!(n, split);
        writer.write(&input[split..])
    });
    assert_eq!(written.is_err(), expected.error_len().is_some());
    let err = written
        .and_then(|n| {
            assert_eq!(n, input.len() - split);
            writer.finish()
        })
        .unwrap_err();

    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    let detail = err
        .get_ref()
        .and_then(|e| e.downcast_ref::<StreamUtf8Error>())
        .copied()
        .expect("expected StreamUtf8Error source");
    assert_eq!(detail.valid_up_to(), expected.valid_up_to() as u64);
    assert_eq!(detail.error_len().map(usize::from), expected.error_len());
    assert_eq!(err.to_string(), detail.to_string());
    assert_eq!(*delivered.borrow(), expected_parts);

    assert_eq!(writer.recover(), expected_pending);
    assert_eq!(writer.recover(), None);

    for follow_up in [
        writer.write(b"more").map(|_| ()),
        writer.write(b"").map(|_| ()),
        writer.flush(),
        writer.finish(),
    ] {
        let again = follow_up.unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            again
                .get_ref()
                .and_then(|e| e.downcast_ref::<StreamUtf8Error>())
                .copied(),
            Some(detail)
        );
    }
}

#[test]
fn malformed_utf8_fails_immediately_and_recovers_only_undelivered_valid_text() {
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
                check_invalid_utf8_split(input, cap, split);
            }
        }
    }
}

#[test]
fn flushed_text_is_counted_in_error_offset_but_never_recovered() {
    let mut storage = [0_u8; 8];
    let flushed = RefCell::new(Vec::new());
    let mut writer = ChunkWriter::new(&mut storage, |chunk| {
        flushed.borrow_mut().push(chunk.to_owned());
        Ok(())
    })
    .unwrap();

    writer.write_all(b"sent\xc3").unwrap();
    writer.flush().unwrap();
    assert_eq!(*flushed.borrow(), ["sent"]);

    writer.write_all(b"\xa9\xe2").unwrap();
    let err = writer.write(b"\x82!").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    let detail = err
        .get_ref()
        .and_then(|e| e.downcast_ref::<StreamUtf8Error>())
        .copied()
        .unwrap();
    assert_eq!(detail.valid_up_to(), 6);
    assert_eq!(detail.error_len(), Some(2));
    assert_eq!(writer.recover(), Some("é"));
    assert_eq!(writer.recover(), None);
}

#[test]
fn sink_error_mid_write_stops_immediately_and_latches_fail_closed() {
    let mut storage = [0_u8; 4];
    let calls = Cell::new(0_usize);
    let delivered = RefCell::new(Vec::new());
    let mut writer = ChunkWriter::new(&mut storage, |chunk| {
        let count = calls.get() + 1;
        calls.set(count);
        if count == 2 {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "secret-sink-failure-detail",
            ));
        }
        delivered.borrow_mut().push(chunk.to_owned());
        Ok(())
    })
    .unwrap();

    // Single write contains 3 full 4-byte chunks: chunk 1 succeeds, chunk 2 fails,
    // chunk 3 must NEVER be emitted.
    let err = writer.write(b"abcdefghijkl").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(err.to_string(), "secret-sink-failure-detail");
    assert_eq!(calls.get(), 2);
    assert_eq!(*delivered.borrow(), ["abcd"]);
    assert_eq!(writer.recover(), None);

    // Every subsequent operation fails closed without invoking the sink or leaking
    // the original sink error payload message.
    for follow_up in [
        writer.write(b"mnop").map(|_| ()),
        writer.write(b"").map(|_| ()),
        writer.write_all(b"qrst"),
        writer.write_all(b""),
        writer.flush(),
        writer.finish(),
    ] {
        let latched = follow_up.unwrap_err();
        assert_eq!(latched.kind(), io::ErrorKind::BrokenPipe);
        assert!(!latched.to_string().contains("secret-sink-failure-detail"));
    }
    assert_eq!(calls.get(), 2);
    assert_eq!(*delivered.borrow(), ["abcd"]);
}

#[test]
fn sink_error_on_overflow_flush_and_finish_latches_without_reinvoking_sink() {
    // 1. Sink fails when flushing buffered text to make room for an overflowing scalar.
    {
        let mut storage = [0_u8; 4];
        let calls = Cell::new(0_usize);
        let mut writer = ChunkWriter::new(&mut storage, |chunk| {
            calls.set(calls.get() + 1);
            assert_eq!(chunk, "abc");
            Err(io::Error::new(io::ErrorKind::WriteZero, "disk full"))
        })
        .unwrap();

        writer.write_all(b"abc").unwrap();
        let err = writer.write("é!".as_bytes()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WriteZero);
        assert_eq!(calls.get(), 1);
        assert_eq!(writer.recover(), None);
        assert_eq!(
            writer.finish().unwrap_err().kind(),
            io::ErrorKind::WriteZero
        );
        assert_eq!(calls.get(), 1);
    }

    // 2. Sink fails during explicit flush() while holding a partial scalar in carry.
    {
        let mut storage = [0_u8; 8];
        let calls = Cell::new(0_usize);
        let mut writer = ChunkWriter::new(&mut storage, |chunk| {
            calls.set(calls.get() + 1);
            assert_eq!(chunk, "hello");
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
        })
        .unwrap();

        writer.write_all(b"hello\xc3").unwrap();
        let err = writer.flush().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(calls.get(), 1);
        assert_eq!(writer.recover(), None);
        assert_eq!(
            writer.write(b"\xa9").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            writer.finish().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(calls.get(), 1);
    }

    // 3. Sink fails during finish() on the final buffered chunk.
    {
        let mut storage = [0_u8; 8];
        let calls = Cell::new(0_usize);
        let mut writer = ChunkWriter::new(&mut storage, |chunk| {
            calls.set(calls.get() + 1);
            assert_eq!(chunk, "tail");
            Err(io::Error::new(io::ErrorKind::ConnectionReset, "reset"))
        })
        .unwrap();

        writer.write_all(b"tail").unwrap();
        let err = writer.finish().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
        assert_eq!(calls.get(), 1);
        assert_eq!(writer.recover(), None);
        assert_eq!(
            writer.finish().unwrap_err().kind(),
            io::ErrorKind::ConnectionReset
        );
        assert_eq!(
            writer.write(b"x").unwrap_err().kind(),
            io::ErrorKind::ConnectionReset
        );
        assert_eq!(calls.get(), 1);
    }
}

#[test]
fn sink_interrupted_error_never_loops_in_write_all_or_io_copy() {
    // Direct write_all returns the sink's Interrupted error immediately without
    // retrying or duplicating earlier chunks, and subsequent calls map Interrupted -> Other.
    let mut storage = [0_u8; 4];
    let calls = Cell::new(0_usize);
    let delivered = RefCell::new(Vec::new());
    let mut writer = ChunkWriter::new(&mut storage, |chunk| {
        let count = calls.get() + 1;
        calls.set(count);
        if count == 2 {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "sink eintr"));
        }
        delivered.borrow_mut().push(chunk.to_owned());
        Ok(())
    })
    .unwrap();

    let err = writer.write_all(b"abcdefghijkl").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert_eq!(calls.get(), 2);
    assert_eq!(*delivered.borrow(), ["abcd"]);

    let latched = writer.write_all(b"more").unwrap_err();
    assert_eq!(latched.kind(), io::ErrorKind::Other);
    assert_eq!(writer.finish().unwrap_err().kind(), io::ErrorKind::Other);
    assert_eq!(calls.get(), 2);

    // Same guarantee through io::copy.
    let copy_calls = Cell::new(0_usize);
    let mut writer = ChunkWriter::new(&mut storage, |_| {
        copy_calls.set(copy_calls.get() + 1);
        Err(io::Error::new(io::ErrorKind::Interrupted, "sink eintr"))
    })
    .unwrap();
    let err = io::copy(&mut Cursor::new(b"abcdefgh"), &mut writer).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert_eq!(copy_calls.get(), 1);
    assert_eq!(writer.flush().unwrap_err().kind(), io::ErrorKind::Other);
    assert_eq!(copy_calls.get(), 1);
}

#[test]
fn accessors_sink_sink_mut_and_into_inner_work_and_drop_does_not_emit() {
    let mut storage = [0_u8; 4];
    let log = RefCell::new(Vec::<String>::new());
    let emit = |chunk: &str| -> io::Result<()> {
        log.borrow_mut().push(chunk.to_owned());
        Ok(())
    };
    let mut writer = ChunkWriter::new(&mut storage, emit).unwrap();
    assert_eq!(writer.max_bytes(), 4);
    writer.write_all(b"abcd").unwrap();
    writer.write_all(b"ef").unwrap();

    // `sink()` and `sink_mut()` expose the underlying sink without disturbing buffered bytes.
    (writer.sink())("direct-ref").unwrap();
    (writer.sink_mut())("direct-mut").unwrap();

    // Taking `into_inner()` before `finish()` discards buffered "ef" without invoking the sink.
    let sink = writer.into_inner();
    assert_eq!(*log.borrow(), ["abcd", "direct-ref", "direct-mut"]);

    sink("after-into-inner").unwrap();
    assert_eq!(
        *log.borrow(),
        ["abcd", "direct-ref", "direct-mut", "after-into-inner"]
    );
}

#[test]
fn debug_reports_only_metadata_and_hides_buffers_carry_sink_and_error_messages() {
    fn snapshot(value: &impl std::fmt::Debug) -> String {
        format!("{value:?} {value:#?}")
    }

    let mut left_buf = [0xAA_u8; 8];
    let mut right_buf = [0xBB_u8; 8];
    let mut left_out = Vec::new();
    let mut right_out = Vec::new();

    let mut left = ChunkWriter::new(&mut left_buf, |chunk| {
        left_out.push(chunk.to_owned());
        Ok(())
    })
    .unwrap();
    let mut right = ChunkWriter::new(&mut right_buf, |chunk| {
        right_out.push(chunk.to_owned());
        Ok(())
    })
    .unwrap();

    // Different buffered text, different untouched backing bytes, different 2-byte carry.
    left.write_all(b"secret\xf0\x9f").unwrap();
    right.write_all(b"PUBLIC\xe2\x82").unwrap();
    let left_snap = snapshot(&left);
    let right_snap = snapshot(&right);
    assert_eq!(left_snap, right_snap);
    assert!(!left_snap.contains("secret"));
    assert!(!right_snap.contains("PUBLIC"));

    // After UTF-8 error with buffered prefix, Debug still hides buffered text.
    let mut err_buf = [0_u8; 8];
    let mut err_writer = ChunkWriter::new(&mut err_buf, unexpected_chunk).unwrap();
    let _ = err_writer.write(b"topsec\xff").unwrap_err();
    let err_snap = snapshot(&err_writer);
    assert!(!err_snap.contains("topsec"));
    assert!(err_snap.contains("InvalidUtf8"));
    assert_eq!(err_writer.recover(), Some("topsec"));

    // After sink error with sensitive message, Debug includes only ErrorKind, never payload text.
    let mut sink_buf = [0_u8; 4];
    let mut sink_writer = ChunkWriter::new(&mut sink_buf, |_| {
        Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "private-credential-leak",
        ))
    })
    .unwrap();
    let _ = sink_writer.write(b"abcd").unwrap_err();
    let sink_snap = snapshot(&sink_writer);
    assert!(sink_snap.contains("BrokenPipe"));
    assert!(!sink_snap.contains("private-credential-leak"));
    assert!(!sink_snap.contains("abcd"));
}

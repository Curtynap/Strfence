use core::ffi::CStr;
use core::ptr;

use strfence_ffi::*;

#[test]
fn version_and_status_names_never_contain_payload() {
    let ver = unsafe { CStr::from_ptr(strfence_version()) }
        .to_str()
        .unwrap();
    assert_eq!(ver, "0.0.4");

    for status in [
        StrfenceStatus::Ok,
        StrfenceStatus::NullPointer,
        StrfenceStatus::LengthOverflow,
        StrfenceStatus::InvalidArgument,
        StrfenceStatus::InvalidUtf8,
        StrfenceStatus::ZeroLimit,
        StrfenceStatus::CharacterTooWide,
        StrfenceStatus::BufferTooSmall,
        StrfenceStatus::OffsetOverflow,
        StrfenceStatus::StreamFinished,
        StrfenceStatus::InternalError,
    ] {
        let name = unsafe { CStr::from_ptr(strfence_status_name(status)) }
            .to_str()
            .unwrap();
        assert!(!name.is_empty());
        assert!(name.is_ascii());
    }
}

#[test]
fn null_overflow_and_misaligned_pointer_contracts() {
    let mut res = StrfenceClampResult::default();
    let mut err = StrfenceUtf8Error::default();
    let valid = b"caf\xc3\xa9";

    // Strict non-null even when len == 0
    assert_eq!(
        unsafe { strfence_truncate_utf8(ptr::null(), 0, 4, &mut res, &mut err) },
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        unsafe {
            strfence_truncate_utf8(valid.as_ptr(), valid.len(), 4, ptr::null_mut(), &mut err)
        },
        StrfenceStatus::NullPointer
    );

    // Length overflow (> isize::MAX)
    assert_eq!(
        unsafe { strfence_truncate_utf8(valid.as_ptr(), usize::MAX, 4, &mut res, &mut err) },
        StrfenceStatus::LengthOverflow
    );

    // Misaligned output pointer
    let mut raw_buf = [0_u8; core::mem::size_of::<StrfenceClampResult>() + 16];
    let unaligned_ptr = unsafe { raw_buf.as_mut_ptr().add(1) }.cast::<StrfenceClampResult>();
    assert_eq!(
        unsafe { strfence_truncate_utf8(valid.as_ptr(), valid.len(), 4, unaligned_ptr, &mut err) },
        StrfenceStatus::InvalidArgument
    );

    // Overlapping src and dst rejected on write_into
    let mut overlap_buf = *b"a\"b\0\0\0\0\0";
    let mut write_res = StrfenceEscapedWriteResult::default();
    assert_eq!(
        unsafe {
            strfence_json_write_into(
                overlap_buf.as_mut_ptr(),
                overlap_buf.len(),
                overlap_buf.as_ptr(),
                3,
                &mut write_res,
                &mut err,
            )
        },
        StrfenceStatus::InvalidArgument
    );

    // Destroying NULL handles is safe
    unsafe {
        strfence_utf8_validator_free(ptr::null_mut());
        strfence_stream_clamper_free(ptr::null_mut());
        strfence_stream_chunker_free(ptr::null_mut());
    }
}

#[test]
fn truncate_and_suffix_clamp_and_utf8_error_distinction() {
    let input = "café world".as_bytes();
    let mut res = StrfenceClampResult::default();
    let mut err = StrfenceUtf8Error::default();

    assert_eq!(
        unsafe { strfence_truncate_utf8(input.as_ptr(), input.len(), 4, &mut res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(&input[..res.retained_len], b"caf");
    assert_eq!(res.original_len, input.len());
    assert_eq!(res.dropped_bytes, input.len() - 3);
    assert!(res.was_truncated);

    assert_eq!(
        unsafe {
            strfence_clamp_utf8_for_suffix(input.as_ptr(), input.len(), 7, 3, &mut res, &mut err)
        },
        StrfenceStatus::Ok
    );
    assert_eq!(&input[..res.retained_len], b"caf");
    assert!(res.was_truncated);

    // Invalid UTF-8 sequence beyond cap -> is_incomplete == false, error_len == 1
    let bad = b"okay\xff";
    assert_eq!(
        unsafe { strfence_truncate_utf8(bad.as_ptr(), bad.len(), 2, &mut res, &mut err) },
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!(err.valid_up_to, 4);
    assert_eq!(err.error_len, 1);
    assert!(!err.is_incomplete);

    // Incomplete trailing UTF-8 sequence -> is_incomplete == true, error_len == 0
    let incomplete = b"ok\xf0\x9f\xa6";
    assert_eq!(
        unsafe {
            strfence_truncate_utf8(incomplete.as_ptr(), incomplete.len(), 1, &mut res, &mut err)
        },
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!(err.valid_up_to, 2);
    assert_eq!(err.error_len, 0);
    assert!(err.is_incomplete);
}

#[test]
fn chunk_cursor_upfront_errors_and_lossless_iteration() {
    let mut cursor = StrfenceChunkCursor {
        base: ptr::null(),
        total_len: 0,
        offset: 0,
        max_bytes: 0,
        magic: 0,
    };
    let mut err = StrfenceChunkError::default();
    let mut span = StrfenceChunkSpan {
        ptr: ptr::null(),
        offset: 0,
        len: 0,
    };
    let mut has_chunk = false;

    // Uninitialized cursor rejected
    assert_eq!(
        unsafe { strfence_chunk_cursor_next(&mut cursor, &mut span, &mut has_chunk) },
        StrfenceStatus::InvalidArgument
    );

    // ZeroLimit upfront
    let sample = "Go🦀!".as_bytes();
    assert_eq!(
        unsafe {
            strfence_chunk_utf8_init(&mut cursor, sample.as_ptr(), sample.len(), 0, &mut err)
        },
        StrfenceStatus::ZeroLimit
    );

    // CharacterTooWide upfront
    assert_eq!(
        unsafe {
            strfence_chunk_utf8_init(&mut cursor, sample.as_ptr(), sample.len(), 3, &mut err)
        },
        StrfenceStatus::CharacterTooWide
    );
    assert_eq!(err.offset, 2);
    assert_eq!(err.required, 4);
    assert_eq!(err.limit, 3);

    // InvalidUtf8 upfront
    let bad = b"ab\x80";
    assert_eq!(
        unsafe { strfence_chunk_utf8_init(&mut cursor, bad.as_ptr(), bad.len(), 4, &mut err) },
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!(err.utf8.valid_up_to, 2);
    assert_eq!(err.utf8.error_len, 1);
    assert!(!err.utf8.is_incomplete);

    // Lossless chunk iteration
    let text = "café!🦀".as_bytes();
    assert_eq!(
        unsafe { strfence_chunk_utf8_init(&mut cursor, text.as_ptr(), text.len(), 4, &mut err) },
        StrfenceStatus::Ok
    );
    let mut rebuilt = Vec::new();
    let mut chunks = Vec::new();
    loop {
        assert_eq!(
            unsafe { strfence_chunk_cursor_next(&mut cursor, &mut span, &mut has_chunk) },
            StrfenceStatus::Ok
        );
        if !has_chunk {
            break;
        }
        let slice = unsafe { core::slice::from_raw_parts(span.ptr, span.len) };
        assert_eq!(span.ptr, unsafe { text.as_ptr().add(span.offset) });
        chunks.push(core::str::from_utf8(slice).unwrap().to_owned());
        rebuilt.extend_from_slice(slice);
    }
    assert_eq!(rebuilt, text);
    assert_eq!(chunks, ["caf", "é!", "🦀"]);
}

#[test]
fn streaming_validator_and_clamper_lifecycle() {
    // Validator
    let val = strfence_utf8_validator_new();
    assert!(!val.is_null());
    let mut total = 0_u64;
    let mut err = StrfenceStreamUtf8Error::default();

    assert_eq!(
        unsafe { strfence_utf8_validator_push(val, b"ok \xf0\x9f".as_ptr(), 5, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_utf8_validator_total_bytes(val, &mut total) },
        StrfenceStatus::Ok
    );
    assert_eq!(total, 5);

    assert_eq!(
        unsafe { strfence_utf8_validator_push(val, b"\xa6\x80!".as_ptr(), 3, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_utf8_validator_finish(val, &mut total, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(total, 8);
    // Subsequent finish/push reports StreamFinished
    assert_eq!(
        unsafe { strfence_utf8_validator_finish(val, &mut total, &mut err) },
        StrfenceStatus::StreamFinished
    );
    assert_eq!(
        unsafe { strfence_utf8_validator_push(val, b"x".as_ptr(), 1, &mut err) },
        StrfenceStatus::StreamFinished
    );
    unsafe { strfence_utf8_validator_free(val) };

    // Incomplete EOF in validator
    let val_inc = strfence_utf8_validator_new();
    assert_eq!(
        unsafe { strfence_utf8_validator_push(val_inc, b"ab\xc3".as_ptr(), 3, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_utf8_validator_finish(val_inc, &mut total, &mut err) },
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!(err.valid_up_to, 2);
    assert_eq!(err.error_len, 0);
    assert!(err.is_incomplete);
    unsafe { strfence_utf8_validator_free(val_inc) };

    // StreamClamper (zero-capacity and normal capacity)
    let zero_clamper = strfence_stream_clamper_new(0);
    assert!(!zero_clamper.is_null());
    let mut clamp_res = StrfenceStreamClampResult::default();
    assert_eq!(
        unsafe { strfence_stream_clamper_push(zero_clamper, b"hello".as_ptr(), 5, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_stream_clamper_finish(zero_clamper, &mut clamp_res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(clamp_res.retained_len, 0);
    assert_eq!(clamp_res.original_len, 5);
    assert_eq!(clamp_res.dropped_bytes, 5);
    assert!(clamp_res.was_truncated);
    let mut data_ptr: *const u8 = ptr::null();
    let mut data_len = 99_usize;
    assert_eq!(
        unsafe { strfence_stream_clamper_data(zero_clamper, &mut data_ptr, &mut data_len) },
        StrfenceStatus::Ok
    );
    assert!(!data_ptr.is_null());
    assert_eq!(data_len, 0);
    unsafe { strfence_stream_clamper_free(zero_clamper) };

    // Normal clamper splitting "é" across buffer cap
    let clamper = strfence_stream_clamper_new(4);
    assert!(!clamper.is_null());
    let mut cap = 0_usize;
    assert_eq!(
        unsafe { strfence_stream_clamper_max_bytes(clamper, &mut cap) },
        StrfenceStatus::Ok
    );
    assert_eq!(cap, 4);
    assert_eq!(
        unsafe { strfence_stream_clamper_push(clamper, b"caf\xc3".as_ptr(), 4, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_stream_clamper_push(clamper, b"\xa9 world".as_ptr(), 7, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_stream_clamper_total_bytes(clamper, &mut total) },
        StrfenceStatus::Ok
    );
    assert_eq!(total, 11);
    assert_eq!(
        unsafe { strfence_stream_clamper_finish(clamper, &mut clamp_res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(clamp_res.retained_len, 3);
    assert_eq!(clamp_res.original_len, 11);
    assert_eq!(clamp_res.dropped_bytes, 8);
    assert!(clamp_res.was_truncated);

    assert_eq!(
        unsafe { strfence_stream_clamper_data(clamper, &mut data_ptr, &mut data_len) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { core::slice::from_raw_parts(data_ptr, data_len) },
        b"caf"
    );

    let mut copy_buf = [0_u8; 4];
    let mut written = 0_usize;
    assert_eq!(
        unsafe { strfence_stream_clamper_copy(clamper, copy_buf.as_mut_ptr(), 2, &mut written) },
        StrfenceStatus::BufferTooSmall
    );
    assert_eq!(
        unsafe {
            strfence_stream_clamper_copy(
                clamper,
                copy_buf.as_mut_ptr(),
                copy_buf.len(),
                &mut written,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(&copy_buf[..written], b"caf");
    unsafe { strfence_stream_clamper_free(clamper) };
}

unsafe extern "C" fn collect_chunk(
    chunk: *const u8,
    chunk_len: usize,
    user_data: *mut core::ffi::c_void,
) {
    let acc = unsafe { &mut *user_data.cast::<Vec<String>>() };
    let slice = unsafe { core::slice::from_raw_parts(chunk, chunk_len) };
    acc.push(core::str::from_utf8(slice).unwrap().to_owned());
}

unsafe extern "C" fn reentrant_callback(
    _chunk: *const u8,
    _chunk_len: usize,
    user_data: *mut core::ffi::c_void,
) {
    let (handle, status_out) =
        unsafe { &mut *user_data.cast::<(*mut StrfenceStreamChunker, StrfenceStatus)>() };
    let mut err = StrfenceStreamChunkError::default();
    *status_out =
        unsafe { strfence_stream_chunker_flush(*handle, None, ptr::null_mut(), &mut err) };
}

#[test]
fn streaming_chunker_callback_pull_recover_and_reentrancy() {
    let mut status = StrfenceStatus::Ok;
    let mut err = StrfenceStreamChunkError::default();

    // Reject buffer < 4
    let too_small = unsafe { strfence_stream_chunker_new(3, &mut status, &mut err) };
    assert!(too_small.is_null());
    assert_eq!(status, StrfenceStatus::BufferTooSmall);
    assert_eq!(err.provided_bytes, 3);

    // Callback mode
    let cb_chunker = unsafe { strfence_stream_chunker_new(4, &mut status, &mut err) };
    assert!(!cb_chunker.is_null());
    assert_eq!(status, StrfenceStatus::Ok);
    let mut collected: Vec<String> = Vec::new();
    let ctx = (&raw mut collected).cast::<core::ffi::c_void>();

    assert_eq!(
        unsafe {
            strfence_stream_chunker_push(
                cb_chunker,
                b"caf\xc3".as_ptr(),
                4,
                Some(collect_chunk),
                ctx,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_stream_chunker_flush(cb_chunker, Some(collect_chunk), ctx, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(collected, ["caf"]);
    assert_eq!(
        unsafe {
            strfence_stream_chunker_push(
                cb_chunker,
                b"\xa9!".as_ptr(),
                2,
                Some(collect_chunk),
                ctx,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_stream_chunker_finish(cb_chunker, Some(collect_chunk), ctx, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(collected, ["caf", "é!"]);
    let mut total = 0_u64;
    assert_eq!(
        unsafe { strfence_stream_chunker_total_bytes(cb_chunker, &mut total) },
        StrfenceStatus::Ok
    );
    assert_eq!(total, 6);
    unsafe { strfence_stream_chunker_free(cb_chunker) };

    // Pull mode + one-shot recover
    let pull = unsafe { strfence_stream_chunker_new(4, &mut status, &mut err) };
    assert!(!pull.is_null());
    assert_eq!(
        unsafe {
            strfence_stream_chunker_push(
                pull,
                b"abcdef\xff".as_ptr(),
                7,
                None,
                ptr::null_mut(),
                &mut err,
            )
        },
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!(err.utf8.valid_up_to, 6);
    assert_eq!(err.utf8.error_len, 1);
    assert!(!err.utf8.is_incomplete);

    assert_eq!(
        unsafe { strfence_stream_chunker_total_bytes(pull, &mut total) },
        StrfenceStatus::Ok
    );
    assert_eq!(total, 6);

    let mut ptr_out: *const u8 = ptr::null();
    let mut len_out = 0_usize;
    let mut has = false;
    assert_eq!(
        unsafe { strfence_stream_chunker_next_chunk(pull, &mut ptr_out, &mut len_out, &mut has) },
        StrfenceStatus::Ok
    );
    assert!(has);
    assert_eq!(
        unsafe { core::slice::from_raw_parts(ptr_out, len_out) },
        b"abcd"
    );
    assert_eq!(
        unsafe { strfence_stream_chunker_next_chunk(pull, &mut ptr_out, &mut len_out, &mut has) },
        StrfenceStatus::Ok
    );
    assert!(!has);

    assert_eq!(
        unsafe { strfence_stream_chunker_recover(pull, &mut ptr_out, &mut len_out, &mut has) },
        StrfenceStatus::Ok
    );
    assert!(has);
    assert_eq!(
        unsafe { core::slice::from_raw_parts(ptr_out, len_out) },
        b"ef"
    );
    assert_eq!(
        unsafe { strfence_stream_chunker_recover(pull, &mut ptr_out, &mut len_out, &mut has) },
        StrfenceStatus::Ok
    );
    assert!(!has);
    unsafe { strfence_stream_chunker_free(pull) };

    // Re-entrant callback guard
    let guard_chunker = unsafe { strfence_stream_chunker_new(4, &mut status, &mut err) };
    let mut state = (guard_chunker, StrfenceStatus::Ok);
    assert_eq!(
        unsafe {
            strfence_stream_chunker_push(
                guard_chunker,
                b"abcd".as_ptr(),
                4,
                Some(reentrant_callback),
                (&raw mut state).cast(),
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(state.1, StrfenceStatus::InvalidArgument);
    unsafe { strfence_stream_chunker_free(guard_chunker) };
}

#[test]
fn preview_utf16_wire_cstr_and_hygiene_modules() {
    let mut err = StrfenceUtf8Error::default();

    // Preview
    let lines = b"alpha\r\nbeta\r\ngamma";
    let mut clamp_res = StrfenceClampResult::default();
    assert_eq!(
        unsafe {
            strfence_preview_clamp_lines(lines.as_ptr(), lines.len(), 9, &mut clamp_res, &mut err)
        },
        StrfenceStatus::Ok
    );
    assert_eq!(&lines[..clamp_res.retained_len], b"alpha");
    assert_eq!(
        unsafe {
            strfence_preview_clamp_lines_for_suffix(
                b"one\ntwo\nthree".as_ptr(),
                13,
                10,
                4,
                &mut clamp_res,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(clamp_res.retained_len, 3);
    assert_eq!(
        unsafe {
            strfence_preview_clamp_max_lines(
                lines.as_ptr(),
                lines.len(),
                2,
                100,
                &mut clamp_res,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(&lines[..clamp_res.retained_len], b"alpha\r\nbeta");

    let words = "café latte espresso".as_bytes();
    assert_eq!(
        unsafe {
            strfence_preview_clamp_words(words.as_ptr(), words.len(), 10, &mut clamp_res, &mut err)
        },
        StrfenceStatus::Ok
    );
    assert_eq!(&words[..clamp_res.retained_len], "café".as_bytes());
    assert_eq!(
        unsafe {
            strfence_preview_clamp_words_for_suffix(
                b"hello world!".as_ptr(),
                12,
                10,
                3,
                &mut clamp_res,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(clamp_res.retained_len, 5);

    // UTF-16
    let u16_src = "a🦀b".as_bytes();
    let mut u16_len = 0_usize;
    assert_eq!(
        unsafe { strfence_utf16_len(u16_src.as_ptr(), u16_src.len(), &mut u16_len, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(u16_len, 4);
    let mut u16_res = StrfenceUtf16ClampResult::default();
    assert_eq!(
        unsafe { strfence_utf16_clamp(u16_src.as_ptr(), u16_src.len(), 2, &mut u16_res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(u16_res.retained_len, 1);
    assert_eq!(u16_res.utf16_len, 1);
    assert_eq!(
        unsafe {
            strfence_utf16_clamp_for_suffix(
                "日本語!".as_bytes().as_ptr(),
                10,
                3,
                1,
                &mut u16_res,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(u16_res.retained_len, 6);
    assert_eq!(u16_res.utf16_len, 2);

    // JSON
    let mut esc_len = 0_usize;
    let mut json_res = StrfenceEscapedClampResult::default();
    let mut json_write = StrfenceEscapedWriteResult::default();
    let mut out_buf = [0_u8; 32];
    let json_nul = [b'a', 0];
    assert_eq!(
        unsafe {
            strfence_json_escaped_len(json_nul.as_ptr(), json_nul.len(), &mut esc_len, &mut err)
        },
        StrfenceStatus::Ok
    );
    assert_eq!(esc_len, 7);
    assert_eq!(
        unsafe { strfence_json_clamp(b"a\"bc".as_ptr(), 4, 3, &mut json_res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(json_res.retained_len, 2);
    assert_eq!(json_res.escaped_len, 3);
    assert_eq!(
        unsafe {
            strfence_json_clamp_for_suffix(b"a\"bc".as_ptr(), 4, 4, 3, &mut json_res, &mut err)
        },
        StrfenceStatus::Ok
    );
    assert_eq!(json_res.retained_len, 1);
    assert_eq!(
        unsafe {
            strfence_json_write_into(
                out_buf.as_mut_ptr(),
                6,
                "a\"🦀".as_bytes().as_ptr(),
                6,
                &mut json_write,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(&out_buf[..json_write.written_bytes], b"a\\\"");

    // CSV
    let mut needs_q = false;
    let mut csv_res = StrfenceCsvClampResult::default();
    let mut csv_write = StrfenceCsvWriteResult::default();
    assert_eq!(
        unsafe { strfence_csv_needs_quoting(b"a,b".as_ptr(), 3, &mut needs_q, &mut err) },
        StrfenceStatus::Ok
    );
    assert!(needs_q);
    assert_eq!(
        unsafe { strfence_csv_field_len(b"a\"b".as_ptr(), 3, &mut esc_len, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(esc_len, 6);
    assert_eq!(
        unsafe { strfence_csv_clamp(b"a,b".as_ptr(), 3, 4, &mut csv_res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(csv_res.retained_len, 2);
    assert!(csv_res.needs_quoting);
    assert_eq!(
        unsafe {
            strfence_csv_clamp_for_suffix(b"a,bcdef".as_ptr(), 7, 8, 3, &mut csv_res, &mut err)
        },
        StrfenceStatus::Ok
    );
    assert_eq!(csv_res.retained_len, 3);
    assert_eq!(csv_res.encoded_len, 5);
    assert_eq!(
        unsafe {
            strfence_csv_write_into(
                out_buf.as_mut_ptr(),
                5,
                b"a\"b".as_ptr(),
                3,
                &mut csv_write,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(&out_buf[..csv_write.written_bytes], b"\"a\"\"\"");
    assert!(csv_write.quoted);

    // URL
    let mut url_res = StrfenceUrlClampResult::default();
    let mut url_write = StrfenceUrlWriteResult::default();
    assert_eq!(
        unsafe { strfence_url_percent_encoded_len(b"a b".as_ptr(), 3, &mut esc_len, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(esc_len, 5);
    assert_eq!(
        unsafe { strfence_url_clamp("café".as_bytes().as_ptr(), 5, 8, &mut url_res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(url_res.retained_len, 3);
    assert_eq!(
        unsafe {
            strfence_url_clamp_for_suffix(
                "café!".as_bytes().as_ptr(),
                6,
                9,
                3,
                &mut url_res,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(url_res.retained_len, 3);
    assert_eq!(
        unsafe {
            strfence_url_write_into(
                out_buf.as_mut_ptr(),
                8,
                "a é".as_bytes().as_ptr(),
                4,
                &mut url_write,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(&out_buf[..url_write.written_bytes], b"a%20");

    // XML
    let mut xml_res = StrfenceXmlClampResult::default();
    let mut xml_write = StrfenceXmlWriteResult::default();
    assert_eq!(
        unsafe { strfence_xml_escaped_len(b"a&b".as_ptr(), 3, &mut esc_len, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(esc_len, 7);
    assert_eq!(
        unsafe { strfence_xml_clamp(b"a<b".as_ptr(), 3, 5, &mut xml_res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(xml_res.retained_len, 2);
    assert_eq!(
        unsafe { strfence_xml_clamp_for_suffix(b"a&bc".as_ptr(), 4, 6, 3, &mut xml_res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(xml_res.retained_len, 1);
    assert_eq!(
        unsafe {
            strfence_xml_write_into(
                out_buf.as_mut_ptr(),
                8,
                "a&🦀".as_bytes().as_ptr(),
                6,
                &mut xml_write,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(&out_buf[..xml_write.written_bytes], b"a&amp;");

    // CStr
    let mut cstr_res = StrfenceCStrWriteResult::default();
    let mut nul_plan = StrfenceNulSanitizedPlan::default();
    let mut nul_write = StrfenceNulSanitizedWriteResult::default();
    assert_eq!(
        unsafe {
            strfence_cstr_clamp_until_nul(
                "café\0tail".as_bytes().as_ptr(),
                10,
                16,
                &mut clamp_res,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(clamp_res.retained_len, 5);
    assert_eq!(
        unsafe {
            strfence_cstr_write_prefix(
                out_buf.as_mut_ptr(),
                5,
                "café".as_bytes().as_ptr(),
                5,
                &mut cstr_res,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(&out_buf[..=cstr_res.written_bytes], b"caf\0");
    assert!(cstr_res.nul_terminated);
    assert_eq!(
        unsafe {
            strfence_cstr_clamp_nul_sanitized(b"a\0b".as_ptr(), 3, 4, &mut nul_plan, &mut err)
        },
        StrfenceStatus::Ok
    );
    assert_eq!(nul_plan.retained_len, 2);
    assert_eq!(nul_plan.sanitized_len, 4);
    assert!(nul_plan.had_nul);
    assert_eq!(
        unsafe {
            strfence_cstr_clamp_nul_sanitized_for_suffix(
                b"a\0bc".as_ptr(),
                4,
                5,
                1,
                &mut nul_plan,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(nul_plan.retained_len, 2);
    assert_eq!(
        unsafe {
            strfence_cstr_write_nul_sanitized(
                out_buf.as_mut_ptr(),
                6,
                b"a\0bc".as_ptr(),
                4,
                true,
                &mut nul_write,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(&out_buf[..nul_write.written_bytes], "a\u{FFFD}b".as_bytes());
    assert_eq!(out_buf[nul_write.written_bytes], 0);
    assert!(nul_write.had_nul);
    assert!(nul_write.nul_terminated);

    // Hygiene
    let mut found = false;
    let mut m = StrfenceHygieneMatch::default();
    let bidi = "bad \u{202e}text".as_bytes();
    assert_eq!(
        unsafe {
            strfence_hygiene_contains_bidi_control(bidi.as_ptr(), bidi.len(), &mut found, &mut err)
        },
        StrfenceStatus::Ok
    );
    assert!(found);
    assert_eq!(
        unsafe { strfence_hygiene_first_bidi_control(bidi.as_ptr(), bidi.len(), &mut m, &mut err) },
        StrfenceStatus::Ok
    );
    assert!(m.found);
    assert_eq!(m.byte_offset, 4);
    assert_eq!(m.codepoint, 0x202E);

    let esc = b"red \x1b[31m";
    assert_eq!(
        unsafe {
            strfence_hygiene_contains_unsafe_display_control(
                esc.as_ptr(),
                esc.len(),
                &mut found,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert!(found);
    assert_eq!(
        unsafe {
            strfence_hygiene_first_unsafe_display_control(esc.as_ptr(), esc.len(), &mut m, &mut err)
        },
        StrfenceStatus::Ok
    );
    assert_eq!(m.byte_offset, 4);
    assert_eq!(m.codepoint, 0x1B);

    let sep = "ok\u{2028}spoof".as_bytes();
    assert_eq!(
        unsafe {
            strfence_hygiene_contains_line_separator_control(
                sep.as_ptr(),
                sep.len(),
                &mut found,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert!(found);
    assert_eq!(
        unsafe {
            strfence_hygiene_first_line_separator_control(sep.as_ptr(), sep.len(), &mut m, &mut err)
        },
        StrfenceStatus::Ok
    );
    assert_eq!(m.byte_offset, 2);
    assert_eq!(m.codepoint, 0x2028);

    let cr = b"ok\rFAKE";
    assert_eq!(
        unsafe { strfence_hygiene_contains_bare_cr(cr.as_ptr(), cr.len(), &mut found, &mut err) },
        StrfenceStatus::Ok
    );
    assert!(found);
    assert_eq!(
        unsafe { strfence_hygiene_first_bare_cr(cr.as_ptr(), cr.len(), &mut m, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(m.byte_offset, 2);
    assert_eq!(m.codepoint, u32::from('\r'));
}

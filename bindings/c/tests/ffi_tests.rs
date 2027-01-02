use core::ffi::CStr;
use core::ptr;

use strfence::markdown::{
    MarkdownChunkError, chunk_str_markdown, chunk_utf8_markdown, clamp_str_markdown_for_suffix,
};
use strfence_ffi::*;

/// Returns the integer body of `#define <name> <value>` in `text`.
fn define_value<'a>(text: &'a str, name: &str) -> &'a str {
    let prefix = format!("#define {name} ");
    text.lines()
        .find_map(|line| line.strip_prefix(prefix.as_str()))
        .unwrap_or_else(|| panic!("{name} is not defined"))
        .trim()
}

/// Returns the `version` declared by the `[package]` table of a Cargo manifest.
fn manifest_package_version(manifest: &str) -> &str {
    let after_package = manifest
        .split_once("[package]")
        .expect("manifest has a [package] table")
        .1;
    let table = after_package.split("\n[").next().unwrap_or(after_package);
    let line = table
        .lines()
        .find(|line| line.trim_start().starts_with("version"))
        .expect("[package] declares a version");
    line.split('"').nth(1).expect("version is a quoted string")
}

#[test]
fn version_and_status_names_never_contain_payload() {
    let ver = unsafe { CStr::from_ptr(strfence_version()) }
        .to_str()
        .unwrap();
    assert_eq!(ver, env!("CARGO_PKG_VERSION"));

    // Every enumerator: discriminant, checked decoder and name agree across the boundary.
    for (status, code, name) in [
        (StrfenceStatus::Ok, 0, "OK"),
        (StrfenceStatus::NullPointer, 1, "NULL_POINTER"),
        (StrfenceStatus::LengthOverflow, 2, "LENGTH_OVERFLOW"),
        (StrfenceStatus::InvalidArgument, 3, "INVALID_ARGUMENT"),
        (StrfenceStatus::InvalidUtf8, 4, "INVALID_UTF8"),
        (StrfenceStatus::ZeroLimit, 5, "ZERO_LIMIT"),
        (StrfenceStatus::CharacterTooWide, 6, "CHARACTER_TOO_WIDE"),
        (StrfenceStatus::BufferTooSmall, 7, "BUFFER_TOO_SMALL"),
        (StrfenceStatus::OffsetOverflow, 8, "OFFSET_OVERFLOW"),
        (StrfenceStatus::StreamFinished, 9, "STREAM_FINISHED"),
        (StrfenceStatus::InternalError, 10, "INTERNAL_ERROR"),
        (StrfenceStatus::LimitTooSmall, 11, "LIMIT_TOO_SMALL"),
    ] {
        assert_eq!(status as u32, code);
        assert_eq!(StrfenceStatus::from_code(code), Some(status));
        let decoded = unsafe { CStr::from_ptr(strfence_status_name(code)) }
            .to_str()
            .unwrap();
        assert_eq!(decoded, name);
        assert!(decoded.is_ascii());
    }

    // Codes outside the enum decode to a defined name instead of undefined behaviour.
    assert_eq!(StrfenceStatus::from_code(12), None);
    assert_eq!(StrfenceStatus::from_code(u32::MAX), None);
    for code in [12_u32, 13, 42, 256, 1000, 0x8000_0000, u32::MAX] {
        let name = unsafe { CStr::from_ptr(strfence_status_name(code)) }
            .to_str()
            .unwrap();
        assert_eq!(name, "UNKNOWN");
    }
}

#[test]
fn header_version_macros_match_the_manifest() {
    let components: Vec<&str> = env!("CARGO_PKG_VERSION").split('.').collect();
    assert_eq!(
        components.len(),
        3,
        "the header macros cover major.minor.patch"
    );
    let header = include_str!("../include/strfence.h");
    for (name, component) in [
        ("STRFENCE_VERSION_MAJOR", 0),
        ("STRFENCE_VERSION_MINOR", 1),
        ("STRFENCE_VERSION_PATCH", 2),
    ] {
        assert_eq!(define_value(header, name), components[component], "{name}");
    }

    // The root crate and the bindings crate move in lockstep.
    let root = include_str!("../../../Cargo.toml");
    assert_eq!(manifest_package_version(root), env!("CARGO_PKG_VERSION"));
}

#[test]
fn short_destination_writers_truncate_instead_of_buffer_too_small() {
    let mut err = StrfenceUtf8Error::default();

    // Only handles and their constructors return `STRFENCE_STATUS_BUFFER_TOO_SMALL`: every
    // `*_write_into` reports an undersized `dst` as plain truncation.
    let mut dst = [0_u8; 3];
    let mut json = StrfenceEscapedWriteResult::default();
    assert_eq!(
        unsafe {
            strfence_json_write_into(
                dst.as_mut_ptr(),
                dst.len(),
                b"a\"bcdef".as_ptr(),
                7,
                &mut json,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(json.written_bytes, 3);
    assert!(json.was_truncated);
    assert_eq!(&dst, b"a\\\"");

    let mut dst = [0_u8; 2];
    let mut csv = StrfenceCsvWriteResult::default();
    assert_eq!(
        unsafe {
            strfence_csv_write_into(
                dst.as_mut_ptr(),
                dst.len(),
                b"a\"b".as_ptr(),
                3,
                &mut csv,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    // A quoting trigger that would not fit makes CSV keep the unquoted prefix instead.
    assert_eq!(csv.written_bytes, 1);
    assert!(!csv.quoted);
    assert!(csv.was_truncated);

    // Escape sequences stay atomic: the writer stops after the last one that fits.
    let mut dst = [0_u8; 4];
    let mut url = StrfenceUrlWriteResult::default();
    assert_eq!(
        unsafe {
            strfence_url_write_into(
                dst.as_mut_ptr(),
                dst.len(),
                b"a b".as_ptr(),
                3,
                &mut url,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(url.written_bytes, 4);
    assert_eq!(&dst, b"a%20");
    assert!(url.was_truncated);

    let mut dst = [0_u8; 6];
    let mut xml = StrfenceXmlWriteResult::default();
    assert_eq!(
        unsafe {
            strfence_xml_write_into(
                dst.as_mut_ptr(),
                dst.len(),
                b"a&b".as_ptr(),
                3,
                &mut xml,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(xml.written_bytes, 6);
    assert_eq!(&dst, b"a&amp;");
    assert!(xml.was_truncated);

    // The NUL-terminated writer reserves the last byte for its terminator.
    let mut dst = [0_u8; 2];
    let mut cstr = StrfenceCStrWriteResult::default();
    assert_eq!(
        unsafe {
            strfence_cstr_write_prefix(
                dst.as_mut_ptr(),
                dst.len(),
                b"caf\xc3\xa9".as_ptr(),
                5,
                &mut cstr,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(cstr.written_bytes, 1);
    assert_eq!(&dst, b"c\0");
    assert!(cstr.nul_terminated);
    assert!(cstr.was_truncated);

    // The chunker constructors are one of the three sites that do return it
    // (`strfence_stream_clamper_copy` and `strfence_markdown_chunker_next` are the others; see
    // the clamper lifecycle test and the Markdown chunker test).
    let mut chunk_err = StrfenceStreamChunkError::default();
    let mut status = StrfenceStatus::Ok;
    assert!(unsafe { strfence_stream_chunker_new(3, &mut status, &mut chunk_err) }.is_null());
    assert_eq!(status, StrfenceStatus::BufferTooSmall);
    assert_eq!(chunk_err.provided_bytes, 3);
}

#[test]
fn clamper_new_with_status_reports_the_failure_cause() {
    // `SIZE_MAX` is above `PTRDIFF_MAX`: refused before any allocation is attempted.
    let mut status = StrfenceStatus::InvalidUtf8;
    assert!(unsafe { strfence_stream_clamper_new_with_status(usize::MAX, &mut status) }.is_null());
    assert_eq!(status, StrfenceStatus::LengthOverflow);

    // Success overwrites the caller's previous value with OK.
    status = StrfenceStatus::InternalError;
    let clamper = unsafe { strfence_stream_clamper_new_with_status(4, &mut status) };
    assert!(!clamper.is_null());
    assert_eq!(status, StrfenceStatus::Ok);
    let mut cap = 0_usize;
    assert_eq!(
        unsafe { strfence_stream_clamper_max_bytes(clamper, &mut cap) },
        StrfenceStatus::Ok
    );
    assert_eq!(cap, 4);
    unsafe { strfence_stream_clamper_free(clamper) };

    // The out-parameter is optional.
    let bare = unsafe { strfence_stream_clamper_new_with_status(4, ptr::null_mut()) };
    assert!(!bare.is_null());
    unsafe { strfence_stream_clamper_free(bare) };

    // A misaligned `out_status` cannot receive a status; the call fails and leaves it alone.
    let mut backing = aligned_in_place_storage::<1>();
    let misaligned = misaligned_ptr::<StrfenceStatus>(&mut backing);
    assert!(unsafe { strfence_stream_clamper_new_with_status(4, misaligned) }.is_null());
    assert_eq!(backing, [0]);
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
    let mut backing = aligned_in_place_storage::<8>();
    let unaligned_ptr = misaligned_ptr::<StrfenceClampResult>(&mut backing);
    assert_eq!(
        unsafe { strfence_truncate_utf8(valid.as_ptr(), valid.len(), 4, unaligned_ptr, &mut err) },
        StrfenceStatus::InvalidArgument
    );
    assert_eq!(backing, [0; 8]);

    // `out_error` is zeroed on entry, so a success leaves no trace of an earlier failure.
    err = StrfenceUtf8Error {
        valid_up_to: 7,
        error_len: 3,
        is_incomplete: true,
    };
    assert_eq!(
        unsafe { strfence_truncate_utf8(valid.as_ptr(), valid.len(), 4, &mut res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(err, StrfenceUtf8Error::default());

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
    assert_eq!((err.offset, err.required, err.limit), (0, 0, 0));

    // Lossless chunk iteration
    let text = "café!🦀".as_bytes();
    assert_eq!(
        unsafe { strfence_chunk_utf8_init(&mut cursor, text.as_ptr(), text.len(), 4, &mut err) },
        StrfenceStatus::Ok
    );
    // A refused call skips no chunk.
    let refused = unsafe {
        [
            strfence_chunk_cursor_next(&mut cursor, ptr::null_mut(), &mut has_chunk),
            strfence_chunk_cursor_next(&mut cursor, &mut span, ptr::null_mut()),
        ]
    };
    assert_eq!(refused, [StrfenceStatus::NullPointer; 2]);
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

    // A failed `init` leaves nothing to pull, even in a cursor that was live before.
    assert_eq!(
        unsafe { strfence_chunk_utf8_init(&mut cursor, bad.as_ptr(), bad.len(), 4, &mut err) },
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!(
        unsafe { strfence_chunk_cursor_next(&mut cursor, &mut span, &mut has_chunk) },
        StrfenceStatus::InvalidArgument
    );
}

#[test]
fn streaming_validator_and_clamper_lifecycle() {
    // Validator
    let val = strfence_utf8_validator_new();
    assert!(!val.is_null());
    let mut total = 9_u64;
    let mut err = StrfenceStreamUtf8Error::default();

    assert_eq!(
        unsafe { strfence_utf8_validator_total_bytes(val, &mut total) },
        StrfenceStatus::Ok
    );
    assert_eq!(total, 0);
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
        unsafe { strfence_stream_clamper_total_bytes(clamper, &mut total) },
        StrfenceStatus::Ok
    );
    assert_eq!(total, 0);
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
    // There is no text to read before `finish`.
    let mut copy_buf = [0_u8; 4];
    let mut written = 0_usize;
    let early = unsafe {
        [
            strfence_stream_clamper_data(clamper, &mut data_ptr, &mut data_len),
            strfence_stream_clamper_copy(clamper, copy_buf.as_mut_ptr(), 4, &mut written),
        ]
    };
    assert_eq!(early, [StrfenceStatus::InvalidArgument; 2]);
    assert_eq!(
        unsafe { strfence_stream_clamper_finish(clamper, &mut clamp_res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_stream_clamper_finish(clamper, &mut clamp_res, &mut err) },
        StrfenceStatus::StreamFinished
    );
    // The counter still covers the whole stream, dropped bytes included.
    assert_eq!(
        unsafe { strfence_stream_clamper_total_bytes(clamper, &mut total) },
        StrfenceStatus::Ok
    );
    assert_eq!(total, 11);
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

    // A one-byte text is copied too.
    let clamper = strfence_stream_clamper_new(4);
    finish_clamper(clamper, &[b"a"]);
    assert_eq!(
        unsafe { strfence_stream_clamper_copy(clamper, copy_buf.as_mut_ptr(), 4, &mut written) },
        StrfenceStatus::Ok
    );
    assert_eq!(&copy_buf[..written], b"a");
    unsafe { strfence_stream_clamper_free(clamper) };

    // An incomplete end of stream is latched like any other error.
    let clamper = strfence_stream_clamper_new(4);
    assert_eq!(
        unsafe { strfence_stream_clamper_push(clamper, b"ab\xc3".as_ptr(), 3, &mut err) },
        StrfenceStatus::Ok
    );
    for _ in 0..2 {
        assert_eq!(
            unsafe { strfence_stream_clamper_finish(clamper, &mut clamp_res, &mut err) },
            StrfenceStatus::InvalidUtf8
        );
        assert_eq!((err.valid_up_to, err.is_incomplete), (2, true));
    }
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

    // The chunk-limit query follows the same strict pointer contract as every other accessor.
    let mut max_bytes = 0_usize;
    assert_eq!(
        unsafe { strfence_stream_chunker_max_bytes(ptr::null(), &mut max_bytes) },
        StrfenceStatus::NullPointer
    );

    // Callback mode
    let cb_chunker = unsafe { strfence_stream_chunker_new(4, &mut status, &mut err) };
    assert!(!cb_chunker.is_null());
    assert_eq!(status, StrfenceStatus::Ok);
    assert_chunker_max_bytes(cb_chunker, 4);
    assert_eq!(
        unsafe { strfence_stream_chunker_max_bytes(cb_chunker, ptr::null_mut()) },
        StrfenceStatus::NullPointer
    );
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
    assert_chunker_max_bytes(pull, 4);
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
    assert_eq!(err.provided_bytes, 0);

    assert_eq!(
        unsafe { strfence_stream_chunker_total_bytes(pull, &mut total) },
        StrfenceStatus::Ok
    );
    assert_eq!(total, 6);

    let mut ptr_out: *const u8 = ptr::null();
    let mut len_out = 0_usize;
    let mut has = false;
    // A refused pull loses neither the queued chunk nor the one-shot recovery.
    let none = ptr::null_mut();
    let refused = unsafe {
        [
            strfence_stream_chunker_next_chunk(pull, none, &mut len_out, &mut has),
            strfence_stream_chunker_next_chunk(pull, &mut ptr_out, none.cast(), &mut has),
            strfence_stream_chunker_next_chunk(pull, &mut ptr_out, &mut len_out, none.cast()),
            strfence_stream_chunker_recover(pull, none, &mut len_out, &mut has),
            strfence_stream_chunker_recover(pull, &mut ptr_out, none.cast(), &mut has),
            strfence_stream_chunker_recover(pull, &mut ptr_out, &mut len_out, none.cast()),
        ]
    };
    assert_eq!(refused, [StrfenceStatus::NullPointer; 6]);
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
    assert_eq!((has, len_out), (false, 0));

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
    assert_eq!((has, len_out), (false, 0));
    unsafe { strfence_stream_chunker_free(pull) };

    // Re-entrant callback guard
    let guard_chunker = unsafe { strfence_stream_chunker_new(4, &mut status, &mut err) };
    assert_chunker_max_bytes(guard_chunker, 4);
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
fn a_pulled_chunk_can_be_pushed_back_into_its_chunker() {
    let mut err = StrfenceStreamChunkError::default();
    let handle = unsafe { strfence_stream_chunker_new(4, ptr::null_mut(), &mut err) };
    assert!(!handle.is_null());
    let (mut chunk, mut len, mut has) = (ptr::null(), 0_usize, false);
    let mut push = |bytes: *const u8, len: usize| unsafe {
        strfence_stream_chunker_push(handle, bytes, len, None, ptr::null_mut(), &mut err)
    };
    assert_eq!(push(b"abcdefgh".as_ptr(), 8), StrfenceStatus::Ok);
    assert_eq!(
        unsafe { strfence_stream_chunker_next_chunk(handle, &mut chunk, &mut len, &mut has) },
        StrfenceStatus::Ok
    );
    assert!(has);
    // The chunk still belongs to the handle here; `push` must read it before freeing it.
    assert_eq!(push(chunk, len), StrfenceStatus::Ok);
    assert_eq!(
        unsafe { strfence_stream_chunker_finish(handle, None, ptr::null_mut(), &mut err) },
        StrfenceStatus::Ok
    );
    let mut rest = Vec::new();
    loop {
        assert_eq!(
            unsafe { strfence_stream_chunker_next_chunk(handle, &mut chunk, &mut len, &mut has) },
            StrfenceStatus::Ok
        );
        if !has {
            break;
        }
        rest.extend_from_slice(unsafe { core::slice::from_raw_parts(chunk, len) });
    }
    unsafe { strfence_stream_chunker_free(handle) };
    assert_eq!(rest, b"efghabcd");
}

/// One chunker step together with the status and byte counter it must leave behind.
#[derive(Debug)]
enum CounterStep {
    Push(&'static [u8], StrfenceStatus, u64),
    Flush(StrfenceStatus, u64),
    Finish(StrfenceStatus, u64),
}

/// Runs `steps` on a fresh chunker with chunk limit `max_bytes`, once in callback mode and
/// once in pull mode, asserting every expected status and counter value. Returns the recorded
/// `out_error` of each step for the callback run and for the pull run.
fn assert_counter_rule(
    max_bytes: usize,
    steps: &[CounterStep],
) -> [Vec<StrfenceStreamChunkError>; 2] {
    let mut recorded = [Vec::new(), Vec::new()];
    for ((callback_mode, mode), errors) in [(true, "callback"), (false, "pull")]
        .into_iter()
        .zip(recorded.iter_mut())
    {
        let mut status = StrfenceStatus::Ok;
        let mut err = StrfenceStreamChunkError::default();
        let chunker = unsafe { strfence_stream_chunker_new(max_bytes, &mut status, &mut err) };
        assert!(!chunker.is_null(), "{mode} mode");
        assert_eq!(status, StrfenceStatus::Ok);
        let mut collected: Vec<String> = Vec::new();
        let cb: StrfenceChunkCallback = if callback_mode {
            Some(collect_chunk)
        } else {
            None
        };
        let ctx = (&raw mut collected).cast::<core::ffi::c_void>();
        let mut total = 0_u64;
        for step in steps {
            let (got, want_status, want_total) = unsafe {
                match step {
                    CounterStep::Push(bytes, want_status, want_total) => (
                        strfence_stream_chunker_push(
                            chunker,
                            bytes.as_ptr(),
                            bytes.len(),
                            cb,
                            ctx,
                            &mut err,
                        ),
                        *want_status,
                        *want_total,
                    ),
                    CounterStep::Flush(want_status, want_total) => (
                        strfence_stream_chunker_flush(chunker, cb, ctx, &mut err),
                        *want_status,
                        *want_total,
                    ),
                    CounterStep::Finish(want_status, want_total) => (
                        strfence_stream_chunker_finish(chunker, cb, ctx, &mut err),
                        *want_status,
                        *want_total,
                    ),
                }
            };
            errors.push(err);
            assert_eq!(got, want_status, "{step:?} in {mode} mode");
            assert_eq!(
                unsafe { strfence_stream_chunker_total_bytes(chunker, &mut total) },
                StrfenceStatus::Ok
            );
            assert_eq!(total, want_total, "after {step:?} in {mode} mode");
        }
        unsafe { strfence_stream_chunker_free(chunker) };
    }
    recorded
}

#[test]
fn chunker_byte_counter_never_moves_backwards() {
    use CounterStep::{Finish, Flush, Push};
    let ok = StrfenceStatus::Ok;
    let invalid = StrfenceStatus::InvalidUtf8;
    let finished = StrfenceStatus::StreamFinished;

    // (i) The bytes of a partial scalar still carried count.
    assert_counter_rule(4, &[Push(b"caf\xc3", ok, 4)]);

    // (ii) A finish() error leaves the counter unchanged although valid_up_to is only 3.
    let errors = assert_counter_rule(4, &[Push(b"abc\xc3", ok, 4), Finish(invalid, 4)]);
    for run in &errors {
        assert_eq!(run[1].utf8.valid_up_to, 3);
    }

    // (iii) A push error never lowers the counter to its valid_up_to of 2.
    let errors = assert_counter_rule(4, &[Push(b"ab\xe2\x82", ok, 4), Push(b"\xff", invalid, 4)]);
    for run in &errors {
        assert_eq!(run[1].utf8.valid_up_to, 2);
    }

    // (iv) A valid_up_to above the previous counter is adopted.
    let errors = assert_counter_rule(4, &[Push(b"abcdef\xff", invalid, 6)]);
    for run in &errors {
        assert_eq!(run[0].utf8.valid_up_to, 6);
    }

    // (v) STREAM_FINISHED leaves the counter unchanged.
    assert_counter_rule(
        4,
        &[
            Push(b"abcd", ok, 4),
            Finish(ok, 4),
            Push(b"x", finished, 4),
            Flush(finished, 4),
            Finish(finished, 4),
        ],
    );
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

    // Both caps hold: kept whole, nothing reserved. Either cap alone reserves the suffix, and
    // the line cap does so even though every byte fits.
    for (max_lines, max_bytes, suffix_bytes, kept) in [
        (3, 13, 3, "one\ntwo\nthree"),
        (2, 13, 3, "one\ntwo"),
        (2, 64, 3, "one\ntwo"),
        (2, 13, 7, "one"),
        (3, 12, 3, "one\ntwo"),
        (2, 8, 3, "one"),
        (2, 2, 3, ""),
        (0, 64, 3, ""),
    ] {
        let text = b"one\ntwo\nthree";
        assert_eq!(
            unsafe {
                strfence_preview_clamp_max_lines_for_suffix(
                    text.as_ptr(),
                    text.len(),
                    max_lines,
                    max_bytes,
                    suffix_bytes,
                    &mut clamp_res,
                    &mut err,
                )
            },
            StrfenceStatus::Ok
        );
        assert_eq!(
            clamp_res,
            StrfenceClampResult {
                retained_len: kept.len(),
                original_len: 13,
                dropped_bytes: 13 - kept.len(),
                was_truncated: kept.len() < 13,
            },
            "max_lines={max_lines} max_bytes={max_bytes} suffix_bytes={suffix_bytes}"
        );
        assert_eq!(&text[..clamp_res.retained_len], kept.as_bytes());
    }
    // The whole input is validated, past both caps.
    assert_eq!(
        unsafe {
            strfence_preview_clamp_max_lines_for_suffix(
                b"one\ntwo\xff".as_ptr(),
                8,
                1,
                2,
                3,
                &mut clamp_res,
                &mut err,
            )
        },
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!((err.valid_up_to, err.error_len), (7, 1));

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

    // Per-scalar hygiene predicates and control tables (core parity). `found` is primed with
    // the opposite of the expected answer so a stale value can never satisfy an assertion.
    let bidi_controls = [
        0x061C_u32, 0x200E, 0x200F, 0x202A, 0x202B, 0x202C, 0x202D, 0x202E, 0x2066, 0x2067, 0x2068,
        0x2069,
    ];
    let separator_controls = [0x2028_u32, 0x2029];
    let predicates: [unsafe extern "C" fn(u32, *mut bool) -> StrfenceStatus; 3] = [
        strfence_hygiene_is_bidi_control,
        strfence_hygiene_is_unsafe_display_control,
        strfence_hygiene_is_line_separator_control,
    ];
    let (is_bidi, is_unsafe, is_separator) = (predicates[0], predicates[1], predicates[2]);
    // Every bidi control is also an unsafe display control and never a line separator.
    for cp in bidi_controls {
        for (pred, expected) in [(is_bidi, true), (is_unsafe, true), (is_separator, false)] {
            found = !expected;
            assert_eq!(unsafe { pred(cp, &mut found) }, StrfenceStatus::Ok);
            assert_eq!(found, expected, "code point {cp:#06x}");
        }
    }
    // U+2028/U+2029 are line separators that plain display treats as safe.
    for cp in separator_controls {
        for (pred, expected) in [(is_bidi, false), (is_unsafe, false), (is_separator, true)] {
            found = !expected;
            assert_eq!(unsafe { pred(cp, &mut found) }, StrfenceStatus::Ok);
            assert_eq!(found, expected, "code point {cp:#06x}");
        }
    }
    // 'a', '\n' and '\r' are neither bidi nor separator controls; '\t', '\n' and '\r' are
    // safe to display while ESC and DEL are not.
    for cp in [u32::from('a'), u32::from('\n'), u32::from('\r')] {
        for pred in [is_bidi, is_separator] {
            found = true;
            assert_eq!(unsafe { pred(cp, &mut found) }, StrfenceStatus::Ok);
            assert!(!found, "code point {cp:#06x}");
        }
    }
    for cp in [u32::from('\t'), u32::from('\n'), u32::from('\r')] {
        found = true;
        assert_eq!(unsafe { is_unsafe(cp, &mut found) }, StrfenceStatus::Ok);
        assert!(!found, "code point {cp:#06x}");
    }
    for cp in [0x1B_u32, 0x7F, 0x85] {
        found = false;
        assert_eq!(unsafe { is_unsafe(cp, &mut found) }, StrfenceStatus::Ok);
        assert!(found, "code point {cp:#06x}");
        found = true;
        assert_eq!(unsafe { is_bidi(cp, &mut found) }, StrfenceStatus::Ok);
        assert!(!found, "code point {cp:#06x}");
    }
    // Non-scalars are rejected fail-closed instead of being reported as "not a control".
    for cp in [0xD800_u32, 0xDFFF, 0x110000] {
        for pred in predicates {
            found = true;
            assert_eq!(
                unsafe { pred(cp, &mut found) },
                StrfenceStatus::InvalidArgument
            );
            assert!(found, "code point {cp:#x} must leave `out` untouched");
        }
    }
    for pred in predicates {
        assert_eq!(
            unsafe { pred(0x202E, ptr::null_mut()) },
            StrfenceStatus::NullPointer
        );
    }
    // The highest scalar value is still classified, not rejected.
    found = true;
    assert_eq!(unsafe { is_bidi(0x10FFFF, &mut found) }, StrfenceStatus::Ok);
    assert!(!found);

    // Table getters: the exact code points, a length query, a truncated copy, and the
    // pointer contract.
    let mut table = [0xFFFF_FFFF_u32; 12];
    let mut len = 0_usize;
    assert_eq!(
        unsafe { strfence_hygiene_bidi_controls(table.as_mut_ptr(), table.len(), &mut len) },
        StrfenceStatus::Ok
    );
    assert_eq!(len, 12);
    assert_eq!(table, bidi_controls);
    let mut seps = [0xFFFF_FFFF_u32; 2];
    assert_eq!(
        unsafe {
            strfence_hygiene_line_separator_controls(seps.as_mut_ptr(), seps.len(), &mut len)
        },
        StrfenceStatus::Ok
    );
    assert_eq!(len, 2);
    assert_eq!(seps, separator_controls);
    // `cap == 0` with a NULL `out` is a pure length query and writes nothing.
    assert_eq!(
        unsafe { strfence_hygiene_bidi_controls(ptr::null_mut(), 0, &mut len) },
        StrfenceStatus::Ok
    );
    assert_eq!(len, 12);
    assert_eq!(table, bidi_controls);
    assert_eq!(
        unsafe { strfence_hygiene_line_separator_controls(ptr::null_mut(), 0, &mut len) },
        StrfenceStatus::Ok
    );
    assert_eq!(len, 2);
    let mut head = [0xFFFF_FFFF_u32; 4];
    assert_eq!(
        unsafe { strfence_hygiene_bidi_controls(head.as_mut_ptr(), head.len(), &mut len) },
        StrfenceStatus::Ok
    );
    assert_eq!(len, 12);
    assert_eq!(head, bidi_controls[..4]);
    // A `cap` above the table length writes the whole table and still reports the table length.
    let mut roomy = [0xFFFF_FFFF_u32; 16];
    assert_eq!(
        unsafe {
            strfence_hygiene_line_separator_controls(roomy.as_mut_ptr(), roomy.len(), &mut len)
        },
        StrfenceStatus::Ok
    );
    assert_eq!(len, 2);
    assert_eq!(&roomy[..2], &separator_controls);
    assert_eq!(&roomy[2..], &[0xFFFF_FFFF_u32; 14]);
    assert_eq!(
        unsafe { strfence_hygiene_bidi_controls(ptr::null_mut(), 4, &mut len) },
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        unsafe { strfence_hygiene_line_separator_controls(ptr::null_mut(), 1, &mut len) },
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        unsafe { strfence_hygiene_bidi_controls(table.as_mut_ptr(), 12, ptr::null_mut()) },
        StrfenceStatus::NullPointer
    );
    // A misaligned `out` is rejected before anything is written.
    let mut backing = aligned_in_place_storage::<8>();
    let misaligned = misaligned_ptr::<u32>(&mut backing);
    assert_eq!(
        unsafe { strfence_hygiene_bidi_controls(misaligned, 4, &mut len) },
        StrfenceStatus::InvalidArgument
    );
    assert_eq!(backing, [0; 8]);
}

fn aligned_in_place_storage<const N: usize>() -> [u64; N] {
    [0_u64; N]
}

/// The `N` of [`aligned_in_place_storage`] that holds a `StrfenceMarkdownChunker`.
const MARKDOWN_CHUNKER_WORDS: usize = MARKDOWN_CHUNKER_STORAGE_SIZE / 8;

/// Returns a pointer one byte past the start of `backing`, misaligned for `T` wherever the
/// stack slot lands. A `[u8; N]` backing would not do: its slot can sit at any address, so one
/// byte past its start is sometimes aligned and the call under test then rightly succeeds.
fn misaligned_ptr<T>(backing: &mut [u64]) -> *mut T {
    assert!(align_of::<T>() > 1 && align_of::<T>() <= align_of::<u64>());
    assert!(size_of::<T>() < size_of_val(backing));
    unsafe { backing.as_mut_ptr().cast::<u8>().add(1) }.cast::<T>()
}

/// Asserts that `strfence_stream_chunker_max_bytes` succeeds and reports `expected` for `handle`.
fn assert_chunker_max_bytes(handle: *const StrfenceStreamChunker, expected: usize) {
    let mut max_bytes = 0_usize;
    assert_eq!(
        unsafe { strfence_stream_chunker_max_bytes(handle, &mut max_bytes) },
        StrfenceStatus::Ok
    );
    assert_eq!(max_bytes, expected);
}

#[test]
fn floor_char_boundary_and_scalar_clamping_parity() {
    let mut boundary = 0_usize;
    let mut err = StrfenceUtf8Error::default();
    let cafe = "café".as_bytes();
    assert_eq!(
        unsafe {
            strfence_floor_char_boundary(cafe.as_ptr(), cafe.len(), 4, &mut boundary, &mut err)
        },
        StrfenceStatus::Ok
    );
    assert_eq!(boundary, 3);
    assert_eq!(
        unsafe {
            strfence_floor_char_boundary(
                cafe.as_ptr(),
                cafe.len(),
                usize::MAX,
                &mut boundary,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(boundary, 5);
    assert_eq!(
        unsafe { strfence_floor_char_boundary(b"ok\xff".as_ptr(), 3, 1, &mut boundary, &mut err) },
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!(err.valid_up_to, 2);
    assert_eq!(
        unsafe { strfence_floor_char_boundary(ptr::null(), 0, 1, &mut boundary, &mut err) },
        StrfenceStatus::NullPointer
    );

    let scalars = "aé€🦀z".as_bytes();
    assert_eq!(scalars.len(), 11);
    let mut res = StrfenceClampResult::default();
    assert_eq!(
        unsafe { strfence_clamp_chars(scalars.as_ptr(), 11, 3, &mut res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        res,
        StrfenceClampResult {
            retained_len: 6,
            original_len: 11,
            dropped_bytes: 5,
            was_truncated: true
        }
    );
    assert_eq!(
        unsafe { strfence_clamp_chars(scalars.as_ptr(), 11, 0, &mut res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(res.retained_len, 0);
    assert_eq!(
        unsafe { strfence_clamp_chars(scalars.as_ptr(), 11, 99, &mut res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(res.retained_len, 11);
    assert!(!res.was_truncated);
    assert_eq!(
        unsafe { strfence_clamp_chars_for_suffix(scalars.as_ptr(), 11, 4, 3, &mut res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(res.retained_len, 1);
    assert_eq!(
        unsafe { strfence_clamp_chars_for_suffix(scalars.as_ptr(), 11, 5, 3, &mut res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(res.retained_len, 11);
    assert!(!res.was_truncated);
    // `suffix_chars > max_chars` never panics; the prefix is simply empty.
    assert_eq!(
        unsafe { strfence_clamp_chars_for_suffix(scalars.as_ptr(), 11, 2, 5, &mut res, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(res.retained_len, 0);
    assert!(res.was_truncated);
    assert_eq!(
        unsafe { strfence_clamp_chars(b"ok\xff".as_ptr(), 3, 1, &mut res, &mut err) },
        StrfenceStatus::InvalidUtf8
    );
}

#[test]
fn trusted_variants_skip_validation_and_match_parity() {
    // 64 KiB rather than the 1 MiB a native run could afford: Miri executes this suite.
    const FILLER_LEN: usize = 64 * 1024;
    let mut filler = vec![b'x'; FILLER_LEN];
    let mut boundary = 0_usize;
    let mut trusted = StrfenceClampResult::default();
    let mut validated = StrfenceClampResult::default();
    let mut err = StrfenceUtf8Error::default();

    // Every byte from 0x80 to 0xFF is malformed as a lone trailing byte. The trusted forms
    // answer from the bytes they need and never report InvalidUtf8 (no `out_error` exists).
    for bad in 0x80_u8..=0xFF {
        filler[FILLER_LEN - 1] = bad;
        let filler_ptr = filler.as_ptr();
        assert_eq!(
            unsafe {
                strfence_floor_char_boundary_trusted(filler_ptr, FILLER_LEN, 4, &mut boundary)
            },
            StrfenceStatus::Ok
        );
        assert_eq!(boundary, 4);
        assert_eq!(
            unsafe { strfence_truncate_utf8_trusted(filler_ptr, FILLER_LEN, 64, &mut trusted) },
            StrfenceStatus::Ok
        );
        assert_eq!(trusted.retained_len, 64);
        assert_eq!(
            unsafe {
                strfence_cstr_clamp_until_nul_trusted(filler_ptr, FILLER_LEN, 16, &mut trusted)
            },
            StrfenceStatus::Ok
        );
        assert_eq!(trusted.retained_len, 16);
        assert_eq!(
            unsafe { strfence_clamp_chars_trusted(filler_ptr, FILLER_LEN, 4, &mut trusted) },
            StrfenceStatus::Ok
        );
        assert_eq!(trusted.retained_len, 4);
    }
    // The validating siblings scan the whole buffer before answering, and reject it.
    filler[FILLER_LEN - 1] = 0xFF;
    let filler_ptr = filler.as_ptr();
    assert_eq!(
        unsafe { strfence_truncate_utf8(filler_ptr, FILLER_LEN, 64, &mut validated, &mut err) },
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!(err.valid_up_to, FILLER_LEN - 1);
    assert_eq!(
        unsafe { strfence_floor_char_boundary(filler_ptr, FILLER_LEN, 4, &mut boundary, &mut err) },
        StrfenceStatus::InvalidUtf8
    );

    // The answer depends only on the bytes up to the NUL, yet the validating form still
    // rejects the malformed byte after it.
    let nul_then_bad = b"abc\0x\xff";
    assert_eq!(
        unsafe {
            strfence_cstr_clamp_until_nul_trusted(nul_then_bad.as_ptr(), 6, 16, &mut trusted)
        },
        StrfenceStatus::Ok
    );
    assert_eq!(
        trusted,
        StrfenceClampResult {
            retained_len: 3,
            original_len: 6,
            dropped_bytes: 3,
            was_truncated: true
        }
    );
    assert_eq!(
        unsafe {
            strfence_cstr_clamp_until_nul(nul_then_bad.as_ptr(), 6, 16, &mut validated, &mut err)
        },
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!(err.valid_up_to, 5);

    // Field-for-field parity with the validating forms on valid input.
    let inputs: [&[u8]; 5] = [
        b"ascii text".as_slice(),
        "café".as_bytes(),
        "aé€🦀z".as_bytes(),
        "Go🦀!".as_bytes(),
        b"abc\0tail".as_slice(),
    ];
    for input in inputs {
        let len = input.len();
        for cap in [0, 1, 2, 3, 4, 5, 7, len, len + 5] {
            assert_eq!(
                unsafe {
                    strfence_truncate_utf8(input.as_ptr(), len, cap, &mut validated, &mut err)
                },
                StrfenceStatus::Ok
            );
            assert_eq!(
                unsafe { strfence_truncate_utf8_trusted(input.as_ptr(), len, cap, &mut trusted) },
                StrfenceStatus::Ok
            );
            assert_eq!(trusted, validated, "truncate {input:?} at {cap}");
            for suffix_bytes in [0, 1, 3] {
                assert_eq!(
                    unsafe {
                        strfence_clamp_utf8_for_suffix(
                            input.as_ptr(),
                            len,
                            cap,
                            suffix_bytes,
                            &mut validated,
                            &mut err,
                        )
                    },
                    StrfenceStatus::Ok
                );
                assert_eq!(
                    unsafe {
                        strfence_clamp_utf8_for_suffix_trusted(
                            input.as_ptr(),
                            len,
                            cap,
                            suffix_bytes,
                            &mut trusted,
                        )
                    },
                    StrfenceStatus::Ok
                );
                assert_eq!(
                    trusted, validated,
                    "suffix {input:?} at {cap}+{suffix_bytes}"
                );
            }
            assert_eq!(
                unsafe {
                    strfence_cstr_clamp_until_nul(
                        input.as_ptr(),
                        len,
                        cap,
                        &mut validated,
                        &mut err,
                    )
                },
                StrfenceStatus::Ok
            );
            assert_eq!(
                unsafe {
                    strfence_cstr_clamp_until_nul_trusted(input.as_ptr(), len, cap, &mut trusted)
                },
                StrfenceStatus::Ok
            );
            assert_eq!(trusted, validated, "until_nul {input:?} at {cap}");
            assert_eq!(
                unsafe { strfence_clamp_chars(input.as_ptr(), len, cap, &mut validated, &mut err) },
                StrfenceStatus::Ok
            );
            assert_eq!(
                unsafe { strfence_clamp_chars_trusted(input.as_ptr(), len, cap, &mut trusted) },
                StrfenceStatus::Ok
            );
            assert_eq!(trusted, validated, "chars {input:?} at {cap}");
        }
        for index in 0..=len + 1 {
            assert_eq!(
                unsafe {
                    strfence_floor_char_boundary(
                        input.as_ptr(),
                        len,
                        index,
                        &mut boundary,
                        &mut err,
                    )
                },
                StrfenceStatus::Ok
            );
            let expected = boundary;
            assert_eq!(
                unsafe {
                    strfence_floor_char_boundary_trusted(input.as_ptr(), len, index, &mut boundary)
                },
                StrfenceStatus::Ok
            );
            assert_eq!(boundary, expected, "floor {input:?} at {index}");
        }
        for (max_chars, suffix_chars) in [
            (0, 0),
            (1, 0),
            (2, 1),
            (3, 3),
            (2, 5),
            (5, 1),
            (len, 0),
            (usize::MAX, 1),
        ] {
            assert_eq!(
                unsafe {
                    strfence_clamp_chars_for_suffix(
                        input.as_ptr(),
                        len,
                        max_chars,
                        suffix_chars,
                        &mut validated,
                        &mut err,
                    )
                },
                StrfenceStatus::Ok
            );
            assert_eq!(
                unsafe {
                    strfence_clamp_chars_for_suffix_trusted(
                        input.as_ptr(),
                        len,
                        max_chars,
                        suffix_chars,
                        &mut trusted,
                    )
                },
                StrfenceStatus::Ok
            );
            assert_eq!(
                trusted, validated,
                "chars_suffix {input:?} at {max_chars}+{suffix_chars}"
            );
        }
    }

    // Garbage stays in bounds and keeps its arithmetic consistent: floor backs off at most
    // 3 steps instead of walking to 0, and the two offsets always add up.
    fn assert_in_bounds(result: &StrfenceClampResult, label: &str, cap: usize) {
        assert_eq!(result.original_len, 32, "{label}");
        assert!(
            result.retained_len <= cap,
            "{label}: {}",
            result.retained_len
        );
        assert_eq!(result.dropped_bytes, 32 - result.retained_len, "{label}");
        assert_eq!(result.was_truncated, result.retained_len < 32, "{label}");
    }
    let garbage = [0x80_u8; 32];
    let garbage_ptr = garbage.as_ptr();
    for index in 0..32_usize {
        assert_eq!(
            unsafe { strfence_floor_char_boundary_trusted(garbage_ptr, 32, index, &mut boundary) },
            StrfenceStatus::Ok
        );
        assert!(
            (index.saturating_sub(3)..=index).contains(&boundary),
            "floor at {index}: {boundary}"
        );
    }
    assert_eq!(
        unsafe { strfence_floor_char_boundary_trusted(garbage_ptr, 32, 32, &mut boundary) },
        StrfenceStatus::Ok
    );
    assert_eq!(boundary, 32);
    assert_eq!(
        unsafe { strfence_floor_char_boundary_trusted(garbage_ptr, 32, usize::MAX, &mut boundary) },
        StrfenceStatus::Ok
    );
    assert_eq!(boundary, 32);
    assert_eq!(
        unsafe { strfence_floor_char_boundary_trusted(garbage_ptr, 0, 0, &mut boundary) },
        StrfenceStatus::Ok
    );
    assert_eq!(boundary, 0);

    assert_eq!(
        unsafe { strfence_truncate_utf8_trusted(garbage_ptr, 32, 0, &mut trusted) },
        StrfenceStatus::Ok
    );
    assert_in_bounds(&trusted, "max_bytes 0", 0);
    assert_eq!(trusted.retained_len, 0);
    assert_eq!(
        unsafe { strfence_truncate_utf8_trusted(garbage_ptr, 32, 20, &mut trusted) },
        StrfenceStatus::Ok
    );
    assert_in_bounds(&trusted, "truncate", 20);
    assert_eq!(
        unsafe { strfence_clamp_utf8_for_suffix_trusted(garbage_ptr, 32, 20, 5, &mut trusted) },
        StrfenceStatus::Ok
    );
    assert_in_bounds(&trusted, "suffix", 15);
    assert_eq!(
        unsafe { strfence_cstr_clamp_until_nul_trusted(garbage_ptr, 32, 9, &mut trusted) },
        StrfenceStatus::Ok
    );
    assert_in_bounds(&trusted, "until_nul", 9);
    assert_eq!(
        unsafe { strfence_clamp_chars_trusted(garbage_ptr, 32, 4, &mut trusted) },
        StrfenceStatus::Ok
    );
    assert_in_bounds(&trusted, "chars", 32);
    assert_eq!(
        unsafe { strfence_clamp_chars_for_suffix_trusted(garbage_ptr, 32, 4, 1, &mut trusted) },
        StrfenceStatus::Ok
    );
    assert_in_bounds(&trusted, "chars_suffix", 32);

    // The pointer contracts are the validating forms' minus `out_error`.
    assert_eq!(
        unsafe { strfence_truncate_utf8_trusted(ptr::null(), 0, 4, &mut trusted) },
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        unsafe { strfence_floor_char_boundary_trusted(ptr::null(), 0, 0, &mut boundary) },
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        unsafe { strfence_cstr_clamp_until_nul_trusted(garbage_ptr, 32, 4, ptr::null_mut()) },
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        unsafe { strfence_clamp_chars_trusted(garbage_ptr, usize::MAX, 4, &mut trusted) },
        StrfenceStatus::LengthOverflow
    );
    assert_eq!(
        unsafe {
            strfence_clamp_chars_for_suffix_trusted(garbage_ptr, usize::MAX, 4, 1, &mut trusted)
        },
        StrfenceStatus::LengthOverflow
    );
    assert_eq!(
        unsafe {
            strfence_clamp_utf8_for_suffix_trusted(garbage_ptr, usize::MAX, 4, 1, &mut trusted)
        },
        StrfenceStatus::LengthOverflow
    );
    // A misaligned `out_result` is refused before anything is written.
    let mut backing = aligned_in_place_storage::<8>();
    let unaligned_ptr = misaligned_ptr::<StrfenceClampResult>(&mut backing);
    assert_eq!(
        unsafe { strfence_truncate_utf8_trusted(garbage_ptr, 32, 4, unaligned_ptr) },
        StrfenceStatus::InvalidArgument
    );
    assert_eq!(backing, [0; 8]);
}

#[test]
fn in_place_streaming_handles_borrow_caller_buffers_without_heap_handles() {
    let mut serr = StrfenceStreamUtf8Error::default();
    let mut scerr = StrfenceStreamChunkError::default();

    // Validator in a caller-owned, 8-byte-aligned slot.
    let mut vstore = aligned_in_place_storage::<16>();
    let vptr = vstore.as_mut_ptr().cast::<StrfenceUtf8Validator>();
    macro_rules! assert_layout {
        ($($sizeof:ident, $alignof:ident, $handle:ty;)+) => {
            $(
                assert_eq!($sizeof(), size_of::<$handle>());
                assert_eq!($alignof(), align_of::<$handle>());
            )+
        };
    }
    assert_layout!(
        strfence_utf8_validator_sizeof, strfence_utf8_validator_alignof, StrfenceUtf8Validator;
        strfence_stream_clamper_sizeof, strfence_stream_clamper_alignof, StrfenceStreamClamper;
        strfence_stream_chunker_sizeof, strfence_stream_chunker_alignof, StrfenceStreamChunker;
        strfence_markdown_chunker_sizeof, strfence_markdown_chunker_alignof, StrfenceMarkdownChunker;
    );
    assert!(size_of::<StrfenceUtf8Validator>() <= 128);
    assert_eq!(
        unsafe { strfence_utf8_validator_init(vptr) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_utf8_validator_push(vptr, b"ok".as_ptr(), 2, &mut serr) },
        StrfenceStatus::Ok
    );
    let mut total = 0;
    assert_eq!(
        unsafe { strfence_utf8_validator_finish(vptr, &mut total, &mut serr) },
        StrfenceStatus::Ok
    );
    assert_eq!(total, 2);
    unsafe { strfence_utf8_validator_deinit(vptr) };

    // Clamper borrowing a 3-byte caller prefix buffer: no library allocation at all.
    let mut cstore = aligned_in_place_storage::<24>();
    let cptr = cstore.as_mut_ptr().cast::<StrfenceStreamClamper>();
    let mut prefix = [0xAA_u8; 3];
    assert_eq!(
        unsafe { strfence_stream_clamper_init(cptr, ptr::null_mut(), 3) },
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        unsafe { strfence_stream_clamper_init(cptr, prefix.as_mut_ptr(), usize::MAX) },
        StrfenceStatus::LengthOverflow
    );
    assert_eq!(
        unsafe { strfence_stream_clamper_init(cptr, prefix.as_mut_ptr(), 3) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_stream_clamper_push(cptr, "café".as_ptr(), 5, &mut serr) },
        StrfenceStatus::Ok
    );
    let mut sres = StrfenceStreamClampResult::default();
    assert_eq!(
        unsafe { strfence_stream_clamper_finish(cptr, &mut sres, &mut serr) },
        StrfenceStatus::Ok
    );
    assert_eq!(sres.retained_len, 3);
    assert_eq!(&prefix[..3], b"caf");
    let mut dptr: *const u8 = ptr::null();
    let mut dlen = 0;
    assert_eq!(
        unsafe { strfence_stream_clamper_data(cptr, &mut dptr, &mut dlen) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        dptr,
        prefix.as_ptr(),
        "data must point into the borrowed caller buffer"
    );
    assert_eq!(dlen, 3);
    unsafe { strfence_stream_clamper_deinit(cptr) };
    // The caller buffer is still solely owned by the caller after deinit.
    prefix[0] = 1;
    assert_eq!(prefix[0], 1);

    // Heap-owning variant from caller storage still releases correctly.
    let mut hstore = aligned_in_place_storage::<24>();
    let hptr = hstore.as_mut_ptr().cast::<StrfenceStreamClamper>();
    assert_eq!(
        unsafe { strfence_stream_clamper_init_alloc(hptr, usize::MAX) },
        StrfenceStatus::LengthOverflow
    );
    assert_eq!(
        unsafe { strfence_stream_clamper_init_alloc(hptr, 4) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_stream_clamper_push(hptr, b"ok".as_ptr(), 2, &mut serr) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_stream_clamper_finish(hptr, &mut sres, &mut serr) },
        StrfenceStatus::Ok
    );
    assert_eq!(sres.retained_len, 2);
    unsafe { strfence_stream_clamper_deinit(hptr) };

    // Chunker borrowing a 4-byte caller chunk buffer in callback mode.
    let mut kstore = aligned_in_place_storage::<24>();
    let kptr = kstore.as_mut_ptr().cast::<StrfenceStreamChunker>();
    let mut chunk_buf = [0_u8; 4];
    assert_eq!(
        unsafe { strfence_stream_chunker_init(kptr, chunk_buf.as_mut_ptr(), 3, &mut scerr) },
        StrfenceStatus::BufferTooSmall
    );
    assert_eq!(scerr.provided_bytes, 3);
    assert_eq!(
        unsafe { strfence_stream_chunker_init(kptr, chunk_buf.as_mut_ptr(), 4, &mut scerr) },
        StrfenceStatus::Ok
    );
    assert_chunker_max_bytes(kptr, 4);
    let mut acc = CollectedChunks::default();
    let acc_ptr: *mut CollectedChunks = &mut acc;
    let got = unsafe {
        strfence_stream_chunker_push(
            kptr,
            "café!".as_ptr(),
            6,
            Some(record_chunk),
            acc_ptr.cast(),
            &mut scerr,
        )
    };
    assert_eq!(got, StrfenceStatus::Ok);
    let got = unsafe {
        strfence_stream_chunker_finish(kptr, Some(record_chunk), acc_ptr.cast(), &mut scerr)
    };
    assert_eq!(got, StrfenceStatus::Ok);
    assert_eq!(acc.data, "café!".as_bytes());
    assert_eq!(acc.count, 2);
    unsafe { strfence_stream_chunker_deinit(kptr) };

    let mut status = StrfenceStatus::InternalError;
    let mut hkstore = aligned_in_place_storage::<24>();
    let hkptr = hkstore.as_mut_ptr().cast::<StrfenceStreamChunker>();
    assert_eq!(
        unsafe { strfence_stream_chunker_init_alloc(hkptr, 2, &mut status, &mut scerr) },
        StrfenceStatus::BufferTooSmall
    );
    assert_eq!(status, StrfenceStatus::BufferTooSmall);
    assert_eq!(
        unsafe { strfence_stream_chunker_init_alloc(hkptr, usize::MAX, &mut status, &mut scerr) },
        StrfenceStatus::LengthOverflow
    );
    assert_eq!(
        unsafe { strfence_stream_chunker_init_alloc(hkptr, 4, &mut status, &mut scerr) },
        StrfenceStatus::Ok
    );
    assert_eq!(status, StrfenceStatus::Ok);
    assert_chunker_max_bytes(hkptr, 4);
    unsafe { strfence_stream_chunker_deinit(hkptr) };
}

#[derive(Default)]
struct CollectedChunks {
    data: Vec<u8>,
    count: usize,
}

unsafe extern "C" fn record_chunk(
    chunk: *const u8,
    chunk_len: usize,
    user_data: *mut core::ffi::c_void,
) {
    let acc = unsafe { &mut *user_data.cast::<CollectedChunks>() };
    acc.data
        .extend_from_slice(unsafe { core::slice::from_raw_parts(chunk, chunk_len) });
    acc.count += 1;
}

#[test]
fn in_place_encoded_writers_match_core_semantics() {
    let mut err = StrfenceUtf8Error::default();
    let mut n = 0_usize;
    let mut b = false;

    // Calls a writer accessor, requires STRFENCE_STATUS_OK, and compares the out-value with the
    // expectation, so every writer below is polled through its full accessor set.
    macro_rules! accessor {
        ($call:expr, $out:ident, $expected:expr) => {{
            assert_eq!(unsafe { $call }, StrfenceStatus::Ok);
            assert_eq!($out, $expected);
        }};
        ($call:expr, $out:ident is true) => {{
            assert_eq!(unsafe { $call }, StrfenceStatus::Ok);
            assert!($out);
        }};
        ($call:expr, $out:ident is false) => {{
            assert_eq!(unsafe { $call }, StrfenceStatus::Ok);
            assert!(!$out);
        }};
    }

    // JSON: invalid UTF-8 is rejected before any write; truncation latches and keeps counting.
    let mut jstore = aligned_in_place_storage::<12>();
    let jptr = jstore.as_mut_ptr().cast::<StrfenceJsonWriter>();
    let mut dst = [0_u8; 8];
    assert_eq!(
        unsafe { strfence_json_writer_init(jptr, dst.as_mut_ptr(), dst.len()) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_json_writer_capacity(jptr, &mut n) },
        StrfenceStatus::Ok
    );
    assert_eq!(n, 8);
    assert_eq!(
        unsafe { strfence_json_writer_write(jptr, b"a\"b".as_ptr(), 3, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_json_writer_written_bytes(jptr, &mut n) },
        StrfenceStatus::Ok
    );
    assert_eq!(n, 4);
    assert_eq!(
        unsafe { strfence_json_writer_retained_raw_bytes(jptr, &mut n) },
        StrfenceStatus::Ok
    );
    assert_eq!(n, 3);
    assert_eq!(
        unsafe { strfence_json_writer_write(jptr, b"x\xff".as_ptr(), 2, &mut err) },
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!(err.valid_up_to, 1);
    assert_eq!(
        unsafe { strfence_json_writer_written_bytes(jptr, &mut n) },
        StrfenceStatus::Ok
    );
    assert_eq!(n, 4, "a failed write must not touch the buffer");
    assert_eq!(
        unsafe { strfence_json_writer_write(jptr, "🦀".as_ptr(), 4, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_json_writer_write(jptr, b"c".as_ptr(), 1, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_json_writer_was_truncated(jptr, &mut b) },
        StrfenceStatus::Ok
    );
    assert!(b);
    assert_eq!(
        unsafe { strfence_json_writer_original_len(jptr, &mut n) },
        StrfenceStatus::Ok
    );
    assert_eq!(n, 8);
    let mut jr = StrfenceEncodedWriteResult::default();
    assert_eq!(
        unsafe { strfence_json_writer_finish(jptr, &mut jr) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        jr,
        StrfenceEncodedWriteResult {
            written_bytes: 8,
            retained_raw_bytes: 7,
            original_len: 8,
            dropped_bytes: 1,
            was_truncated: true,
            suffix_applied: false,
        }
    );
    assert_eq!(&dst, b"a\\\"b\xF0\x9F\xA6\x80");
    assert_eq!(
        unsafe { strfence_json_writer_init(jptr, ptr::null_mut(), 8) },
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        unsafe { strfence_json_writer_init(ptr::null_mut(), dst.as_mut_ptr(), 8) },
        StrfenceStatus::NullPointer
    );

    // URL: the accessor set reports the same state that finish confirms.
    let mut ustore = aligned_in_place_storage::<12>();
    let uptr = ustore.as_mut_ptr().cast::<StrfenceUrlWriter>();
    let mut udst = [0_u8; 6];
    assert_eq!(
        unsafe { strfence_url_writer_init(uptr, udst.as_mut_ptr(), 6) },
        StrfenceStatus::Ok
    );
    accessor!(strfence_url_writer_capacity(uptr, &mut n), n, 6);
    assert_eq!(
        unsafe { strfence_url_writer_write(uptr, "a é".as_ptr(), 4, &mut err) },
        StrfenceStatus::Ok
    );
    accessor!(strfence_url_writer_written_bytes(uptr, &mut n), n, 4);
    accessor!(strfence_url_writer_retained_raw_bytes(uptr, &mut n), n, 2);
    accessor!(strfence_url_writer_original_len(uptr, &mut n), n, 4);
    accessor!(strfence_url_writer_was_truncated(uptr, &mut b), b is true);
    let mut ur = StrfenceEncodedWriteResult::default();
    assert_eq!(
        unsafe { strfence_url_writer_finish(uptr, &mut ur) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        (
            ur.written_bytes,
            ur.retained_raw_bytes,
            ur.original_len,
            ur.was_truncated
        ),
        (4, 2, 4, true)
    );
    assert_eq!(&udst[..4], b"a%20");

    // XML
    let mut xstore = aligned_in_place_storage::<12>();
    let xptr = xstore.as_mut_ptr().cast::<StrfenceXmlWriter>();
    let mut xdst = [0_u8; 8];
    assert_eq!(
        unsafe { strfence_xml_writer_init(xptr, xdst.as_mut_ptr(), 8) },
        StrfenceStatus::Ok
    );
    accessor!(strfence_xml_writer_capacity(xptr, &mut n), n, 8);
    assert_eq!(
        unsafe { strfence_xml_writer_write(xptr, "a&🦀".as_ptr(), 6, &mut err) },
        StrfenceStatus::Ok
    );
    accessor!(strfence_xml_writer_written_bytes(xptr, &mut n), n, 6);
    accessor!(strfence_xml_writer_retained_raw_bytes(xptr, &mut n), n, 2);
    accessor!(strfence_xml_writer_original_len(xptr, &mut n), n, 6);
    accessor!(strfence_xml_writer_was_truncated(xptr, &mut b), b is true);
    let mut xr = StrfenceEncodedWriteResult::default();
    assert_eq!(
        unsafe { strfence_xml_writer_finish(xptr, &mut xr) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        (
            xr.written_bytes,
            xr.retained_raw_bytes,
            xr.original_len,
            xr.dropped_bytes,
            xr.was_truncated
        ),
        (6, 2, 6, 4, true)
    );
    assert_eq!(&xdst[..6], b"a&amp;");

    // C string: sanitized and until-NUL policies, trailing NUL written by finish.
    let mut cstore = aligned_in_place_storage::<12>();
    let cptr = cstore.as_mut_ptr().cast::<StrfenceCStrWriter>();
    let mut cdst = [0_u8; 6];
    assert_eq!(
        unsafe { strfence_cstr_writer_init(cptr, cdst.as_mut_ptr(), 6, true) },
        StrfenceStatus::Ok
    );
    // The total capacity keeps the reserved `\0`; the payload capacity is one byte less.
    accessor!(strfence_cstr_writer_capacity(cptr, &mut n), n, 6);
    accessor!(strfence_cstr_writer_payload_capacity(cptr, &mut n), n, 5);
    let a_nul = [b'a', 0];
    assert_eq!(
        unsafe { strfence_cstr_writer_write(cptr, a_nul.as_ptr(), a_nul.len(), &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_cstr_writer_write(cptr, b"bc".as_ptr(), 2, &mut err) },
        StrfenceStatus::Ok
    );
    accessor!(strfence_cstr_writer_written_bytes(cptr, &mut n), n, 5);
    accessor!(strfence_cstr_writer_retained_raw_bytes(cptr, &mut n), n, 3);
    accessor!(strfence_cstr_writer_original_len(cptr, &mut n), n, 4);
    accessor!(strfence_cstr_writer_was_truncated(cptr, &mut b), b is true);
    accessor!(strfence_cstr_writer_had_nul(cptr, &mut b), b is true);
    let mut cr = StrfenceBoundedCStrResult::default();
    assert_eq!(
        unsafe { strfence_cstr_writer_finish(cptr, &mut cr) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        cr,
        StrfenceBoundedCStrResult {
            written_bytes: 5,
            retained_raw_bytes: 3,
            original_len: 4,
            dropped_bytes: 1,
            was_truncated: true,
            nul_terminated: true,
            had_nul: true,
            suffix_applied: false,
        }
    );
    assert_eq!(&cdst, b"a\xEF\xBF\xBDb\0");
    assert_eq!(
        unsafe { strfence_cstr_writer_init(cptr, cdst.as_mut_ptr(), 6, false) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_cstr_writer_write(cptr, b"ab\0cd".as_ptr(), 5, &mut err) },
        StrfenceStatus::Ok
    );
    // Under the until-NUL policy an interior `\0` stops the payload and counts as truncation,
    // like a capacity stop.
    accessor!(strfence_cstr_writer_written_bytes(cptr, &mut n), n, 2);
    accessor!(strfence_cstr_writer_retained_raw_bytes(cptr, &mut n), n, 2);
    accessor!(strfence_cstr_writer_original_len(cptr, &mut n), n, 5);
    accessor!(strfence_cstr_writer_was_truncated(cptr, &mut b), b is true);
    assert_eq!(
        unsafe { strfence_cstr_writer_finish(cptr, &mut cr) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        (
            cr.written_bytes,
            cr.retained_raw_bytes,
            cr.original_len,
            cr.was_truncated,
            cr.had_nul
        ),
        (2, 2, 5, true, true)
    );
    assert_eq!(&cdst[..3], b"ab\0");

    // Under the sanitized policy an interior `\0` that fits is replaced with U+FFFD, not
    // truncated: only `had_nul` reports it, so `was_truncated` stays false before and after
    // `finish`.
    let mut ndst = [0_u8; 8];
    assert_eq!(
        unsafe { strfence_cstr_writer_init(cptr, ndst.as_mut_ptr(), ndst.len(), true) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_cstr_writer_write(cptr, b"a\0b".as_ptr(), 3, &mut err) },
        StrfenceStatus::Ok
    );
    accessor!(strfence_cstr_writer_written_bytes(cptr, &mut n), n, 5);
    accessor!(strfence_cstr_writer_retained_raw_bytes(cptr, &mut n), n, 3);
    accessor!(strfence_cstr_writer_original_len(cptr, &mut n), n, 3);
    accessor!(strfence_cstr_writer_was_truncated(cptr, &mut b), b is false);
    accessor!(strfence_cstr_writer_had_nul(cptr, &mut b), b is true);
    assert_eq!(
        unsafe { strfence_cstr_writer_finish(cptr, &mut cr) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        cr,
        StrfenceBoundedCStrResult {
            written_bytes: 5,
            retained_raw_bytes: 3,
            original_len: 3,
            dropped_bytes: 0,
            was_truncated: false,
            nul_terminated: true,
            had_nul: true,
            suffix_applied: false,
        }
    );
    assert_eq!(&ndst[..6], b"a\xEF\xBF\xBDb\0");

    // Bounded writer with suffix reservation; invalid suffix is rejected up front.
    let mut bstore = aligned_in_place_storage::<12>();
    let bptr = bstore.as_mut_ptr().cast::<StrfenceBoundedWriter>();
    let mut bdst = [0_u8; 7];
    assert_eq!(
        unsafe {
            strfence_bounded_writer_init(bptr, bdst.as_mut_ptr(), 7, b"...".as_ptr(), 3, &mut err)
        },
        StrfenceStatus::Ok
    );
    // The capacity is the `dst_len` passed to init; the suffix is not reserved up front.
    n = 0;
    assert_eq!(
        unsafe { strfence_bounded_writer_capacity(bptr, &mut n) },
        StrfenceStatus::Ok
    );
    assert_eq!(n, 7);
    assert_eq!(
        unsafe { strfence_bounded_writer_capacity(bptr, ptr::null_mut()) },
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        unsafe { strfence_bounded_writer_capacity(ptr::null(), &mut n) },
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        unsafe { strfence_bounded_writer_write(bptr, "café".as_ptr(), 5, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_bounded_writer_write(bptr, b" world".as_ptr(), 6, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_bounded_writer_original_len(bptr, &mut n) },
        StrfenceStatus::Ok
    );
    assert_eq!(n, 11);
    // Latching truncation does not change the reported capacity.
    assert_eq!(
        unsafe { strfence_bounded_writer_capacity(bptr, &mut n) },
        StrfenceStatus::Ok
    );
    assert_eq!(n, 7);
    assert_eq!(
        unsafe { strfence_bounded_writer_was_truncated(bptr, &mut b) },
        StrfenceStatus::Ok
    );
    assert!(b);
    let mut br = StrfenceBoundedWriteResult::default();
    assert_eq!(
        unsafe { strfence_bounded_writer_finish(bptr, &mut br) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        br,
        StrfenceBoundedWriteResult {
            written_bytes: 6,
            retained_prefix_bytes: 3,
            original_len: 11,
            dropped_bytes: 8,
            was_truncated: true,
            suffix_applied: true,
        }
    );
    assert_eq!(&bdst[..6], b"caf...");
    assert_eq!(
        unsafe {
            strfence_bounded_writer_init(bptr, bdst.as_mut_ptr(), 7, b"\xff".as_ptr(), 1, &mut err)
        },
        StrfenceStatus::InvalidUtf8
    );
    // sizeof/alignof queries agree with the real layouts of every writer. The handles are
    // opaque in C, so the exact comparison is only possible from here; the header's
    // STRFENCE_WRITER_SIZE / STRFENCE_WRITER_ALIGN are the bounds every target must keep.
    macro_rules! assert_layout {
        ($($sizeof:ident, $alignof:ident, $handle:ty),* $(,)?) => {
            $(
                assert_eq!($sizeof(), size_of::<$handle>());
                assert_eq!($alignof(), align_of::<$handle>());
                assert!(size_of::<$handle>() <= 96);
                assert!(align_of::<$handle>() <= 8);
            )*
        };
    }
    assert_layout!(
        strfence_json_writer_sizeof,
        strfence_json_writer_alignof,
        StrfenceJsonWriter,
        strfence_url_writer_sizeof,
        strfence_url_writer_alignof,
        StrfenceUrlWriter,
        strfence_xml_writer_sizeof,
        strfence_xml_writer_alignof,
        StrfenceXmlWriter,
        strfence_cstr_writer_sizeof,
        strfence_cstr_writer_alignof,
        StrfenceCStrWriter,
        strfence_bounded_writer_sizeof,
        strfence_bounded_writer_alignof,
        StrfenceBoundedWriter,
    );
}

#[test]
fn cstr_until_nul_plan_and_suffix_write_match_core() {
    let mut err = StrfenceUtf8Error::default();
    let mut plan = StrfenceUntilNulPlan::default();

    // The plan reports why the prefix ended: a `\0` stop and a byte-cap stop with the
    // same text differ only in `stopped_at_nul`.
    fn until_nul_plan(
        input: &[u8],
        max_bytes: usize,
        plan: *mut StrfenceUntilNulPlan,
        err: &mut StrfenceUtf8Error,
    ) -> StrfenceStatus {
        unsafe {
            strfence_cstr_clamp_until_nul_plan(input.as_ptr(), input.len(), max_bytes, plan, err)
        }
    }
    assert_eq!(
        until_nul_plan(b"ab\0c", 10, &mut plan, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(
        plan,
        StrfenceUntilNulPlan {
            retained_len: 2,
            original_len: 4,
            dropped_bytes: 2,
            was_truncated: true,
            stopped_at_nul: true,
        }
    );
    assert_eq!(
        until_nul_plan(b"abcdef", 2, &mut plan, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(
        plan,
        StrfenceUntilNulPlan {
            retained_len: 2,
            original_len: 6,
            dropped_bytes: 4,
            was_truncated: true,
            stopped_at_nul: false,
        }
    );
    // A `\0` exactly at the cap counts as a NUL stop.
    assert_eq!(
        until_nul_plan(b"ab\0c", 2, &mut plan, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!((plan.retained_len, plan.stopped_at_nul), (2, true));
    assert_eq!(
        until_nul_plan(b"abc", 10, &mut plan, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(
        plan,
        StrfenceUntilNulPlan {
            retained_len: 3,
            original_len: 3,
            dropped_bytes: 0,
            was_truncated: false,
            stopped_at_nul: false,
        }
    );
    // The Validation contract still holds: a malformed byte past the `\0` is rejected
    // with the exact `from_utf8` error, and the pointer contracts are kept.
    let bad = b"ok\0bad\xff";
    assert_eq!(
        until_nul_plan(bad, 2, &mut plan, &mut err),
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!(
        (err.valid_up_to, err.error_len, err.is_incomplete),
        (6, 1, false)
    );
    assert_eq!(
        until_nul_plan(bad, 2, ptr::null_mut(), &mut err),
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        until_nul_plan(b"", 2, &mut plan, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_cstr_clamp_until_nul_plan(ptr::null(), 0, 2, &mut plan, &mut err) },
        StrfenceStatus::NullPointer
    );

    // The suffix plan reserves room only after a capacity stop.
    fn until_nul_for_suffix(
        input: &[u8],
        max_bytes: usize,
        suffix_bytes: usize,
        plan: &mut StrfenceUntilNulPlan,
        err: &mut StrfenceUtf8Error,
    ) -> StrfenceStatus {
        unsafe {
            strfence_cstr_clamp_until_nul_for_suffix(
                input.as_ptr(),
                input.len(),
                max_bytes,
                suffix_bytes,
                plan,
                err,
            )
        }
    }
    assert_eq!(
        until_nul_for_suffix(b"abcdefghij", 8, 3, &mut plan, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(
        plan,
        StrfenceUntilNulPlan {
            retained_len: 5,
            original_len: 10,
            dropped_bytes: 5,
            was_truncated: true,
            stopped_at_nul: false,
        }
    );
    assert_eq!(
        until_nul_for_suffix(b"abcdef\0gh", 8, 3, &mut plan, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(
        plan,
        StrfenceUntilNulPlan {
            retained_len: 6,
            original_len: 9,
            dropped_bytes: 3,
            was_truncated: true,
            stopped_at_nul: true,
        }
    );
    assert_eq!(
        until_nul_for_suffix(b"ab\0c", 2, 3, &mut plan, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!((plan.retained_len, plan.stopped_at_nul), (2, true));
    assert_eq!(
        until_nul_for_suffix(b"abcdef", 8, 3, &mut plan, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!((plan.retained_len, plan.was_truncated), (6, false));
    assert_eq!(
        until_nul_for_suffix(bad, 2, 1, &mut plan, &mut err),
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!((err.valid_up_to, err.error_len), (6, 1));

    // The suffix write: the payload cap `dst_len - 1` stops the prefix, the suffix fills
    // the reserved room, and the counts separate input from marker.
    let mut res = StrfenceCStrWriteResult::default();
    fn write_for_suffix(
        dst: &mut [u8],
        input: &[u8],
        suffix: &[u8],
        res: &mut StrfenceCStrWriteResult,
        err: &mut StrfenceUtf8Error,
    ) -> StrfenceStatus {
        unsafe {
            strfence_cstr_write_prefix_for_suffix(
                dst.as_mut_ptr(),
                dst.len(),
                input.as_ptr(),
                input.len(),
                suffix.as_ptr(),
                suffix.len(),
                res,
                err,
            )
        }
    }
    let result = |written_bytes,
                  retained_prefix_bytes,
                  original_len,
                  nul_terminated,
                  truncated_at_nul,
                  suffix_applied| {
        StrfenceCStrWriteResult {
            written_bytes,
            original_len,
            dropped_bytes: original_len - retained_prefix_bytes,
            nul_terminated,
            truncated_at_nul,
            was_truncated: retained_prefix_bytes < original_len,
            retained_prefix_bytes,
            suffix_applied,
        }
    };

    // A 5-byte suffix cannot fit the 4-byte payload cap: only the NUL is written.
    let mut dst = [0xAA_u8; 5];
    assert_eq!(
        write_for_suffix(&mut dst, b"abcdef", b".....", &mut res, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(dst, [0, 0xAA, 0xAA, 0xAA, 0xAA]);
    assert_eq!(res, result(0, 0, 6, true, false, false));
    // A 4-byte suffix fills the cap: "....\0".
    assert_eq!(
        write_for_suffix(&mut dst, b"abcdef", b"....", &mut res, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(dst, *b"....\0");
    assert_eq!(res, result(4, 0, 6, true, false, true));
    // "a🦀b" into dst_len 5: the 4-byte scalar is never split, so "a...\0".
    assert_eq!(
        write_for_suffix(&mut dst, "a🦀b".as_bytes(), b"...", &mut res, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(dst, *b"a...\0");
    assert_eq!(res, result(4, 1, 6, true, false, true));
    // "abcdef\0gh" into dst_len 5: the cap stops the prefix before the `\0` is reached.
    assert_eq!(
        write_for_suffix(&mut dst, b"abcdef\0gh", b"...", &mut res, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(dst, *b"a...\0");
    assert_eq!(res, result(4, 1, 9, true, false, true));
    // "ab\0cd" into dst_len 8: an interior `\0` stopped the prefix, so no suffix.
    let mut dst8 = [0xAA_u8; 8];
    assert_eq!(
        write_for_suffix(&mut dst8, b"ab\0cd", b"...", &mut res, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(&dst8[..3], b"ab\0");
    assert_eq!(res, result(2, 2, 5, true, true, false));
    // "café" into dst_len 6: unchanged, no suffix.
    assert_eq!(
        write_for_suffix(&mut dst8, "café".as_bytes(), b"...", &mut res, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(&dst8[..6], b"caf\xC3\xA9\0");
    assert_eq!(res, result(5, 5, 5, true, false, false));
    // dst_len 1 writes only the NUL; dst_len 0 writes nothing.
    let mut one = [0xAA_u8; 1];
    assert_eq!(
        write_for_suffix(&mut one, b"abcdef", b"...", &mut res, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(one, [0]);
    assert_eq!(res, result(0, 0, 6, true, false, false));
    assert_eq!(
        write_for_suffix(&mut [], b"abcdef", b"...", &mut res, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(res, result(0, 0, 6, false, false, false));

    // An empty suffix equals `strfence_cstr_write_prefix` byte for byte.
    let mut a = [0xEE_u8; 5];
    let mut b = [0xEE_u8; 5];
    let mut plain = StrfenceCStrWriteResult::default();
    assert_eq!(
        write_for_suffix(&mut a, b"caf\xC3\xA9", b"", &mut res, &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe {
            strfence_cstr_write_prefix(
                b.as_mut_ptr(),
                5,
                b"caf\xC3\xA9".as_ptr(),
                5,
                &mut plain,
                &mut err,
            )
        },
        StrfenceStatus::Ok
    );
    assert_eq!(res, plain);
    assert_eq!((res.retained_prefix_bytes, res.written_bytes), (3, 3));
    assert_eq!(a, b);

    // Contracts: the suffix is validated like the input, may not carry `\0`, may not
    // overlap `dst` (whose bytes are then not read), and must be non-null even when empty.
    let mut fresh = [0xff; 8];
    assert_eq!(
        write_for_suffix(&mut fresh, b"abc", b"\xff", &mut res, &mut err),
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!((err.valid_up_to, err.error_len), (0, 1));
    assert_eq!(
        write_for_suffix(&mut fresh, b"abc", b".\0.", &mut res, &mut err),
        StrfenceStatus::InvalidArgument
    );
    assert_eq!(
        write_for_suffix(&mut fresh, b"abc\xff", b"...", &mut res, &mut err),
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!((err.valid_up_to, err.error_len), (3, 1));
    assert_eq!(
        unsafe {
            strfence_cstr_write_prefix_for_suffix(
                fresh.as_mut_ptr(),
                8,
                b"abc".as_ptr(),
                3,
                fresh.as_ptr(),
                2,
                &mut res,
                &mut err,
            )
        },
        StrfenceStatus::InvalidArgument
    );
    assert_eq!(
        unsafe {
            strfence_cstr_write_prefix_for_suffix(
                fresh.as_mut_ptr(),
                8,
                b"abc".as_ptr(),
                3,
                ptr::null(),
                0,
                &mut res,
                &mut err,
            )
        },
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        unsafe {
            strfence_cstr_write_prefix_for_suffix(
                fresh.as_mut_ptr(),
                8,
                b"abc".as_ptr(),
                3,
                b"...".as_ptr(),
                3,
                ptr::null_mut(),
                &mut err,
            )
        },
        StrfenceStatus::NullPointer
    );
}

#[test]
fn in_place_cstr_writer_with_suffix_appends_only_after_capacity_truncation() {
    let mut err = StrfenceUtf8Error::default();
    let mut n = 0_usize;
    let mut b = false;
    let mut store = aligned_in_place_storage::<12>();
    let cptr = store.as_mut_ptr().cast::<StrfenceCStrWriter>();
    let mut cdst = [0xAA_u8; 8];
    let mut cr = StrfenceBoundedCStrResult::default();

    fn init_with_suffix(
        cptr: *mut StrfenceCStrWriter,
        dst: &mut [u8],
        nul_sanitized: bool,
        suffix: &[u8],
        err: &mut StrfenceUtf8Error,
    ) -> StrfenceStatus {
        unsafe {
            strfence_cstr_writer_init_with_suffix(
                cptr,
                dst.as_mut_ptr(),
                dst.len(),
                nul_sanitized,
                suffix.as_ptr(),
                suffix.len(),
                err,
            )
        }
    }
    fn write(
        cptr: *mut StrfenceCStrWriter,
        part: &[u8],
        err: &mut StrfenceUtf8Error,
    ) -> StrfenceStatus {
        unsafe { strfence_cstr_writer_write(cptr, part.as_ptr(), part.len(), err) }
    }
    fn finish(cptr: *mut StrfenceCStrWriter, cr: &mut StrfenceBoundedCStrResult) -> StrfenceStatus {
        unsafe { strfence_cstr_writer_finish(cptr, cr) }
    }

    // "ab\0cd" with "...": the interior `\0` stopped the prefix, so no suffix is appended.
    assert_eq!(
        init_with_suffix(cptr, &mut cdst, false, b"...", &mut err),
        StrfenceStatus::Ok
    );
    // The suffix is not reserved up front: the payload capacity is still `dst_len - 1`.
    assert_eq!(
        unsafe { strfence_cstr_writer_payload_capacity(cptr, &mut n) },
        StrfenceStatus::Ok
    );
    assert_eq!(n, 7);
    assert_eq!(write(cptr, b"ab\0cd", &mut err), StrfenceStatus::Ok);
    assert_eq!(
        unsafe { strfence_cstr_writer_had_nul(cptr, &mut b) },
        StrfenceStatus::Ok
    );
    assert!(b);
    assert_eq!(finish(cptr, &mut cr), StrfenceStatus::Ok);
    assert_eq!(
        cr,
        StrfenceBoundedCStrResult {
            written_bytes: 2,
            retained_raw_bytes: 2,
            original_len: 5,
            dropped_bytes: 3,
            was_truncated: true,
            nul_terminated: true,
            had_nul: true,
            suffix_applied: false,
        }
    );
    assert_eq!(&cdst[..3], b"ab\0");

    // "abcdef\0gh" into dst_len 5: the payload cap truncates before the `\0` is reached.
    let mut cdst5 = [0xAA_u8; 5];
    assert_eq!(
        init_with_suffix(cptr, &mut cdst5, false, b"...", &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(write(cptr, b"abcdef\0gh", &mut err), StrfenceStatus::Ok);
    // Before finish the payload holds the retained prefix alone.
    assert_eq!(
        unsafe { strfence_cstr_writer_written_bytes(cptr, &mut n) },
        StrfenceStatus::Ok
    );
    assert_eq!(n, 1);
    assert_eq!(
        unsafe { strfence_cstr_writer_retained_raw_bytes(cptr, &mut n) },
        StrfenceStatus::Ok
    );
    assert_eq!(n, 1);
    assert_eq!(
        unsafe { strfence_cstr_writer_original_len(cptr, &mut n) },
        StrfenceStatus::Ok
    );
    assert_eq!(n, 9);
    assert_eq!(
        unsafe { strfence_cstr_writer_was_truncated(cptr, &mut b) },
        StrfenceStatus::Ok
    );
    assert!(b);
    assert_eq!(
        unsafe { strfence_cstr_writer_had_nul(cptr, &mut b) },
        StrfenceStatus::Ok
    );
    assert!(!b);
    assert_eq!(finish(cptr, &mut cr), StrfenceStatus::Ok);
    assert_eq!(
        cr,
        StrfenceBoundedCStrResult {
            written_bytes: 4,
            retained_raw_bytes: 1,
            original_len: 9,
            dropped_bytes: 8,
            was_truncated: true,
            nul_terminated: true,
            had_nul: false,
            suffix_applied: true,
        }
    );
    assert_eq!(cdst5, *b"a...\0");

    // Fragmented writes reserve room only once output overflows.
    assert_eq!(
        init_with_suffix(cptr, &mut cdst, false, b"...", &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(write(cptr, b"abcde", &mut err), StrfenceStatus::Ok);
    assert_eq!(
        unsafe { strfence_cstr_writer_written_bytes(cptr, &mut n) },
        StrfenceStatus::Ok
    );
    assert_eq!(n, 5);
    assert_eq!(write(cptr, b"fg", &mut err), StrfenceStatus::Ok);
    assert_eq!(write(cptr, b"h", &mut err), StrfenceStatus::Ok);
    assert_eq!(
        unsafe { strfence_cstr_writer_written_bytes(cptr, &mut n) },
        StrfenceStatus::Ok
    );
    assert_eq!(n, 4);
    assert_eq!(finish(cptr, &mut cr), StrfenceStatus::Ok);
    assert_eq!(
        cr,
        StrfenceBoundedCStrResult {
            written_bytes: 7,
            retained_raw_bytes: 4,
            original_len: 8,
            dropped_bytes: 4,
            was_truncated: true,
            nul_terminated: true,
            had_nul: false,
            suffix_applied: true,
        }
    );
    assert_eq!(&cdst, b"abcd...\0");

    // A suffix longer than the payload capacity leaves an empty prefix and is omitted.
    assert_eq!(
        init_with_suffix(cptr, &mut cdst5, false, b".....", &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(write(cptr, b"abcdef", &mut err), StrfenceStatus::Ok);
    assert_eq!(finish(cptr, &mut cr), StrfenceStatus::Ok);
    assert_eq!(
        (
            cr.written_bytes,
            cr.retained_raw_bytes,
            cr.suffix_applied,
            cr.nul_terminated
        ),
        (0, 0, false, true)
    );
    // Bytes past the `\0` are unspecified once the reservation has backed the prefix off.
    assert_eq!(cdst5[0], 0);

    // Everything fits: no suffix, nothing dropped.
    assert_eq!(
        init_with_suffix(cptr, &mut cdst, false, b"...", &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(write(cptr, b"caf\xC3\xA9", &mut err), StrfenceStatus::Ok);
    assert_eq!(finish(cptr, &mut cr), StrfenceStatus::Ok);
    assert_eq!(
        (
            cr.written_bytes,
            cr.retained_raw_bytes,
            cr.dropped_bytes,
            cr.suffix_applied
        ),
        (5, 5, 0, false)
    );
    assert_eq!(&cdst[..6], b"caf\xC3\xA9\0");

    // The sanitized policy never splits a U+FFFD when backing off for the suffix:
    // "a\0\0b" into dst_len 8 keeps 'a' + U+FFFD (4 of the 4 reserved bytes) before "...".
    assert_eq!(
        init_with_suffix(cptr, &mut cdst, true, b"...", &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(write(cptr, b"a\0\0b", &mut err), StrfenceStatus::Ok);
    assert_eq!(finish(cptr, &mut cr), StrfenceStatus::Ok);
    assert_eq!(
        cr,
        StrfenceBoundedCStrResult {
            written_bytes: 7,
            retained_raw_bytes: 2,
            original_len: 4,
            dropped_bytes: 2,
            was_truncated: true,
            nul_terminated: true,
            had_nul: true,
            suffix_applied: true,
        }
    );
    assert_eq!(&cdst, b"a\xEF\xBF\xBD...\0");

    // An empty suffix behaves exactly like `strfence_cstr_writer_init`.
    assert_eq!(
        init_with_suffix(cptr, &mut cdst, false, b"", &mut err),
        StrfenceStatus::Ok
    );
    assert_eq!(write(cptr, b"ab\0cd", &mut err), StrfenceStatus::Ok);
    assert_eq!(finish(cptr, &mut cr), StrfenceStatus::Ok);
    assert_eq!(
        (cr.written_bytes, cr.had_nul, cr.suffix_applied),
        (2, true, false)
    );
    assert_eq!(&cdst[..3], b"ab\0");

    // Contracts: strict UTF-8, no `\0`, no overlap with `dst` (whose bytes are then not read),
    // non-null even when empty.
    let mut fresh = [0xff; 8];
    assert_eq!(
        init_with_suffix(cptr, &mut fresh, false, b"\xff", &mut err),
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!((err.valid_up_to, err.error_len), (0, 1));
    assert_eq!(
        init_with_suffix(cptr, &mut fresh, false, b".\0", &mut err),
        StrfenceStatus::InvalidArgument
    );
    assert_eq!(
        unsafe {
            strfence_cstr_writer_init_with_suffix(
                cptr,
                fresh.as_mut_ptr(),
                8,
                false,
                fresh.as_ptr(),
                2,
                &mut err,
            )
        },
        StrfenceStatus::InvalidArgument
    );
    assert_eq!(
        unsafe {
            strfence_cstr_writer_init_with_suffix(
                ptr::null_mut(),
                fresh.as_mut_ptr(),
                8,
                false,
                b"".as_ptr(),
                0,
                &mut err,
            )
        },
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        unsafe {
            strfence_cstr_writer_init_with_suffix(
                cptr,
                ptr::null_mut(),
                8,
                false,
                b"".as_ptr(),
                0,
                &mut err,
            )
        },
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        unsafe {
            strfence_cstr_writer_init_with_suffix(
                cptr,
                fresh.as_mut_ptr(),
                8,
                false,
                ptr::null(),
                0,
                &mut err,
            )
        },
        StrfenceStatus::NullPointer
    );
    // The suffix-carrying handle still fits the documented in-place storage.
    assert_eq!(
        strfence_cstr_writer_sizeof(),
        size_of::<StrfenceCStrWriter>()
    );
    assert!(size_of::<StrfenceCStrWriter>() <= 96);
}

#[test]
fn chunk_init_reports_a_zero_limit_before_validating() {
    let mut cursor = core::mem::MaybeUninit::<StrfenceChunkCursor>::uninit();
    let mut err = StrfenceChunkError::default();
    // Malformed at offset 2, yet the limit is what is reported and the input is not scanned.
    assert_eq!(
        unsafe {
            strfence_chunk_utf8_init(cursor.as_mut_ptr(), b"ab\xffcd".as_ptr(), 5, 0, &mut err)
        },
        StrfenceStatus::ZeroLimit
    );
    assert_eq!(err.utf8, StrfenceUtf8Error::default());
    assert_eq!(
        unsafe {
            strfence_chunk_utf8_init(cursor.as_mut_ptr(), b"ab\xffcd".as_ptr(), 5, 4, &mut err)
        },
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!(err.utf8.valid_up_to, 2);

    // The Markdown chunker reports the same errors in the same order.
    let mut markdown = core::mem::MaybeUninit::<StrfenceMarkdownChunker>::uninit();
    let mut init = |max_bytes| {
        let (storage, input) = (markdown.as_mut_ptr(), b"ab\xffcd".as_ptr());
        let status =
            unsafe { strfence_markdown_chunker_init(storage, input, 5, max_bytes, &mut err) };
        (status, err)
    };
    assert_eq!(
        init(0),
        (StrfenceStatus::ZeroLimit, StrfenceChunkError::default())
    );
    let (status, err) = init(4);
    assert_eq!(status, StrfenceStatus::InvalidUtf8);
    assert_eq!((err.utf8.valid_up_to, err.utf8.error_len), (2, 1));
    assert_eq!((err.offset, err.required, err.limit), (0, 0, 0));
}

#[test]
fn character_clamps_keep_four_byte_scalars_whole() {
    // Five scalars of 4 bytes: `max_chars` of them take the full `4 * max_chars` bytes, the
    // widest window the trusted scan may need to look at.
    let input = "🦀🦀🦀🦀🦀".as_bytes();
    let mut err = StrfenceUtf8Error::default();
    for max_chars in 0..=6_usize {
        let kept = 4 * max_chars.min(5);
        let mut validated = StrfenceClampResult::default();
        let mut trusted = StrfenceClampResult::default();
        unsafe {
            assert_eq!(
                strfence_clamp_chars(
                    input.as_ptr(),
                    input.len(),
                    max_chars,
                    &mut validated,
                    &mut err
                ),
                StrfenceStatus::Ok
            );
            assert_eq!(
                strfence_clamp_chars_trusted(input.as_ptr(), input.len(), max_chars, &mut trusted),
                StrfenceStatus::Ok
            );
        }
        assert_eq!(validated.retained_len, kept, "max_chars={max_chars}");
        assert_eq!(trusted, validated, "max_chars={max_chars}");

        for suffix_chars in 0..=3_usize {
            let kept = if max_chars >= 5 {
                20
            } else {
                4 * max_chars.saturating_sub(suffix_chars)
            };
            unsafe {
                assert_eq!(
                    strfence_clamp_chars_for_suffix(
                        input.as_ptr(),
                        input.len(),
                        max_chars,
                        suffix_chars,
                        &mut validated,
                        &mut err
                    ),
                    StrfenceStatus::Ok
                );
                assert_eq!(
                    strfence_clamp_chars_for_suffix_trusted(
                        input.as_ptr(),
                        input.len(),
                        max_chars,
                        suffix_chars,
                        &mut trusted
                    ),
                    StrfenceStatus::Ok
                );
            }
            let params = format!("max_chars={max_chars} suffix_chars={suffix_chars}");
            assert_eq!(validated.retained_len, kept, "{params}");
            assert_eq!(trusted, validated, "{params}");
        }
    }
}

/// Pushes `chunks` into `handle`, finishes it, and returns the summary with the finalized text
/// read through `strfence_stream_clamper_data`.
fn finish_clamper(
    handle: *mut StrfenceStreamClamper,
    chunks: &[&[u8]],
) -> (StrfenceStreamClampResult, Vec<u8>) {
    let mut err = StrfenceStreamUtf8Error::default();
    for chunk in chunks {
        assert_eq!(
            unsafe { strfence_stream_clamper_push(handle, chunk.as_ptr(), chunk.len(), &mut err) },
            StrfenceStatus::Ok
        );
    }
    let mut res = StrfenceStreamClampResult::default();
    let (mut data, mut len) = (ptr::null(), 0);
    unsafe {
        assert_eq!(
            strfence_stream_clamper_finish(handle, &mut res, &mut err),
            StrfenceStatus::Ok
        );
        assert_eq!(
            strfence_stream_clamper_data(handle, &mut data, &mut len),
            StrfenceStatus::Ok
        );
        assert_eq!(len, res.retained_len, "`retained_len` is the data length");
        (res, core::slice::from_raw_parts(data, len).to_vec())
    }
}

#[test]
fn stream_clamper_with_suffix_appends_only_after_overflow() {
    let mut err = StrfenceUtf8Error::default();
    let mut store = aligned_in_place_storage::<24>();
    let handle = store.as_mut_ptr().cast::<StrfenceStreamClamper>();
    let init = |buf: &mut [u8], suffix: &[u8], err: &mut StrfenceUtf8Error| unsafe {
        strfence_stream_clamper_init_with_suffix(
            handle,
            buf.as_mut_ptr(),
            buf.len(),
            suffix.as_ptr(),
            suffix.len(),
            err,
        )
    };

    // 11 stream bytes into 7: the prefix backs off to the scalar boundary within 7 - 3 bytes.
    let mut buf = [0xAA_u8; 7];
    assert_eq!(init(&mut buf, b"...", &mut err), StrfenceStatus::Ok);
    let mut cap = 0;
    assert_eq!(
        unsafe { strfence_stream_clamper_max_bytes(handle, &mut cap) },
        StrfenceStatus::Ok
    );
    assert_eq!(cap, 7, "the suffix is not reserved up front");
    let (res, text) = finish_clamper(handle, &["café".as_bytes(), b" world"]);
    assert_eq!(text, b"caf...");
    assert_eq!(
        res,
        StrfenceStreamClampResult {
            original_len: 11,
            dropped_bytes: 8,
            retained_len: 6,
            was_truncated: true,
            retained_prefix_bytes: 3,
            suffix_applied: true,
        }
    );
    // `strfence_stream_clamper_copy` needs room for the suffix as well.
    let (mut copied, mut written) = ([0_u8; 6], 0);
    unsafe {
        assert_eq!(
            strfence_stream_clamper_copy(handle, copied.as_mut_ptr(), 5, &mut written),
            StrfenceStatus::BufferTooSmall
        );
        assert_eq!(
            strfence_stream_clamper_copy(handle, copied.as_mut_ptr(), 6, &mut written),
            StrfenceStatus::Ok
        );
        strfence_stream_clamper_deinit(handle);
    }
    assert_eq!((written, &copied), (6, b"caf..."));
    assert_eq!(&buf[..6], b"caf...");

    // Every buffer size and suffix, in place and heap-owned, agrees with the core clamper.
    let stream = "aé🦀 b";
    for cap in 0..=stream.len() + 1 {
        for suffix in ["", ".", "...", "…", "longer than all"] {
            let mut core_buf = vec![0_u8; cap];
            let mut core = strfence::stream::StreamClamper::with_suffix(&mut core_buf, suffix);
            core.push(stream.as_bytes()).unwrap();
            let core = core.finish().unwrap();
            let expected = StrfenceStreamClampResult {
                original_len: core.original_len(),
                dropped_bytes: core.dropped_bytes(),
                retained_len: core.text().len(),
                was_truncated: core.was_truncated(),
                retained_prefix_bytes: core.retained_prefix_bytes(),
                suffix_applied: core.suffix_applied(),
            };
            let expected = (expected, core.text().as_bytes().to_vec());
            let params = format!("cap={cap} suffix={suffix:?}");
            let (head, tail) = stream.as_bytes().split_at(3);

            let mut buf = vec![0_u8; cap];
            assert_eq!(
                init(&mut buf, suffix.as_bytes(), &mut err),
                StrfenceStatus::Ok
            );
            assert_eq!(finish_clamper(handle, &[head, tail]), expected, "{params}");
            unsafe { strfence_stream_clamper_deinit(handle) };

            assert_eq!(
                unsafe {
                    strfence_stream_clamper_init_alloc_with_suffix(
                        handle,
                        cap,
                        suffix.as_ptr(),
                        suffix.len(),
                        &mut err,
                    )
                },
                StrfenceStatus::Ok
            );
            assert_eq!(finish_clamper(handle, &[head, tail]), expected, "{params}");
            unsafe { strfence_stream_clamper_deinit(handle) };

            let mut status = StrfenceStatus::InternalError;
            let boxed = unsafe {
                strfence_stream_clamper_new_with_suffix(
                    cap,
                    suffix.as_ptr(),
                    suffix.len(),
                    &mut status,
                    &mut err,
                )
            };
            assert_eq!(status, StrfenceStatus::Ok);
            assert_eq!(finish_clamper(boxed, &[head, tail]), expected, "{params}");
            unsafe { strfence_stream_clamper_free(boxed) };
        }
    }

    // A suffix longer than the buffer leaves an empty prefix and is omitted.
    let mut tiny = [0xAA_u8; 2];
    assert_eq!(init(&mut tiny, b"...", &mut err), StrfenceStatus::Ok);
    let (res, text) = finish_clamper(handle, &[b"abc"]);
    assert_eq!(text, b"");
    assert_eq!(
        (
            res.retained_prefix_bytes,
            res.was_truncated,
            res.suffix_applied
        ),
        (0, true, false)
    );
    unsafe { strfence_stream_clamper_deinit(handle) };

    // Contracts: strict UTF-8 and non-null suffixes, each with the plain constructor's own.
    assert_eq!(
        init(&mut tiny, b".\xff", &mut err),
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!((err.valid_up_to, err.error_len), (1, 1));
    let base = tiny.as_mut_ptr();
    let dot = b".".as_ptr();
    unsafe {
        assert_eq!(
            strfence_stream_clamper_init_with_suffix(handle, base, 2, ptr::null(), 0, &mut err),
            StrfenceStatus::NullPointer
        );
        assert_eq!(
            strfence_stream_clamper_init_with_suffix(handle, ptr::null_mut(), 2, dot, 1, &mut err),
            StrfenceStatus::NullPointer
        );
        assert_eq!(
            strfence_stream_clamper_init_with_suffix(handle, base, usize::MAX, dot, 1, &mut err),
            StrfenceStatus::LengthOverflow
        );
        assert_eq!(
            strfence_stream_clamper_init_with_suffix(ptr::null_mut(), base, 2, dot, 1, &mut err),
            StrfenceStatus::NullPointer
        );
        assert_eq!(
            strfence_stream_clamper_init_alloc_with_suffix(handle, 4, ptr::null(), 0, &mut err),
            StrfenceStatus::NullPointer
        );
        assert_eq!(
            strfence_stream_clamper_init_alloc_with_suffix(
                handle,
                4,
                b"ab\xff".as_ptr(),
                3,
                &mut err
            ),
            StrfenceStatus::InvalidUtf8
        );
        assert_eq!(err.valid_up_to, 2);
        assert_eq!(
            strfence_stream_clamper_init_alloc_with_suffix(handle, usize::MAX, dot, 1, &mut err),
            StrfenceStatus::LengthOverflow
        );
    }
    // The heap constructor reports each cause through `out_status`, and both out-pointers are
    // optional.
    let new = |max_bytes, suffix: *const u8, len, err: *mut StrfenceUtf8Error| {
        let mut status = StrfenceStatus::Ok;
        let handle = unsafe {
            strfence_stream_clamper_new_with_suffix(max_bytes, suffix, len, &mut status, err)
        };
        assert!(handle.is_null());
        status
    };
    assert_eq!(
        new(4, ptr::null(), 0, &mut err),
        StrfenceStatus::NullPointer
    );
    assert_eq!(
        new(4, b"\xff".as_ptr(), 1, &mut err),
        StrfenceStatus::InvalidUtf8
    );
    assert_eq!((err.valid_up_to, err.error_len), (0, 1));
    assert_eq!(
        new(usize::MAX, dot, 1, &mut err),
        StrfenceStatus::LengthOverflow
    );
    let mut backing = aligned_in_place_storage::<8>();
    assert_eq!(
        new(4, dot, 1, misaligned_ptr(&mut backing)),
        StrfenceStatus::InvalidArgument
    );
    assert_eq!(backing, [0; 8]);
    let bare = unsafe {
        strfence_stream_clamper_new_with_suffix(4, dot, 1, ptr::null_mut(), ptr::null_mut())
    };
    assert_eq!(finish_clamper(bare, &[b"abcdef"]).1, b"abc.");
    unsafe { strfence_stream_clamper_free(bare) };
}

#[test]
fn stream_clamper_copy_rejects_a_destination_inside_the_prefix_buffer() {
    let mut store = aligned_in_place_storage::<24>();
    let handle = store.as_mut_ptr().cast::<StrfenceStreamClamper>();
    let mut mem = [b'#'; 12];
    // One raw pointer for every access, as a C caller has.
    let base = mem.as_mut_ptr();
    assert_eq!(
        unsafe { strfence_stream_clamper_init(handle, base, 4) },
        StrfenceStatus::Ok
    );
    assert_eq!(finish_clamper(handle, &[b"abcdef"]).1, b"abcd");
    let mut written = 99;
    for offset in [0, 3] {
        assert_eq!(
            unsafe { strfence_stream_clamper_copy(handle, base.add(offset), 4, &mut written) },
            StrfenceStatus::InvalidArgument,
            "offset {offset}"
        );
    }
    assert_eq!(written, 99);
    assert_eq!(
        unsafe { strfence_stream_clamper_copy(handle, base.add(4), 8, &mut written) },
        StrfenceStatus::Ok
    );
    unsafe { strfence_stream_clamper_deinit(handle) };
    assert_eq!(written, 4);
    assert_eq!(&mem, b"abcdabcd####");
}

/// Initializes the named `*_init_with_suffix` shim of an encoded writer over `dst`.
macro_rules! init_encoded {
    ($init:ident, $writer:expr, $dst:expr, $dst_len:expr, $suffix:expr, $err:expr) => {{
        let suffix: &[u8] = $suffix;
        unsafe { $init($writer, $dst, $dst_len, suffix.as_ptr(), suffix.len(), $err) }
    }};
}

#[test]
fn in_place_encoded_writers_with_suffix_match_core_semantics() {
    let mut err = StrfenceUtf8Error::default();

    // JSON: `a\"bcdef` overflows 8 bytes, so the output backs off to the last item within
    // 8 - 3 bytes; the suffix is copied verbatim and counts only in `written_bytes`.
    let mut store = aligned_in_place_storage::<12>();
    let writer = store.as_mut_ptr().cast::<StrfenceJsonWriter>();
    let mut dst = [0_u8; 8];
    assert_eq!(
        init_encoded!(
            strfence_json_writer_init_with_suffix,
            writer,
            dst.as_mut_ptr(),
            8,
            b"...",
            &mut err
        ),
        StrfenceStatus::Ok
    );
    let mut n = 0;
    let mut res = StrfenceEncodedWriteResult::default();
    unsafe {
        assert_eq!(
            strfence_json_writer_write(writer, b"a\"bcd".as_ptr(), 5, &mut err),
            StrfenceStatus::Ok
        );
        // Nothing is reserved before the overflow.
        assert_eq!(
            strfence_json_writer_written_bytes(writer, &mut n),
            StrfenceStatus::Ok
        );
        assert_eq!(n, 6);
        assert_eq!(
            strfence_json_writer_write(writer, b"efg".as_ptr(), 3, &mut err),
            StrfenceStatus::Ok
        );
        assert_eq!(
            strfence_json_writer_finish(writer, &mut res),
            StrfenceStatus::Ok
        );
    }
    assert_eq!(
        res,
        StrfenceEncodedWriteResult {
            written_bytes: 8,
            retained_raw_bytes: 4,
            original_len: 8,
            dropped_bytes: 4,
            was_truncated: true,
            suffix_applied: true,
        }
    );
    assert_eq!(&dst, b"a\\\"bc...");

    // Every capacity and suffix agrees with the core writer, for input written in two parts.
    macro_rules! matches_core {
        ($kind:literal, $handle:ty, $core:ty, $init:ident, $write:ident, $finish:ident) => {
            let writer = store.as_mut_ptr().cast::<$handle>();
            let input = "a<\"é\n🦀&z";
            for cap in 0..=40_usize {
                for suffix in [
                    "",
                    ".",
                    "%E2%80%A6",
                    "…",
                    "longer than every capacity used in this test",
                ] {
                    let params = format!("{} cap={cap} suffix={suffix:?}", $kind);
                    let mut core_buf = vec![0_u8; cap];
                    let mut core = <$core>::with_suffix(&mut core_buf, suffix);
                    core::fmt::Write::write_str(&mut core, input).unwrap();
                    let core = core.finish();

                    let mut dst = vec![0_u8; cap];
                    assert_eq!(
                        init_encoded!(
                            $init,
                            writer,
                            dst.as_mut_ptr(),
                            cap,
                            suffix.as_bytes(),
                            &mut err
                        ),
                        StrfenceStatus::Ok
                    );
                    let (head, tail) = input.as_bytes().split_at(5);
                    for part in [head, tail] {
                        assert_eq!(
                            unsafe { $write(writer, part.as_ptr(), part.len(), &mut err) },
                            StrfenceStatus::Ok
                        );
                    }
                    assert_eq!(unsafe { $finish(writer, &mut res) }, StrfenceStatus::Ok);
                    assert_eq!(
                        res,
                        StrfenceEncodedWriteResult {
                            written_bytes: core.written_bytes(),
                            retained_raw_bytes: core.retained_raw_bytes(),
                            original_len: core.original_len(),
                            dropped_bytes: core.dropped_bytes(),
                            was_truncated: core.was_truncated(),
                            suffix_applied: core.suffix_applied(),
                        },
                        "{params}"
                    );
                    assert_eq!(
                        &dst[..res.written_bytes],
                        core.text().as_bytes(),
                        "{params}"
                    );
                }
            }

            // Contracts: strict UTF-8 and non-null, like `strfence_bounded_writer_init`.
            let mut dst = [b'#'; 8];
            let base = dst.as_mut_ptr();
            assert_eq!(
                init_encoded!($init, writer, base, 8, b"ab\xff", &mut err),
                StrfenceStatus::InvalidUtf8
            );
            assert_eq!((err.valid_up_to, err.error_len), (2, 1));
            assert_eq!(
                init_encoded!($init, ptr::null_mut(), base, 8, b".", &mut err),
                StrfenceStatus::NullPointer
            );
            assert_eq!(
                init_encoded!($init, writer, ptr::null_mut(), 8, b".", &mut err),
                StrfenceStatus::NullPointer
            );
            assert_eq!(
                init_encoded!($init, writer, base, usize::MAX, b".", &mut err),
                StrfenceStatus::LengthOverflow
            );
            assert_eq!(
                unsafe { $init(writer, base, 8, ptr::null(), 0, &mut err) },
                StrfenceStatus::NullPointer
            );
            assert_eq!(dst, [b'#'; 8]);
        };
    }
    matches_core!(
        "json",
        StrfenceJsonWriter,
        strfence::stream_encode::BoundedJsonWriter<'_, '_>,
        strfence_json_writer_init_with_suffix,
        strfence_json_writer_write,
        strfence_json_writer_finish
    );
    matches_core!(
        "url",
        StrfenceUrlWriter,
        strfence::stream_encode::BoundedUrlWriter<'_, '_>,
        strfence_url_writer_init_with_suffix,
        strfence_url_writer_write,
        strfence_url_writer_finish
    );
    matches_core!(
        "xml",
        StrfenceXmlWriter,
        strfence::stream_encode::BoundedXmlWriter<'_, '_>,
        strfence_xml_writer_init_with_suffix,
        strfence_xml_writer_write,
        strfence_xml_writer_finish
    );
}

#[test]
fn sanitized_cstr_writer_reports_had_nul_for_the_retained_output() {
    let mut err = StrfenceUtf8Error::default();
    let mut store = aligned_in_place_storage::<12>();
    let writer = store.as_mut_ptr().cast::<StrfenceCStrWriter>();
    let mut dst = [0_u8; 8];
    let mut had_nul = false;
    let mut res = StrfenceBoundedCStrResult::default();
    let with_nul = b"abc\0";
    unsafe {
        assert_eq!(
            strfence_cstr_writer_init_with_suffix(
                writer,
                dst.as_mut_ptr(),
                8,
                true,
                b"...".as_ptr(),
                3,
                &mut err
            ),
            StrfenceStatus::Ok
        );
        assert_eq!(
            strfence_cstr_writer_write(writer, with_nul.as_ptr(), with_nul.len(), &mut err),
            StrfenceStatus::Ok
        );
        assert_eq!(
            strfence_cstr_writer_had_nul(writer, &mut had_nul),
            StrfenceStatus::Ok
        );
        assert!(had_nul, "the replacement is in the output so far");
        // The overflow backs off to 7 - 3 payload bytes, dropping the only U+FFFD.
        assert_eq!(
            strfence_cstr_writer_write(writer, b"de".as_ptr(), 2, &mut err),
            StrfenceStatus::Ok
        );
        assert_eq!(
            strfence_cstr_writer_had_nul(writer, &mut had_nul),
            StrfenceStatus::Ok
        );
        assert!(!had_nul);
        assert_eq!(
            strfence_cstr_writer_finish(writer, &mut res),
            StrfenceStatus::Ok
        );
    }
    assert_eq!(&dst[..7], b"abc...\0");
    assert_eq!(
        res,
        StrfenceBoundedCStrResult {
            written_bytes: 6,
            retained_raw_bytes: 3,
            original_len: 6,
            dropped_bytes: 3,
            was_truncated: true,
            nul_terminated: true,
            had_nul: false,
            suffix_applied: true,
        }
    );
}

// The next two tests push a disjoint chunk AFTER each rejected overlapping one. That is what
// makes them catch, under Miri, a check that runs only once `&[u8]` has been formed over the lent
// buffer: the status is then still right, but the next legitimate call is undefined behaviour.
// Every access goes through one raw pointer, as it does for a C caller.

#[test]
fn streaming_handles_reject_chunks_overlapping_the_borrowed_buffer() {
    let mut serr = StrfenceStreamUtf8Error::default();
    let mut total = 0_u64;
    let mut store = aligned_in_place_storage::<24>();
    let mut mem = *b"########ijklmnop";
    let base = mem.as_mut_ptr();

    let clamper = store.as_mut_ptr().cast::<StrfenceStreamClamper>();
    let push = |chunk: *const u8, len: usize, serr: &mut StrfenceStreamUtf8Error| unsafe {
        strfence_stream_clamper_push(clamper, chunk, len, serr)
    };
    assert_eq!(
        unsafe { strfence_stream_clamper_init(clamper, base, 8) },
        StrfenceStatus::Ok
    );
    assert_eq!(push(b"XYZ".as_ptr(), 3, &mut serr), StrfenceStatus::Ok);
    for (offset, len) in [(0, 1), (2, 10), (7, 9), (0, 16)] {
        assert_eq!(
            push(unsafe { base.add(offset) }, len, &mut serr),
            StrfenceStatus::InvalidArgument,
            "offset {offset} len {len}"
        );
    }
    // An empty chunk touches nothing, wherever it points.
    assert_eq!(push(base, 0, &mut serr), StrfenceStatus::Ok);
    // The adjacent bytes are disjoint from the buffer.
    assert_eq!(
        push(unsafe { base.add(8) }, 4, &mut serr),
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_stream_clamper_total_bytes(clamper, &mut total) },
        StrfenceStatus::Ok
    );
    assert_eq!(total, 7, "rejected chunks are not counted");
    assert_eq!(finish_clamper(clamper, &[b"!"]).1, b"XYZijkl!");
    // The buffer is no longer lent after `finish`, so the finish state is what is reported.
    assert_eq!(push(base, 4, &mut serr), StrfenceStatus::StreamFinished);
    unsafe { strfence_stream_clamper_deinit(clamper) };

    let mut cerr = StrfenceStreamChunkError::default();
    let mut acc = CollectedChunks::default();
    let acc_ptr: *mut CollectedChunks = &mut acc;
    let chunker = store.as_mut_ptr().cast::<StrfenceStreamChunker>();
    let push = |chunk: *const u8, len: usize, cerr: &mut StrfenceStreamChunkError| unsafe {
        strfence_stream_chunker_push(
            chunker,
            chunk,
            len,
            Some(record_chunk),
            acc_ptr.cast(),
            cerr,
        )
    };
    assert_eq!(
        unsafe { strfence_stream_chunker_init(chunker, base, 8, &mut cerr) },
        StrfenceStatus::Ok
    );
    assert_eq!(push(b"XYZ".as_ptr(), 3, &mut cerr), StrfenceStatus::Ok);
    for (offset, len) in [(0, 1), (2, 10), (7, 9), (0, 16)] {
        assert_eq!(
            push(unsafe { base.add(offset) }, len, &mut cerr),
            StrfenceStatus::InvalidArgument,
            "offset {offset} len {len}"
        );
    }
    assert_eq!(
        push(unsafe { base.add(8) }, 8, &mut cerr),
        StrfenceStatus::Ok
    );
    assert_eq!(
        unsafe { strfence_stream_chunker_total_bytes(chunker, &mut total) },
        StrfenceStatus::Ok
    );
    assert_eq!(total, 11);
    assert_eq!(
        unsafe {
            strfence_stream_chunker_finish(chunker, Some(record_chunk), acc_ptr.cast(), &mut cerr)
        },
        StrfenceStatus::Ok
    );
    // The chunker borrows its buffer until `deinit`, so an overlap is still refused first.
    assert_eq!(push(base, 4, &mut cerr), StrfenceStatus::InvalidArgument);
    assert_eq!(
        push(b"a".as_ptr(), 1, &mut cerr),
        StrfenceStatus::StreamFinished
    );
    unsafe { strfence_stream_chunker_deinit(chunker) };
    assert_eq!(acc.data, b"XYZijklmnop");
    assert_eq!(acc.count, 2);
}

/// `strfence_cstr_writer_init_with_suffix` with `nul_sanitized = false`, in the parameter shape of
/// the other suffix constructors.
unsafe fn until_nul_writer_init_with_suffix(
    writer: *mut StrfenceCStrWriter,
    dst: *mut u8,
    dst_len: usize,
    suffix: *const u8,
    suffix_len: usize,
    out_error: *mut StrfenceUtf8Error,
) -> StrfenceStatus {
    unsafe {
        strfence_cstr_writer_init_with_suffix(
            writer, dst, dst_len, false, suffix, suffix_len, out_error,
        )
    }
}

/// Runs `$check!` once per in-place writer with its handle type, its suffix constructor, its
/// write and finish shims, its result type, and its accessors with the type each one writes.
macro_rules! for_each_writer {
    ($check:ident) => {
        $check!(
            StrfenceJsonWriter,
            strfence_json_writer_init_with_suffix,
            strfence_json_writer_write,
            strfence_json_writer_finish,
            StrfenceEncodedWriteResult,
            [
                strfence_json_writer_capacity: usize,
                strfence_json_writer_written_bytes: usize,
                strfence_json_writer_retained_raw_bytes: usize,
                strfence_json_writer_original_len: usize,
                strfence_json_writer_was_truncated: bool
            ]
        );
        $check!(
            StrfenceUrlWriter,
            strfence_url_writer_init_with_suffix,
            strfence_url_writer_write,
            strfence_url_writer_finish,
            StrfenceEncodedWriteResult,
            [
                strfence_url_writer_capacity: usize,
                strfence_url_writer_written_bytes: usize,
                strfence_url_writer_retained_raw_bytes: usize,
                strfence_url_writer_original_len: usize,
                strfence_url_writer_was_truncated: bool
            ]
        );
        $check!(
            StrfenceXmlWriter,
            strfence_xml_writer_init_with_suffix,
            strfence_xml_writer_write,
            strfence_xml_writer_finish,
            StrfenceEncodedWriteResult,
            [
                strfence_xml_writer_capacity: usize,
                strfence_xml_writer_written_bytes: usize,
                strfence_xml_writer_retained_raw_bytes: usize,
                strfence_xml_writer_original_len: usize,
                strfence_xml_writer_was_truncated: bool
            ]
        );
        $check!(
            StrfenceCStrWriter,
            until_nul_writer_init_with_suffix,
            strfence_cstr_writer_write,
            strfence_cstr_writer_finish,
            StrfenceBoundedCStrResult,
            [
                strfence_cstr_writer_capacity: usize,
                strfence_cstr_writer_payload_capacity: usize,
                strfence_cstr_writer_written_bytes: usize,
                strfence_cstr_writer_retained_raw_bytes: usize,
                strfence_cstr_writer_original_len: usize,
                strfence_cstr_writer_was_truncated: bool,
                strfence_cstr_writer_had_nul: bool
            ]
        );
        $check!(
            StrfenceBoundedWriter,
            strfence_bounded_writer_init,
            strfence_bounded_writer_write,
            strfence_bounded_writer_finish,
            StrfenceBoundedWriteResult,
            [
                strfence_bounded_writer_capacity: usize,
                strfence_bounded_writer_original_len: usize,
                strfence_bounded_writer_was_truncated: bool
            ]
        );
    };
}

#[test]
fn writers_reject_input_and_suffix_overlapping_dst() {
    macro_rules! check {
        ($handle:ident, $init:ident, $write:ident, $finish:ident, $result:ident, $accessors:tt) => {{
            let what = stringify!($handle);
            let mut err = StrfenceUtf8Error::default();
            let mut store = aligned_in_place_storage::<12>();
            let writer = store.as_mut_ptr().cast::<$handle>();
            let mut mem = *b"##\xff\xff\xff\xff\xff\xffcd..####";
            let base = mem.as_mut_ptr();
            let mut init = |dst: *mut u8, dst_len: usize, suffix: *const u8, suffix_len: usize| unsafe {
                let status = $init(writer, dst, dst_len, suffix, suffix_len, &mut err);
                assert_eq!(err, StrfenceUtf8Error::default(), "{what}");
                status
            };
            // A suffix anywhere inside `dst` is refused, whatever bytes it holds; one starting
            // right after it is not.
            for (offset, len) in [(0, 1), (2, 1), (7, 2), (0, 16)] {
                assert_eq!(
                    init(base, 8, unsafe { base.add(offset) }, len),
                    StrfenceStatus::InvalidArgument,
                    "{what} suffix offset {offset} len {len}"
                );
            }
            assert_eq!(
                init(base, 10, base.wrapping_add(10), 2),
                StrfenceStatus::Ok,
                "{what}"
            );
            // Nor is one that ends where `dst` starts.
            assert_eq!(
                init(base.wrapping_add(2), 8, base, 2),
                StrfenceStatus::Ok,
                "{what}"
            );
            // `dst` is re-lent, with the suffix apart from it.
            assert_eq!(
                init(base, 8, b"..".as_ptr(), 2),
                StrfenceStatus::Ok,
                "{what}"
            );

            let write = |input: *const u8, len: usize| unsafe {
                $write(writer, input, len, ptr::null_mut())
            };
            assert_eq!(write(b"ab".as_ptr(), 2), StrfenceStatus::Ok, "{what}");
            for (offset, len) in [(0, 1), (2, 4), (7, 2), (0, 16)] {
                assert_eq!(
                    write(unsafe { base.add(offset) }, len),
                    StrfenceStatus::InvalidArgument,
                    "{what} input offset {offset} len {len}"
                );
            }
            assert_eq!(write(base, 0), StrfenceStatus::Ok, "{what}");
            assert_eq!(
                write(unsafe { base.add(8) }, 2),
                StrfenceStatus::Ok,
                "{what}"
            );
            let mut res = $result::default();
            assert_eq!(unsafe { $finish(writer, &mut res) }, StrfenceStatus::Ok);
            assert_eq!((res.written_bytes, res.original_len), (4, 4), "{what}");
            assert_eq!(&mem[..4], b"abcd", "{what}");
        }};
    }
    for_each_writer!(check);
}

#[test]
fn finished_writers_report_stream_finished_and_leave_dst_alone() {
    macro_rules! check {
        (
            $handle:ident, $init:ident, $write:ident, $finish:ident, $result:ident,
            [$($accessor:ident: $ty:ty),+]
        ) => {{
            let what = stringify!($handle);
            let mut err = StrfenceUtf8Error::default();
            let mut store = aligned_in_place_storage::<12>();
            let writer = store.as_mut_ptr().cast::<$handle>();
            let mut dst = [0_u8; 8];
            let base = dst.as_mut_ptr();
            let init = || unsafe { $init(writer, base, 8, b"".as_ptr(), 0, ptr::null_mut()) };
            assert_eq!(init(), StrfenceStatus::Ok);
            assert_eq!(
                unsafe { $write(writer, b"abc".as_ptr(), 3, &mut err) },
                StrfenceStatus::Ok
            );
            let mut res = $result::default();
            assert_eq!(unsafe { $finish(writer, &mut res) }, StrfenceStatus::Ok);

            // The caller owns `dst` again; no later call may write through the dead writer.
            unsafe { base.write_bytes(b'#', 8) };
            let mut second = $result::default();
            assert_eq!(
                unsafe { $write(writer, b"defgh".as_ptr(), 5, &mut err) },
                StrfenceStatus::StreamFinished,
                "{what}"
            );
            assert_eq!(
                unsafe { $finish(writer, &mut second) },
                StrfenceStatus::StreamFinished,
                "{what}"
            );
            assert_eq!(second, $result::default(), "{what}");
            $(
                let mut out = <$ty>::default();
                assert_eq!(
                    unsafe { $accessor(writer, &mut out) },
                    StrfenceStatus::StreamFinished,
                    stringify!($accessor)
                );
            )+
            assert_eq!(unsafe { base.cast::<[u8; 8]>().read() }, [b'#'; 8], "{what}");

            // The storage can host a new writer.
            assert_eq!(init(), StrfenceStatus::Ok);
            assert_eq!(
                unsafe { $write(writer, b"xy".as_ptr(), 2, &mut err) },
                StrfenceStatus::Ok
            );
            assert_eq!(unsafe { $finish(writer, &mut second) }, StrfenceStatus::Ok);
            assert_eq!(second.written_bytes, 2, "{what}");
            assert_eq!(&dst[..2], b"xy", "{what}");
        }};
    }
    for_each_writer!(check);
}

#[test]
fn clamper_constructors_reject_a_suffix_inside_the_prefix_buffer() {
    let mut err = StrfenceUtf8Error::default();
    let mut store = aligned_in_place_storage::<24>();
    let handle = store.as_mut_ptr().cast::<StrfenceStreamClamper>();
    // The bytes of a refused suffix do not matter: it is not read.
    let mut mem = *b"##\xff\xff\xff\xff\xff\xff..";
    let base = mem.as_mut_ptr();
    for (offset, len) in [(0, 1), (2, 1), (7, 2), (0, 10)] {
        assert_eq!(
            unsafe {
                strfence_stream_clamper_init_with_suffix(
                    handle,
                    base,
                    8,
                    base.add(offset),
                    len,
                    &mut err,
                )
            },
            StrfenceStatus::InvalidArgument,
            "offset {offset} len {len}"
        );
        assert_eq!(err, StrfenceUtf8Error::default());
    }
    // A suffix that ends where the buffer starts is disjoint from it.
    assert_eq!(
        unsafe {
            strfence_stream_clamper_init_with_suffix(handle, base.add(2), 8, base, 2, &mut err)
        },
        StrfenceStatus::Ok
    );
    unsafe { strfence_stream_clamper_deinit(handle) };
    // So is one that starts where the buffer ends.
    assert_eq!(
        unsafe {
            strfence_stream_clamper_init_with_suffix(handle, base, 8, base.add(8), 2, &mut err)
        },
        StrfenceStatus::Ok
    );
    assert_eq!(finish_clamper(handle, &[b"abcdefghij"]).1, b"abcdef..");
    unsafe { strfence_stream_clamper_deinit(handle) };
}

#[test]
fn a_callback_push_delivers_the_chunks_queued_in_pull_mode_first() {
    let chunker = unsafe { strfence_stream_chunker_new(4, ptr::null_mut(), ptr::null_mut()) };
    let mut collected: Vec<String> = Vec::new();
    let ctx = (&raw mut collected).cast::<core::ffi::c_void>();
    let pull: StrfenceChunkCallback = None;
    for (chunk, cb) in [(b"abcdefghij", pull), (b"klmnopqrst", Some(collect_chunk))] {
        assert_eq!(
            unsafe {
                strfence_stream_chunker_push(
                    chunker,
                    chunk.as_ptr(),
                    chunk.len(),
                    cb,
                    ctx,
                    ptr::null_mut(),
                )
            },
            StrfenceStatus::Ok
        );
    }
    assert_eq!(collected, ["abcd", "efgh", "ijkl", "mnop", "qrst"]);
    unsafe { strfence_stream_chunker_free(chunker) };
}

/// Markdown with a code block at the top level, in a list item and in a block quote, and a quoted
/// line that repeats its `>` when it is split.
const MARKDOWN: &str = "Run café:\n\n```sh\nmake\nmake test 🦀\n```\n\n- item\n\n  ~~~\n  a\n  b\n  \
                        ~~~\n\n> ```\n> c\n> d\n> ```\n\n> one two three four five six\n";

#[test]
fn markdown_previews_match_the_core_and_leave_room_for_a_suffix() {
    let input = MARKDOWN.as_bytes();
    let (src, len) = (input.as_ptr(), input.len());
    let mut err = StrfenceUtf8Error::default();
    let mut plan = StrfenceMarkdownClampResult::default();
    let mut res = StrfenceMarkdownClampResult::default();
    for budget in [0, 3, 12, 30, 44, len - 1, len, usize::MAX] {
        let dst_len = budget.min(len);
        // The plain functions reserve nothing.
        for suffix_bytes in [0, 4] {
            let mut dst = vec![0xAA_u8; dst_len];
            let out = dst.as_mut_ptr();
            let statuses = unsafe {
                if suffix_bytes == 0 {
                    [
                        strfence_markdown_clamp(src, len, budget, &mut plan, &mut err),
                        strfence_markdown_write_into(out, dst_len, src, len, &mut res, &mut err),
                    ]
                } else {
                    [
                        strfence_markdown_clamp_for_suffix(
                            src,
                            len,
                            budget,
                            suffix_bytes,
                            &mut plan,
                            &mut err,
                        ),
                        strfence_markdown_write_into_for_suffix(
                            out,
                            dst_len,
                            src,
                            len,
                            suffix_bytes,
                            &mut res,
                            &mut err,
                        ),
                    ]
                }
            };
            let what = format!("budget {budget}, suffix {suffix_bytes}");
            assert_eq!(statuses, [StrfenceStatus::Ok; 2], "{what}");
            let piece = clamp_str_markdown_for_suffix(MARKDOWN, budget, suffix_bytes);
            let expected = StrfenceMarkdownClampResult {
                retained_len: piece.body().len(),
                rendered_len: piece.rendered_len(),
                original_len: len,
                dropped_bytes: piece.dropped_bytes(),
                was_truncated: piece.was_truncated(),
                closes_fence: piece.closes_fence(),
            };
            assert_eq!([plan, res], [expected; 2], "{what}");
            let (written, rest) = dst.split_at(res.rendered_len);
            assert_eq!(written, piece.to_string().as_bytes(), "{what}");
            assert!(rest.iter().all(|&byte| byte == 0xAA), "{what}");
            if res.was_truncated && suffix_bytes <= budget {
                assert!(rest.len() >= suffix_bytes, "{what}");
            }
        }
    }

    // A block cut at a line is closed, and the caller appends the suffix.
    let code = b"```\none\nthree\n```";
    let mut dst = [0_u8; 15];
    let status = unsafe {
        strfence_markdown_write_into_for_suffix(
            dst.as_mut_ptr(),
            dst.len(),
            code.as_ptr(),
            code.len(),
            4,
            &mut res,
            &mut err,
        )
    };
    assert_eq!(status, StrfenceStatus::Ok);
    assert!(res.was_truncated && res.closes_fence);
    dst[res.rendered_len..].copy_from_slice(b"\n...");
    assert_eq!(&dst, b"```\none\n```\n...");

    // A malformed byte past the budget and an overlapping `dst` are refused, writing nothing.
    let mut mem = *b"one\ntwo\xff........";
    let base = mem.as_mut_ptr();
    let refused = unsafe {
        [
            strfence_markdown_write_into(base.add(6), 4, base, 7, &mut res, &mut err),
            strfence_markdown_clamp(base, 8, 4, &mut res, &mut err),
            strfence_markdown_write_into(base.add(8), 4, base, 8, &mut res, &mut err),
        ]
    };
    use StrfenceStatus::{InvalidArgument, InvalidUtf8};
    assert_eq!(refused, [InvalidArgument, InvalidUtf8, InvalidUtf8]);
    assert_eq!((err.valid_up_to, err.error_len), (7, 1));
    assert_eq!(&mem, b"one\ntwo\xff........");
}

/// Calls `strfence_markdown_chunker_next` and returns its status and outputs.
fn next_markdown_chunk(
    chunker: *mut StrfenceMarkdownChunker,
    dst: *mut u8,
    dst_len: usize,
) -> (StrfenceStatus, StrfenceMarkdownChunk, bool) {
    let (mut chunk, mut has_chunk) = (StrfenceMarkdownChunk::default(), false);
    let status = unsafe {
        strfence_markdown_chunker_next(chunker, dst, dst_len, &mut chunk, &mut has_chunk)
    };
    (status, chunk, has_chunk)
}

#[test]
fn markdown_chunker_matches_the_core_and_retries_after_a_short_dst() {
    let input = MARKDOWN.as_bytes();
    let mut store = aligned_in_place_storage::<MARKDOWN_CHUNKER_WORDS>();
    let chunker = store.as_mut_ptr().cast::<StrfenceMarkdownChunker>();
    let mut err = StrfenceChunkError::default();
    // Two limits below what a scalar and a code block need, two that split, and two that fit.
    for limit in [3, 12, 18, 41, input.len(), usize::MAX] {
        let status = unsafe {
            strfence_markdown_chunker_init(chunker, input.as_ptr(), input.len(), limit, &mut err)
        };
        let chunks = match chunk_utf8_markdown(input, limit) {
            Ok(chunks) => chunks,
            Err(MarkdownChunkError::LimitTooSmall {
                offset,
                required,
                limit,
            }) => {
                let detail = StrfenceChunkError {
                    utf8: StrfenceUtf8Error::default(),
                    offset,
                    required,
                    limit,
                };
                assert_eq!((status, err), (StrfenceStatus::LimitTooSmall, detail));
                continue;
            }
            Err(other) => panic!("limit {limit}: {other}"),
        };
        assert_eq!(status, StrfenceStatus::Ok, "limit {limit}");
        assert_eq!(err, StrfenceChunkError::default());
        let mut joined = Vec::new();
        let mut dst = vec![0xAA_u8; limit.min(input.len())];
        for chunk in chunks {
            let rendered = chunk.to_string();
            let detail = StrfenceMarkdownChunk {
                offset: joined.len(),
                body_len: chunk.body().len(),
                rendered_len: rendered.len(),
                reopens_fence: chunk.reopens_fence(),
                closes_fence: chunk.closes_fence(),
            };
            // One byte short: the chunk is described, but neither written nor skipped.
            dst.fill(0xAA);
            assert_eq!(
                next_markdown_chunk(chunker, dst.as_mut_ptr(), rendered.len() - 1),
                (StrfenceStatus::BufferTooSmall, detail, true)
            );
            assert!(dst.iter().all(|&byte| byte == 0xAA));
            assert_eq!(
                next_markdown_chunk(chunker, dst.as_mut_ptr(), dst.len()),
                (StrfenceStatus::Ok, detail, true)
            );
            let (text, rest) = dst.split_at(rendered.len());
            assert_eq!(text, rendered.as_bytes(), "limit {limit}");
            assert!(rest.iter().all(|&byte| byte == 0xAA));
            joined.extend_from_slice(&input[detail.offset..][..detail.body_len]);
        }
        assert_eq!(joined, input, "limit {limit}");
        // The end is reported however often it is asked for, whatever the length of `dst`.
        let end = StrfenceMarkdownChunk {
            offset: input.len(),
            ..StrfenceMarkdownChunk::default()
        };
        for len in [0, dst.len()] {
            assert_eq!(
                next_markdown_chunk(chunker, dst.as_mut_ptr(), len),
                (StrfenceStatus::Ok, end, false)
            );
        }
    }

    // Empty input has no chunks.
    assert_eq!(
        unsafe { strfence_markdown_chunker_init(chunker, b"".as_ptr(), 0, 1, &mut err) },
        StrfenceStatus::Ok
    );
    assert_eq!(
        next_markdown_chunk(chunker, [0].as_mut_ptr(), 1),
        (StrfenceStatus::Ok, StrfenceMarkdownChunk::default(), false)
    );
}

#[test]
fn markdown_chunker_refuses_a_dst_overlapping_its_borrowed_input() {
    // A legitimate call follows each round of refused ones, and every access goes through one raw
    // pointer. Miri then catches a check that runs only once `&mut [u8]` has been formed over the
    // borrowed input.
    let text = "one\n\ntwo\n\nthree\n";
    let mut store = aligned_in_place_storage::<MARKDOWN_CHUNKER_WORDS>();
    let chunker = store.as_mut_ptr().cast::<StrfenceMarkdownChunker>();
    let mut mem = [b'.'; 24];
    mem[..16].copy_from_slice(text.as_bytes());
    let base = mem.as_mut_ptr();
    let dst = unsafe { base.add(16) };
    let init = || unsafe { strfence_markdown_chunker_init(chunker, base, 16, 8, ptr::null_mut()) };
    assert_eq!(init(), StrfenceStatus::Ok);
    for chunk in chunk_str_markdown(text, 8).unwrap() {
        for (offset, len) in [(0, 1), (2, 10), (15, 9), (0, 24)] {
            assert_eq!(
                next_markdown_chunk(chunker, unsafe { base.add(offset) }, len),
                (
                    StrfenceStatus::InvalidArgument,
                    StrfenceMarkdownChunk::default(),
                    false
                ),
                "offset {offset} len {len}"
            );
        }
        // An empty `dst` overlaps nothing, wherever it points.
        let (status, ..) = next_markdown_chunk(chunker, base, 0);
        assert_eq!(status, StrfenceStatus::BufferTooSmall);
        // The adjacent bytes are disjoint from the input.
        let (status, out, has_chunk) = next_markdown_chunk(chunker, dst, 8);
        assert_eq!((status, has_chunk), (StrfenceStatus::Ok, true));
        let written = unsafe { core::slice::from_raw_parts(dst, out.rendered_len) };
        assert_eq!(written, chunk.to_string().as_bytes());
    }
    assert!(!next_markdown_chunk(chunker, dst, 8).2);
    // The last call ends the borrow, and the storage can be reused without a release.
    unsafe { base.write(b'O') };
    assert_eq!(init(), StrfenceStatus::Ok);
    assert!(next_markdown_chunk(chunker, dst, 8).2);
    assert_eq!(unsafe { dst.read() }, b'O');
}

#[test]
fn markdown_chunker_refuses_every_call_after_a_failed_init() {
    use StrfenceStatus::{
        InvalidArgument, InvalidUtf8, LengthOverflow, LimitTooSmall, NullPointer, Ok, ZeroLimit,
    };
    let mut store = aligned_in_place_storage::<MARKDOWN_CHUNKER_WORDS>();
    let chunker = store.as_mut_ptr().cast::<StrfenceMarkdownChunker>();
    let init = |input, len, limit| unsafe {
        strfence_markdown_chunker_init(chunker, input, len, limit, ptr::null_mut())
    };
    let mut dst = [0_u8; 8];
    for (input, len, limit, status) in [
        (b"two\xff".as_ptr(), 4, 8, InvalidUtf8),
        (b"two".as_ptr(), 3, 0, ZeroLimit),
        ("🦀".as_ptr(), 4, 3, LimitTooSmall),
        (ptr::null(), 0, 8, NullPointer),
        (b"two".as_ptr(), usize::MAX, 8, LengthOverflow),
    ] {
        // Without a refusal, `next` would go on with the earlier document.
        assert_eq!(init(b"one".as_ptr(), 3, 8), Ok);
        assert_eq!(init(input, len, limit), status);
        assert_eq!(
            next_markdown_chunk(chunker, dst.as_mut_ptr(), 8),
            (InvalidArgument, StrfenceMarkdownChunk::default(), false),
            "after {status:?}"
        );
    }
}

#[test]
fn optional_out_parameters_may_be_null() {
    use StrfenceStatus::{CharacterTooWide, InvalidUtf8, LimitTooSmall, Ok};
    let none = ptr::null_mut();
    let (bad, crab) = (b"ab\xff".as_ptr(), "🦀".as_ptr());
    let mut res = StrfenceClampResult::default();
    let mut cursor = core::mem::MaybeUninit::<StrfenceChunkCursor>::uninit();
    let cursor = cursor.as_mut_ptr();
    let mut markdown = core::mem::MaybeUninit::<StrfenceMarkdownChunker>::uninit();
    let markdown = markdown.as_mut_ptr();
    unsafe {
        // Every failure here has a detail to report and no place to put it.
        let validator = strfence_utf8_validator_new();
        let failed = [
            strfence_truncate_utf8(bad, 3, 9, &mut res, none),
            strfence_chunk_utf8_init(cursor, bad, 3, 3, none.cast()),
            strfence_markdown_chunker_init(markdown, bad, 3, 3, none.cast()),
            strfence_utf8_validator_push(validator, bad, 3, none.cast()),
        ];
        assert_eq!(failed, [InvalidUtf8; 4]);
        strfence_utf8_validator_free(validator);
        assert_eq!(
            strfence_chunk_utf8_init(cursor, crab, 4, 3, none.cast()),
            CharacterTooWide
        );
        assert_eq!(
            strfence_markdown_chunker_init(markdown, crab, 4, 3, none.cast()),
            LimitTooSmall
        );
        assert!(strfence_stream_chunker_new(3, none.cast(), none.cast()).is_null());

        let validator = strfence_utf8_validator_new();
        assert_eq!(
            strfence_utf8_validator_finish(validator, none.cast(), none.cast()),
            Ok
        );
        strfence_utf8_validator_free(validator);
        strfence_stream_chunker_deinit(none.cast());
    }
}

#[test]
fn null_and_misaligned_pointers_are_refused_by_every_family() {
    use StrfenceStatus::{InvalidArgument, NullPointer, Ok};
    let none = ptr::null_mut::<core::ffi::c_void>();
    let input = b"abc".as_ptr();
    let mut dst = [0_u8; 8];
    let dst = dst.as_mut_ptr();
    let mut slot = aligned_in_place_storage::<MARKDOWN_CHUNKER_WORDS>();
    let slot = slot.as_mut_ptr();
    let mut markdown = aligned_in_place_storage::<MARKDOWN_CHUNKER_WORDS>();
    let markdown = markdown.as_mut_ptr().cast::<StrfenceMarkdownChunker>();

    let mut backing = aligned_in_place_storage::<MARKDOWN_CHUNKER_WORDS>();
    let bad_err = misaligned_ptr::<StrfenceUtf8Error>(&mut backing);
    let bad_cursor_err = misaligned_ptr::<StrfenceChunkError>(&mut backing);
    let bad_stream_err = misaligned_ptr::<StrfenceStreamUtf8Error>(&mut backing);
    let bad_chunk_err = misaligned_ptr::<StrfenceStreamChunkError>(&mut backing);
    let bad_status = misaligned_ptr::<StrfenceStatus>(&mut backing);
    let bad_total = misaligned_ptr::<u64>(&mut backing);
    let bad_cursor = misaligned_ptr::<StrfenceChunkCursor>(&mut backing);
    let bad_clamper = misaligned_ptr::<StrfenceStreamClamper>(&mut backing);
    let bad_markdown = misaligned_ptr::<StrfenceMarkdownChunker>(&mut backing);
    let bad_chunk = misaligned_ptr::<StrfenceMarkdownChunk>(&mut backing);

    let (mut len, mut has, mut status) = (0, false, Ok);
    let mut res = StrfenceClampResult::default();
    let mut json = StrfenceEscapedClampResult::default();
    let mut written = StrfenceEscapedWriteResult::default();
    let mut summary = StrfenceStreamClampResult::default();
    let mut chunk = StrfenceMarkdownChunk::default();
    let mut cursor = core::mem::MaybeUninit::<StrfenceChunkCursor>::uninit();
    let mut span = core::mem::MaybeUninit::<StrfenceChunkSpan>::uninit();
    let (cursor, span) = (cursor.as_mut_ptr(), span.as_mut_ptr());
    unsafe {
        let validator = strfence_utf8_validator_new();
        let clamper = strfence_stream_clamper_new(4);
        let chunker = strfence_stream_chunker_new(4, none.cast(), none.cast());
        let live = strfence_markdown_chunker_init(markdown, input, 3, 8, none.cast());
        assert_eq!(live, Ok);
        let misaligned = [
            strfence_truncate_utf8(input, 3, 9, &mut res, bad_err),
            strfence_floor_char_boundary(input, 3, 1, &mut len, bad_err),
            strfence_json_clamp(input, 3, 9, &mut json, bad_err),
            strfence_json_write_into(dst, 8, input, 3, &mut written, bad_err),
            strfence_chunk_utf8_init(cursor, input, 3, 4, bad_cursor_err),
            strfence_chunk_cursor_next(bad_cursor, span, &mut has),
            strfence_utf8_validator_push(validator, input, 3, bad_stream_err),
            strfence_utf8_validator_finish(validator, none.cast(), bad_stream_err),
            strfence_utf8_validator_finish(validator, bad_total, none.cast()),
            strfence_stream_clamper_max_bytes(bad_clamper, &mut len),
            strfence_stream_clamper_push(clamper, input, 3, bad_stream_err),
            strfence_stream_clamper_finish(clamper, &mut summary, bad_stream_err),
            strfence_stream_clamper_init_with_suffix(slot.cast(), dst, 8, input, 0, bad_err),
            strfence_stream_clamper_init_alloc_with_suffix(slot.cast(), 8, input, 0, bad_err),
            strfence_stream_chunker_push(chunker, input, 3, None, none, bad_chunk_err),
            strfence_stream_chunker_flush(chunker, None, none, bad_chunk_err),
            strfence_stream_chunker_finish(chunker, None, none, bad_chunk_err),
            strfence_stream_chunker_init(slot.cast(), dst, 8, bad_chunk_err),
            strfence_stream_chunker_init_alloc(slot.cast(), 8, none.cast(), bad_chunk_err),
            strfence_stream_chunker_init_alloc(slot.cast(), 8, &mut status, bad_chunk_err),
            strfence_stream_chunker_init_alloc(slot.cast(), 8, bad_status, none.cast()),
            strfence_markdown_chunker_init(bad_markdown, input, 3, 8, none.cast()),
            strfence_markdown_chunker_init(markdown, input, 3, 8, bad_cursor_err),
            strfence_markdown_chunker_next(bad_markdown, dst, 8, &mut chunk, &mut has),
            strfence_markdown_chunker_next(markdown, dst, 8, bad_chunk, &mut has),
        ];
        assert_eq!(misaligned, [InvalidArgument; 25]);
        assert_eq!(status, InvalidArgument, "`out_status` repeats the result");
        let null = [
            strfence_json_write_into(none.cast(), 0, input, 3, &mut written, none.cast()),
            strfence_chunk_cursor_next(none.cast(), span, &mut has),
            strfence_stream_clamper_copy(clamper, none.cast(), 0, &mut len),
            strfence_stream_clamper_finish(clamper, none.cast(), none.cast()),
            strfence_stream_chunker_init(slot.cast(), none.cast(), 8, none.cast()),
            strfence_stream_chunker_init_alloc(none.cast(), 8, none.cast(), none.cast()),
            strfence_cstr_writer_init(none.cast(), dst, 8, false),
            strfence_markdown_chunker_init(none.cast(), input, 3, 8, none.cast()),
            strfence_markdown_chunker_init(slot.cast(), none.cast(), 0, 8, none.cast()),
            strfence_markdown_chunker_next(none.cast(), dst, 8, &mut chunk, &mut has),
            strfence_markdown_chunker_next(markdown, none.cast(), 0, &mut chunk, &mut has),
            strfence_markdown_chunker_next(markdown, dst, 8, none.cast(), &mut has),
            strfence_markdown_chunker_next(markdown, dst, 8, &mut chunk, none.cast()),
        ];
        assert_eq!(null, [NullPointer; 13]);
        assert_eq!((has, chunk), (false, StrfenceMarkdownChunk::default()));
        // No refused `finish` consumed its handle, and no refused `next` skipped the chunk.
        let finished = [
            strfence_utf8_validator_finish(validator, none.cast(), none.cast()),
            strfence_stream_clamper_finish(clamper, &mut summary, none.cast()),
            strfence_markdown_chunker_next(markdown, dst, 8, &mut chunk, &mut has),
        ];
        assert_eq!(finished, [Ok; 3]);
        assert_eq!((has, chunk.body_len), (true, 3));
        // A NULL `dst` is refused after the last chunk too.
        let end = strfence_markdown_chunker_next(markdown, none.cast(), 0, &mut chunk, &mut has);
        assert_eq!(end, NullPointer);
        strfence_utf8_validator_free(validator);
        strfence_stream_clamper_free(clamper);
        strfence_stream_chunker_free(chunker);
    }
    assert!(
        backing.iter().all(|&word| word == 0),
        "a misaligned pointer is never written"
    );
}

#[test]
fn writers_refuse_null_and_misaligned_pointers() {
    use StrfenceStatus::{InvalidArgument, NullPointer, Ok};
    macro_rules! check {
        ($handle:ident, $init:ident, $write:ident, $finish:ident, $result:ident, $accessors:tt) => {{
            let what = stringify!($handle);
            let none = ptr::null_mut::<core::ffi::c_void>();
            let mut backing = aligned_in_place_storage::<16>();
            let bad_writer = misaligned_ptr::<$handle>(&mut backing);
            let bad_err = misaligned_ptr::<StrfenceUtf8Error>(&mut backing);
            let bad_res = misaligned_ptr::<$result>(&mut backing);
            let mut store = aligned_in_place_storage::<12>();
            let writer = store.as_mut_ptr().cast::<$handle>();
            let (mut dst, input) = ([0_u8; 8], b"abc".as_ptr());
            let dst = dst.as_mut_ptr();
            let mut res = $result::default();
            unsafe {
                assert_eq!($init(writer, dst, 8, input, 0, none.cast()), Ok, "{what}");
                let misaligned = [
                    $init(bad_writer, dst, 8, input, 0, none.cast()),
                    $init(writer, dst, 8, input, 0, bad_err),
                    $write(bad_writer, input, 3, none.cast()),
                    $write(writer, input, 3, bad_err),
                    $finish(bad_writer, &mut res),
                    $finish(writer, bad_res),
                ];
                assert_eq!(misaligned, [InvalidArgument; 6], "{what}");
                let null = [
                    $init(none.cast(), dst, 8, input, 0, none.cast()),
                    $init(writer, none.cast(), 0, input, 0, none.cast()),
                    $write(none.cast(), input, 3, none.cast()),
                    $finish(none.cast(), &mut res),
                    $finish(writer, none.cast()),
                ];
                assert_eq!(null, [NullPointer; 5], "{what}");
                // No refused `finish` consumed the writer.
                assert_eq!($finish(writer, &mut res), Ok, "{what}");
            }
            assert_eq!(backing, [0; 16], "{what}");
        }};
    }
    for_each_writer!(check);
}

#[test]
fn lengths_above_ptrdiff_max_and_wrapping_ranges_are_length_overflow() {
    let none = ptr::null_mut::<core::ffi::c_void>();
    let input = b"..".as_ptr();
    let mut buf = [0_u8; 8];
    let mut slot = aligned_in_place_storage::<MARKDOWN_CHUNKER_WORDS>();
    let slot = slot.as_mut_ptr();
    let mut res = StrfenceClampResult::default();
    let mut json = StrfenceEscapedWriteResult::default();
    let mut written = 0;
    let (mut chunk, mut has) = (StrfenceMarkdownChunk::default(), false);
    // An empty text needs no byte of `dst`, yet its length is checked all the same.
    let clamper = strfence_stream_clamper_new(4);
    finish_clamper(clamper, &[]);
    // The first range is only too long and the second one only wraps. Neither is dereferenced.
    let high = ptr::without_provenance_mut::<u8>(usize::MAX - 3);
    for (at, len) in [(buf.as_mut_ptr(), isize::MAX as usize + 1), (high, 8)] {
        let statuses = unsafe {
            [
                strfence_truncate_utf8(at, len, 4, &mut res, none.cast()),
                strfence_json_write_into(at, len, input, 2, &mut json, none.cast()),
                strfence_stream_clamper_copy(clamper, at, len, &mut written),
                strfence_stream_clamper_init_with_suffix(
                    slot.cast(),
                    at,
                    len,
                    input,
                    2,
                    none.cast(),
                ),
                strfence_stream_chunker_init(slot.cast(), at, len, none.cast()),
                strfence_json_writer_init_with_suffix(slot.cast(), at, len, input, 2, none.cast()),
                until_nul_writer_init_with_suffix(slot.cast(), at, len, input, 2, none.cast()),
                strfence_bounded_writer_init(slot.cast(), at, len, input, 2, none.cast()),
                // This failed init still leaves a handle for `next` to refuse.
                strfence_markdown_chunker_init(slot.cast(), at, len, 8, none.cast()),
                strfence_markdown_chunker_next(slot.cast(), at, len, &mut chunk, &mut has),
            ]
        };
        assert_eq!(statuses, [StrfenceStatus::LengthOverflow; 10], "len {len}");
    }
    unsafe { strfence_stream_clamper_free(clamper) };
}

#[test]
fn rust_storage_constants_match_the_header() {
    let header = include_str!("../include/strfence.h");
    for (name, value) in [
        ("UTF8_VALIDATOR_SIZE", UTF8_VALIDATOR_STORAGE_SIZE),
        ("UTF8_VALIDATOR_ALIGN", UTF8_VALIDATOR_STORAGE_ALIGN),
        ("STREAM_CLAMPER_SIZE", STREAM_CLAMPER_STORAGE_SIZE),
        ("STREAM_CLAMPER_ALIGN", STREAM_CLAMPER_STORAGE_ALIGN),
        ("STREAM_CHUNKER_SIZE", STREAM_CHUNKER_STORAGE_SIZE),
        ("STREAM_CHUNKER_ALIGN", STREAM_CHUNKER_STORAGE_ALIGN),
        ("WRITER_SIZE", WRITER_STORAGE_SIZE),
        ("WRITER_ALIGN", WRITER_STORAGE_ALIGN),
        ("MARKDOWN_CHUNKER_SIZE", MARKDOWN_CHUNKER_STORAGE_SIZE),
        ("MARKDOWN_CHUNKER_ALIGN", MARKDOWN_CHUNKER_STORAGE_ALIGN),
    ] {
        let literal = define_value(header, &format!("STRFENCE_{name}_LITERAL"));
        assert_eq!(literal.parse(), Ok(value), "{name}");
    }
}

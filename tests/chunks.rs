use strfence::{
    ChunkError, chunk_str, chunk_utf8, clamp_str, clamp_utf8, truncate_str, truncate_utf8,
};

#[test]
fn debug_hides_borrowed_prefixes_and_unconsumed_text() {
    let input = "test_mark";
    let mut chunks = chunk_str(input, 4).unwrap();
    let prefix = truncate_str(input, 4);
    assert_eq!(prefix.to_string(), "test");
    assert_eq!(chunks.next(), Some("test"));
    for output in [
        format!("{prefix:?}"),
        format!("{prefix:#?}"),
        format!("{chunks:?}"),
        format!("{chunks:#?}"),
    ] {
        assert!(!output.contains("test"));
        assert!(!output.contains("mark"));
    }
    assert!(chunks.eq(["_mar", "k"]));
}

#[test]
fn truncate_keeps_one_prefix_and_chunk_preserves_every_byte() {
    let input = "café!";
    let preview = truncate_str(input, 4);
    assert_eq!((preview.text(), preview.dropped_bytes()), ("caf", 3));
    assert!(chunk_str(input, 4).unwrap().eq(["caf", "é!"]));
    assert_eq!(truncate_str(input, 0).text(), "");
    assert_eq!(
        truncate_utf8(input.as_bytes(), 0).unwrap().dropped_bytes(),
        input.len()
    );
    assert!(chunk_str("", 1).unwrap().next().is_none());
    assert!(chunk_utf8(b"", 1).unwrap().next().is_none());
    assert_eq!(chunk_str("", 0).unwrap_err(), ChunkError::ZeroLimit);
    for bytes in [&b""[..], b"x", b"\xff"] {
        assert_eq!(chunk_utf8(bytes, 0).unwrap_err(), ChunkError::ZeroLimit);
    }
    assert!(
        ChunkError::ZeroLimit
            .to_string()
            .contains("at least one byte")
    );
}

#[test]
fn all_input_must_fit_before_iteration() {
    for (input, limit, offset, required) in [
        ("Go🦀!", 3, 2, 4),
        ("aé€🦀", 2, 3, 3),
        ("abé", 1, 2, 2),
        ("🦀", 1, 0, 4),
    ] {
        let error = ChunkError::CharacterTooWide {
            offset,
            required,
            limit,
        };
        assert_eq!(chunk_str(input, limit).unwrap_err(), error);
        assert_eq!(chunk_utf8(input.as_bytes(), limit).unwrap_err(), error);
        assert!(error.to_string().contains(&format!("offset {offset}")));
    }
}

#[test]
fn invalid_bytes_anywhere_prevent_output() {
    for input in [
        &b"\xff"[..],
        b"abcdef\xffmore",
        b"valid\xe2\x82",
        b"\xc3\xa9\xf0\x80",
        b"valid\xed\xa0\x80",
        b"abcd\xc0\xaf",
        b"ok\xf4\x90\x80\x80",
    ] {
        let err = core::str::from_utf8(input).unwrap_err();
        for limit in [1, 2, 3, 4, 9, usize::MAX] {
            assert_eq!(
                chunk_utf8(input, limit).unwrap_err(),
                ChunkError::InvalidUtf8(err)
            );
            assert_eq!(truncate_utf8(input, limit), Err(err));
            assert_eq!(clamp_utf8(input, limit), Err(err));
        }
    }
}

fn check_chunks(input: &str, limit: usize) {
    let mut pieces = chunk_str(input, limit).unwrap();
    let mut bytes = chunk_utf8(input.as_bytes(), limit).unwrap();
    let mut rest = input;
    for piece in pieces.by_ref() {
        assert_eq!(Some(piece), bytes.next());
        assert_eq!(piece.as_ptr(), rest.as_ptr());
        assert!(!piece.is_empty() && piece.len() <= limit);
        rest = rest.strip_prefix(piece).unwrap();
        if let Some(ch) = rest.chars().next() {
            assert!(piece.len() + ch.len_utf8() > limit, "non-maximal chunk");
        }
    }
    assert_eq!(rest, "");
    assert_eq!(pieces.next(), None);
    assert_eq!(bytes.next(), None);
}

#[test]
fn every_scalar_width_and_boundary_borrows_maximal_slices() {
    for a in ["", "a", "\0", "é", "中", "🦀"] {
        for b in ["\r\n", "a", "é", "€", "🦀", "e\u{301}", "👨‍👩‍👧"] {
            let text = format!("{a}{b}{a} ");
            for limit in (1..=text.len() + 1).chain([usize::MAX]) {
                let preview = truncate_str(&text, limit);
                assert_eq!(preview, clamp_str(&text, limit));
                assert_eq!(preview.text().as_ptr(), text.as_ptr());
                assert_eq!(truncate_utf8(text.as_bytes(), limit), Ok(preview));
                assert_eq!(clamp_utf8(text.as_bytes(), limit), Ok(preview));
                if let Some((offset, ch)) =
                    text.char_indices().find(|(_, ch)| ch.len_utf8() > limit)
                {
                    assert_eq!(
                        chunk_str(&text, limit).unwrap_err(),
                        ChunkError::CharacterTooWide {
                            offset,
                            required: ch.len_utf8(),
                            limit
                        }
                    );
                } else {
                    check_chunks(&text, limit);
                }
            }
        }
    }
}

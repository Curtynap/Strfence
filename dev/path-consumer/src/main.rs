#![forbid(unsafe_code)]

use std::str::Utf8Error;

use strfence::{ClampResult, clamp_utf8};

const LABEL_MAX_BYTES: usize = 8;

fn emit_label(input: &[u8], emit: impl FnOnce(&str)) -> Result<ClampResult<'_>, Utf8Error> {
    let label = clamp_utf8(input, LABEL_MAX_BYTES)?;
    emit(label.text());
    Ok(label)
}

fn main() -> Result<(), Utf8Error> {
    emit_label("product🦀".as_bytes(), |label| println!("{label}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::emit_label;

    #[test]
    fn emits_short_exact_fit_and_scalar_aligned_labels() {
        let cases = [
            ("", "", 0, false),
            ("pen", "pen", 3, false),
            ("café123", "café123", 8, false),
            ("1234567é", "1234567", 9, true),
            ("123456€", "123456", 9, true),
            ("product🦀", "product", 11, true),
            (
                "e\u{0301}\0\x1b\u{202e}",
                "e\u{0301}\0\x1b\u{202e}",
                8,
                false,
            ),
        ];

        for (input, retained, original_len, was_truncated) in cases {
            let bytes = input.as_bytes();
            let mut emitted = false;
            let label = emit_label(bytes, |text| {
                assert_eq!(text.as_bytes(), retained.as_bytes());
                assert_eq!(text.as_ptr(), bytes.as_ptr());
                emitted = true;
            })
            .unwrap();

            assert!(emitted);
            assert_eq!(label.text().as_bytes(), retained.as_bytes());
            assert_eq!(label.text().as_ptr(), bytes.as_ptr());
            assert_eq!(label.original_len(), original_len);
            assert_eq!(label.was_truncated(), was_truncated);
        }
    }

    #[test]
    fn emits_no_label_for_malformed_or_truncated_utf8() {
        let cases: &[(&[u8], usize, Option<usize>)] = &[
            (b"abcdefghx\xff", 9, Some(1)),
            (b"ab\xffcd", 2, Some(1)),
            (b"1234567\xc3", 7, None),
            (b"\xed\xa0\x80", 0, Some(1)),
        ];

        for &(input, valid_up_to, error_len) in cases {
            let error = emit_label(input, |_| panic!("emitted an invalid label")).unwrap_err();
            assert_eq!(error.valid_up_to(), valid_up_to, "input {input:?}");
            assert_eq!(error.error_len(), error_len, "input {input:?}");
        }
    }
}

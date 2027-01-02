//! Python extension bindings for `strfence`.
//!
//! CPython only: the ASCII fast path reads CPython's PEP 393 string representation
//! and the byte inputs rely on the buffer protocol, neither of which `PyO3` exposes
//! on PyPy. `build.rs` refuses a PyPy build before this crate compiles.

mod error;
mod input;
mod io;
mod results;
mod scratch;
mod stream;
mod writers;

use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyString, PyTuple};
use pyo3::wrap_pyfunction;
use pyo3::wrap_pymodule;

use error::ReadError;
use input::{extract_suffix, run_clamp, run_inspect, run_write_into};
use results::{
    CStrWriteResult, ClampResult, CsvClampResult, CsvWriteResult, EscapedClampResult,
    EscapedWriteResult, MarkdownClampResult, NulSanitizedClampResult, NulSanitizedWriteResult,
    RetainedText, UntilNulPlan, UrlClampResult, UrlWriteResult, Utf16ClampResult, render,
};
use stream::{BytesChunkIterator, ChunkCore, ChunkIterator, ChunkOutput, MarkdownChunkIterator};
use strfence::hygiene::{BIDI_CONTROLS, LINE_SEPARATOR_CONTROLS};
use strfence::markdown::MarkdownPiece;

fn build_clamp_result(
    retained: RetainedText,
    end: usize,
    original_len: usize,
    (): (),
) -> ClampResult {
    ClampResult {
        retained,
        end,
        original_len,
        suffix_applied: false,
    }
}

fn build_escaped_clamp_result(
    retained: RetainedText,
    end: usize,
    original_len: usize,
    escaped_len: usize,
) -> EscapedClampResult {
    EscapedClampResult {
        retained,
        end,
        escaped_len,
        original_len,
    }
}

fn build_csv_clamp_result(
    retained: RetainedText,
    end: usize,
    original_len: usize,
    (encoded_len, needs_quoting): (usize, bool),
) -> CsvClampResult {
    CsvClampResult {
        retained,
        end,
        encoded_len,
        needs_quoting,
        original_len,
    }
}

fn build_url_clamp_result(
    retained: RetainedText,
    end: usize,
    original_len: usize,
    encoded_len: usize,
) -> UrlClampResult {
    UrlClampResult {
        retained,
        end,
        encoded_len,
        original_len,
    }
}

fn build_utf16_clamp_result(
    retained: RetainedText,
    end: usize,
    original_len: usize,
    utf16_len: usize,
) -> Utf16ClampResult {
    Utf16ClampResult {
        retained,
        end,
        utf16_len,
        original_len,
    }
}

fn build_nul_sanitized_clamp_result(
    retained: RetainedText,
    end: usize,
    original_len: usize,
    (sanitized_len, had_nul): (usize, bool),
) -> NulSanitizedClampResult {
    NulSanitizedClampResult {
        retained,
        end,
        sanitized_len,
        had_nul,
        original_len,
    }
}

fn build_until_nul_plan(
    retained: RetainedText,
    end: usize,
    original_len: usize,
    stopped_at_nul: bool,
) -> UntilNulPlan {
    UntilNulPlan {
        retained,
        end,
        original_len,
        stopped_at_nul,
    }
}

/// The lengths of `piece`, and its rendered text if that differs from the body.
fn markdown_parts(piece: &MarkdownPiece<'_>) -> (usize, usize, Result<Option<String>, ReadError>) {
    let closed = piece
        .closes_fence()
        .then(|| render(piece, piece.rendered_len()));
    (piece.body().len(), piece.original_len(), closed.transpose())
}

fn build_markdown_clamp_result(
    retained: RetainedText,
    end: usize,
    original_len: usize,
    closed: Result<Option<String>, ReadError>,
) -> Result<MarkdownClampResult, ReadError> {
    let closed = closed?;
    Ok(MarkdownClampResult {
        retained,
        end,
        rendered_len: closed.as_ref().map_or(end, String::len),
        closed: closed.map(RetainedText::from_owned_string),
        original_len,
    })
}

#[pyfunction]
fn truncate(py: Python<'_>, data: &Bound<'_, PyAny>, max_bytes: usize) -> PyResult<ClampResult> {
    run_clamp(
        py,
        data,
        max_bytes,
        |s, _is_ascii| {
            let res = strfence::truncate_str(s, max_bytes);
            (res.text().len(), res.original_len(), ())
        },
        |bytes| {
            let res = strfence::truncate_utf8(bytes, max_bytes)?;
            Ok((res.text().len(), res.original_len(), ()))
        },
        build_clamp_result,
    )
}

#[pyfunction]
fn truncate_for_suffix(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    max_bytes: usize,
    suffix_bytes: usize,
) -> PyResult<ClampResult> {
    run_clamp(
        py,
        data,
        max_bytes,
        |s, _is_ascii| {
            let res = strfence::clamp_str_for_suffix(s, max_bytes, suffix_bytes);
            (res.text().len(), res.original_len(), ())
        },
        |bytes| {
            let res = strfence::clamp_utf8_for_suffix(bytes, max_bytes, suffix_bytes)?;
            Ok((res.text().len(), res.original_len(), ()))
        },
        build_clamp_result,
    )
}

/// Returns a lossless chunk iterator over `data` whose chunks each fit within `max_bytes`
/// (`str` chunks by default, `bytes` chunks with `output="bytes"`).
#[pyfunction]
#[pyo3(signature = (data, max_bytes, *, output = "str"))]
fn chunk(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    max_bytes: usize,
    output: &str,
) -> PyResult<Py<PyAny>> {
    let core = ChunkCore::from_input(py, data, max_bytes)?;
    match ChunkOutput::parse(output)? {
        ChunkOutput::Text => Ok(Py::new(py, ChunkIterator { core })?.into_any()),
        ChunkOutput::Bytes => Ok(Py::new(py, BytesChunkIterator { core })?.into_any()),
    }
}

/// Returns the largest byte offset `<= index` on a Unicode scalar boundary of `data`, at most the
/// UTF-8 length of `data`. Byte buffers are validated as strict UTF-8 in full before the boundary
/// is computed.
#[pyfunction]
fn floor_char_boundary(py: Python<'_>, data: &Bound<'_, PyAny>, index: usize) -> PyResult<usize> {
    run_inspect(
        py,
        data,
        |s, _is_ascii| strfence::floor_char_boundary(s, index),
        |bytes| {
            let s = core::str::from_utf8(bytes)?;
            Ok(strfence::floor_char_boundary(s, index))
        },
    )
}

/// Borrows the longest prefix of `data` containing at most `max_chars` Unicode scalar values.
#[pyfunction]
fn truncate_chars(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    max_chars: usize,
) -> PyResult<ClampResult> {
    run_clamp(
        py,
        data,
        max_chars.saturating_mul(4),
        |s, _is_ascii| {
            let res = strfence::clamp_str_chars(s, max_chars);
            (res.text().len(), res.original_len(), ())
        },
        |bytes| {
            let res = strfence::clamp_utf8_chars(bytes, max_chars)?;
            Ok((res.text().len(), res.original_len(), ()))
        },
        build_clamp_result,
    )
}

/// Borrows a prefix of at most `max_chars` scalars, reserving `suffix_chars` only when the
/// input has more than `max_chars` scalars.
#[pyfunction]
fn truncate_chars_for_suffix(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    max_chars: usize,
    suffix_chars: usize,
) -> PyResult<ClampResult> {
    run_clamp(
        py,
        data,
        max_chars.saturating_mul(4),
        |s, _is_ascii| {
            let res = strfence::clamp_str_chars_for_suffix(s, max_chars, suffix_chars);
            (res.text().len(), res.original_len(), ())
        },
        |bytes| {
            let res = strfence::clamp_utf8_chars_for_suffix(bytes, max_chars, suffix_chars)?;
            Ok((res.text().len(), res.original_len(), ()))
        },
        build_clamp_result,
    )
}

#[pymodule]
mod preview {
    use super::*;

    #[pyfunction]
    fn clamp_lines(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
    ) -> PyResult<ClampResult> {
        run_clamp(
            py,
            data,
            max_bytes,
            |s, _is_ascii| {
                let res = strfence::preview::clamp_str_lines(s, max_bytes);
                (res.text().len(), res.original_len(), ())
            },
            |bytes| {
                let res = strfence::preview::clamp_utf8_lines(bytes, max_bytes)?;
                Ok((res.text().len(), res.original_len(), ()))
            },
            build_clamp_result,
        )
    }

    #[pyfunction]
    fn clamp_lines_for_suffix(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
        suffix_bytes: usize,
    ) -> PyResult<ClampResult> {
        run_clamp(
            py,
            data,
            max_bytes,
            |s, _is_ascii| {
                let res = strfence::preview::clamp_str_lines_for_suffix(s, max_bytes, suffix_bytes);
                (res.text().len(), res.original_len(), ())
            },
            |bytes| {
                let res =
                    strfence::preview::clamp_utf8_lines_for_suffix(bytes, max_bytes, suffix_bytes)?;
                Ok((res.text().len(), res.original_len(), ()))
            },
            build_clamp_result,
        )
    }

    #[pyfunction]
    fn clamp_max_lines(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_lines: usize,
        max_bytes: usize,
    ) -> PyResult<ClampResult> {
        run_clamp(
            py,
            data,
            max_bytes,
            |s, _is_ascii| {
                let res = strfence::preview::clamp_str_max_lines(s, max_lines, max_bytes);
                (res.text().len(), res.original_len(), ())
            },
            |bytes| {
                let res = strfence::preview::clamp_utf8_max_lines(bytes, max_lines, max_bytes)?;
                Ok((res.text().len(), res.original_len(), ()))
            },
            build_clamp_result,
        )
    }

    /// Clamps to `max_lines` lines and `max_bytes` bytes, reserving `suffix_bytes` of the byte
    /// budget only when either cap truncates. The suffix does not count against `max_lines`.
    #[pyfunction]
    fn clamp_max_lines_for_suffix(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_lines: usize,
        max_bytes: usize,
        suffix_bytes: usize,
    ) -> PyResult<ClampResult> {
        run_clamp(
            py,
            data,
            max_bytes,
            |s, _is_ascii| {
                let res = strfence::preview::clamp_str_max_lines_for_suffix(
                    s,
                    max_lines,
                    max_bytes,
                    suffix_bytes,
                );
                (res.text().len(), res.original_len(), ())
            },
            |bytes| {
                let res = strfence::preview::clamp_utf8_max_lines_for_suffix(
                    bytes,
                    max_lines,
                    max_bytes,
                    suffix_bytes,
                )?;
                Ok((res.text().len(), res.original_len(), ()))
            },
            build_clamp_result,
        )
    }

    #[pyfunction]
    fn clamp_words(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
    ) -> PyResult<ClampResult> {
        run_clamp(
            py,
            data,
            max_bytes,
            |s, _is_ascii| {
                let res = strfence::preview::clamp_str_words(s, max_bytes);
                (res.text().len(), res.original_len(), ())
            },
            |bytes| {
                let res = strfence::preview::clamp_utf8_words(bytes, max_bytes)?;
                Ok((res.text().len(), res.original_len(), ()))
            },
            build_clamp_result,
        )
    }

    #[pyfunction]
    fn clamp_words_for_suffix(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
        suffix_bytes: usize,
    ) -> PyResult<ClampResult> {
        run_clamp(
            py,
            data,
            max_bytes,
            |s, _is_ascii| {
                let res = strfence::preview::clamp_str_words_for_suffix(s, max_bytes, suffix_bytes);
                (res.text().len(), res.original_len(), ())
            },
            |bytes| {
                let res =
                    strfence::preview::clamp_utf8_words_for_suffix(bytes, max_bytes, suffix_bytes)?;
                Ok((res.text().len(), res.original_len(), ()))
            },
            build_clamp_result,
        )
    }
}

#[pymodule]
mod utf16 {
    use super::*;

    #[pyfunction]
    fn utf16_len(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<usize> {
        run_inspect(
            py,
            data,
            |s, is_ascii| {
                if is_ascii {
                    s.len()
                } else {
                    strfence::utf16::utf16_len(s)
                }
            },
            |bytes| {
                let s = core::str::from_utf8(bytes)?;
                Ok(strfence::utf16::utf16_len(s))
            },
        )
    }

    #[pyfunction]
    fn clamp_utf16(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_units: usize,
    ) -> PyResult<Utf16ClampResult> {
        run_clamp(
            py,
            data,
            max_units.saturating_mul(3),
            |s, _is_ascii| {
                let res = strfence::utf16::clamp_str_utf16(s, max_units);
                (res.text().len(), res.original_len(), res.utf16_len())
            },
            |bytes| {
                let res = strfence::utf16::clamp_utf8_utf16(bytes, max_units)?;
                Ok((res.text().len(), res.original_len(), res.utf16_len()))
            },
            build_utf16_clamp_result,
        )
    }

    #[pyfunction]
    fn clamp_utf16_for_suffix(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_units: usize,
        suffix_units: usize,
    ) -> PyResult<Utf16ClampResult> {
        run_clamp(
            py,
            data,
            max_units.saturating_mul(3),
            |s, _is_ascii| {
                let res = strfence::utf16::clamp_str_utf16_for_suffix(s, max_units, suffix_units);
                (res.text().len(), res.original_len(), res.utf16_len())
            },
            |bytes| {
                let res =
                    strfence::utf16::clamp_utf8_utf16_for_suffix(bytes, max_units, suffix_units)?;
                Ok((res.text().len(), res.original_len(), res.utf16_len()))
            },
            build_utf16_clamp_result,
        )
    }
}

#[pymodule]
mod json {
    use super::*;

    #[pymodule_export]
    use crate::writers::JsonWriter;

    #[pyfunction]
    fn json_escaped_len(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<usize> {
        run_inspect(
            py,
            data,
            |s, _is_ascii| strfence::json::json_escaped_len(s),
            |bytes| {
                let s = core::str::from_utf8(bytes)?;
                Ok(strfence::json::json_escaped_len(s))
            },
        )
    }

    #[pyfunction]
    fn clamp_json(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_escaped_bytes: usize,
    ) -> PyResult<EscapedClampResult> {
        run_clamp(
            py,
            data,
            max_escaped_bytes,
            |s, _is_ascii| {
                let res = strfence::json::clamp_str_json_escaped(s, max_escaped_bytes);
                (res.text().len(), res.original_len(), res.escaped_len())
            },
            |bytes| {
                let res = strfence::json::clamp_utf8_json_escaped(bytes, max_escaped_bytes)?;
                Ok((res.text().len(), res.original_len(), res.escaped_len()))
            },
            build_escaped_clamp_result,
        )
    }

    #[pyfunction]
    fn clamp_json_for_suffix(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_escaped_bytes: usize,
        suffix_escaped_bytes: usize,
    ) -> PyResult<EscapedClampResult> {
        run_clamp(
            py,
            data,
            max_escaped_bytes,
            |s, _is_ascii| {
                let res = strfence::json::clamp_str_json_escaped_for_suffix(
                    s,
                    max_escaped_bytes,
                    suffix_escaped_bytes,
                );
                (res.text().len(), res.original_len(), res.escaped_len())
            },
            |bytes| {
                let res = strfence::json::clamp_utf8_json_escaped_for_suffix(
                    bytes,
                    max_escaped_bytes,
                    suffix_escaped_bytes,
                )?;
                Ok((res.text().len(), res.original_len(), res.escaped_len()))
            },
            build_escaped_clamp_result,
        )
    }

    #[pyfunction]
    fn write_json_into(
        py: Python<'_>,
        dst: &Bound<'_, PyAny>,
        data: &Bound<'_, PyAny>,
    ) -> PyResult<EscapedWriteResult> {
        run_write_into(py, dst, data, |dst_mut, s, orig_len| {
            let res = strfence::json::write_json_escaped_into(dst_mut, s);
            EscapedWriteResult {
                written_bytes: res.written_bytes(),
                raw_prefix_len: res.raw_prefix_len(),
                original_len: orig_len,
            }
        })
    }
}

#[pymodule]
mod csv {
    use super::*;

    #[pyfunction]
    fn needs_csv_quoting(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<bool> {
        run_inspect(
            py,
            data,
            |s, _is_ascii| strfence::csv::needs_csv_quoting(s),
            |bytes| {
                let s = core::str::from_utf8(bytes)?;
                Ok(strfence::csv::needs_csv_quoting(s))
            },
        )
    }

    #[pyfunction]
    fn csv_field_len(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<usize> {
        run_inspect(
            py,
            data,
            |s, _is_ascii| strfence::csv::csv_field_len(s),
            |bytes| {
                let s = core::str::from_utf8(bytes)?;
                Ok(strfence::csv::csv_field_len(s))
            },
        )
    }

    #[pyfunction]
    fn clamp_csv(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_encoded_bytes: usize,
    ) -> PyResult<CsvClampResult> {
        run_clamp(
            py,
            data,
            max_encoded_bytes,
            |s, _is_ascii| {
                let res = strfence::csv::clamp_str_csv_field(s, max_encoded_bytes);
                (
                    res.text().len(),
                    res.original_len(),
                    (res.encoded_len(), res.needs_quoting()),
                )
            },
            |bytes| {
                let res = strfence::csv::clamp_utf8_csv_field(bytes, max_encoded_bytes)?;
                Ok((
                    res.text().len(),
                    res.original_len(),
                    (res.encoded_len(), res.needs_quoting()),
                ))
            },
            build_csv_clamp_result,
        )
    }

    #[pyfunction]
    fn clamp_csv_for_suffix(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_encoded_bytes: usize,
        suffix_bytes: usize,
    ) -> PyResult<CsvClampResult> {
        run_clamp(
            py,
            data,
            max_encoded_bytes,
            |s, _is_ascii| {
                let res = strfence::csv::clamp_str_csv_field_for_suffix(
                    s,
                    max_encoded_bytes,
                    suffix_bytes,
                );
                (
                    res.text().len(),
                    res.original_len(),
                    (res.encoded_len(), res.needs_quoting()),
                )
            },
            |bytes| {
                let res = strfence::csv::clamp_utf8_csv_field_for_suffix(
                    bytes,
                    max_encoded_bytes,
                    suffix_bytes,
                )?;
                Ok((
                    res.text().len(),
                    res.original_len(),
                    (res.encoded_len(), res.needs_quoting()),
                ))
            },
            build_csv_clamp_result,
        )
    }

    #[pyfunction]
    fn write_csv_into(
        py: Python<'_>,
        dst: &Bound<'_, PyAny>,
        data: &Bound<'_, PyAny>,
    ) -> PyResult<CsvWriteResult> {
        run_write_into(py, dst, data, |dst_mut, s, orig_len| {
            let res = strfence::csv::write_csv_field_into(dst_mut, s);
            CsvWriteResult {
                written_bytes: res.written_bytes(),
                raw_prefix_len: res.raw_prefix_len(),
                original_len: orig_len,
                quoted: res.quoted(),
            }
        })
    }
}

#[pymodule]
mod url {
    use super::*;

    #[pymodule_export]
    use crate::writers::UrlWriter;

    #[pyfunction]
    fn percent_encoded_len(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<usize> {
        run_inspect(
            py,
            data,
            |s, _is_ascii| strfence::url::percent_encoded_len(s),
            |bytes| {
                let s = core::str::from_utf8(bytes)?;
                Ok(strfence::url::percent_encoded_len(s))
            },
        )
    }

    #[pyfunction]
    fn clamp_url(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_encoded_bytes: usize,
    ) -> PyResult<UrlClampResult> {
        run_clamp(
            py,
            data,
            max_encoded_bytes,
            |s, _is_ascii| {
                let res = strfence::url::clamp_str_percent_encoded(s, max_encoded_bytes);
                (res.text().len(), res.original_len(), res.encoded_len())
            },
            |bytes| {
                let res = strfence::url::clamp_utf8_percent_encoded(bytes, max_encoded_bytes)?;
                Ok((res.text().len(), res.original_len(), res.encoded_len()))
            },
            build_url_clamp_result,
        )
    }

    #[pyfunction]
    fn clamp_url_for_suffix(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_encoded_bytes: usize,
        suffix_encoded_bytes: usize,
    ) -> PyResult<UrlClampResult> {
        run_clamp(
            py,
            data,
            max_encoded_bytes,
            |s, _is_ascii| {
                let res = strfence::url::clamp_str_percent_encoded_for_suffix(
                    s,
                    max_encoded_bytes,
                    suffix_encoded_bytes,
                );
                (res.text().len(), res.original_len(), res.encoded_len())
            },
            |bytes| {
                let res = strfence::url::clamp_utf8_percent_encoded_for_suffix(
                    bytes,
                    max_encoded_bytes,
                    suffix_encoded_bytes,
                )?;
                Ok((res.text().len(), res.original_len(), res.encoded_len()))
            },
            build_url_clamp_result,
        )
    }

    #[pyfunction]
    fn write_url_into(
        py: Python<'_>,
        dst: &Bound<'_, PyAny>,
        data: &Bound<'_, PyAny>,
    ) -> PyResult<UrlWriteResult> {
        run_write_into(py, dst, data, |dst_mut, s, orig_len| {
            let res = strfence::url::write_percent_encoded_into(dst_mut, s);
            UrlWriteResult {
                written_bytes: res.written_bytes(),
                raw_prefix_len: res.raw_prefix_len(),
                original_len: orig_len,
            }
        })
    }
}

#[pymodule]
mod xml {
    use super::*;

    #[pymodule_export]
    use crate::writers::XmlWriter;

    #[pyfunction]
    fn xml_escaped_len(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<usize> {
        run_inspect(
            py,
            data,
            |s, _is_ascii| strfence::xml::xml_escaped_len(s),
            |bytes| {
                let s = core::str::from_utf8(bytes)?;
                Ok(strfence::xml::xml_escaped_len(s))
            },
        )
    }

    #[pyfunction]
    fn clamp_xml(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_escaped_bytes: usize,
    ) -> PyResult<EscapedClampResult> {
        run_clamp(
            py,
            data,
            max_escaped_bytes,
            |s, _is_ascii| {
                let res = strfence::xml::clamp_str_xml_escaped(s, max_escaped_bytes);
                (res.text().len(), res.original_len(), res.escaped_len())
            },
            |bytes| {
                let res = strfence::xml::clamp_utf8_xml_escaped(bytes, max_escaped_bytes)?;
                Ok((res.text().len(), res.original_len(), res.escaped_len()))
            },
            build_escaped_clamp_result,
        )
    }

    #[pyfunction]
    fn clamp_xml_for_suffix(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_escaped_bytes: usize,
        suffix_escaped_bytes: usize,
    ) -> PyResult<EscapedClampResult> {
        run_clamp(
            py,
            data,
            max_escaped_bytes,
            |s, _is_ascii| {
                let res = strfence::xml::clamp_str_xml_escaped_for_suffix(
                    s,
                    max_escaped_bytes,
                    suffix_escaped_bytes,
                );
                (res.text().len(), res.original_len(), res.escaped_len())
            },
            |bytes| {
                let res = strfence::xml::clamp_utf8_xml_escaped_for_suffix(
                    bytes,
                    max_escaped_bytes,
                    suffix_escaped_bytes,
                )?;
                Ok((res.text().len(), res.original_len(), res.escaped_len()))
            },
            build_escaped_clamp_result,
        )
    }

    #[pyfunction]
    fn write_xml_into(
        py: Python<'_>,
        dst: &Bound<'_, PyAny>,
        data: &Bound<'_, PyAny>,
    ) -> PyResult<EscapedWriteResult> {
        run_write_into(py, dst, data, |dst_mut, s, orig_len| {
            let res = strfence::xml::write_xml_escaped_into(dst_mut, s);
            EscapedWriteResult {
                written_bytes: res.written_bytes(),
                raw_prefix_len: res.raw_prefix_len(),
                original_len: orig_len,
            }
        })
    }
}

#[pymodule]
mod markdown {
    use super::*;

    /// Clamps Markdown to `max_bytes`, closing a fenced code block that the cut leaves open.
    /// The closing fence counts towards the budget.
    #[pyfunction]
    fn clamp_markdown(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
    ) -> PyResult<MarkdownClampResult> {
        run_clamp(
            py,
            data,
            max_bytes,
            |s, _is_ascii| markdown_parts(&strfence::markdown::clamp_str_markdown(s, max_bytes)),
            |bytes| {
                let piece = strfence::markdown::clamp_utf8_markdown(bytes, max_bytes)?;
                Ok(markdown_parts(&piece))
            },
            build_markdown_clamp_result,
        )?
        .map_err(|err| err.into_py(py))
    }

    /// Clamps Markdown like `clamp_markdown`, reserving `suffix_bytes` only when the input is
    /// truncated. Start the suffix with a line break: text after a closing fence on its line
    /// stops it from closing the block.
    #[pyfunction]
    fn clamp_markdown_for_suffix(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
        suffix_bytes: usize,
    ) -> PyResult<MarkdownClampResult> {
        run_clamp(
            py,
            data,
            max_bytes,
            |s, _is_ascii| {
                markdown_parts(&strfence::markdown::clamp_str_markdown_for_suffix(
                    s,
                    max_bytes,
                    suffix_bytes,
                ))
            },
            |bytes| {
                let piece = strfence::markdown::clamp_utf8_markdown_for_suffix(
                    bytes,
                    max_bytes,
                    suffix_bytes,
                )?;
                Ok(markdown_parts(&piece))
            },
            build_markdown_clamp_result,
        )?
        .map_err(|err| err.into_py(py))
    }

    /// Splits Markdown into chunks whose text each fits within `max_bytes`, closing and
    /// reopening the code blocks it splits. Joining the bodies gives back the input.
    #[pyfunction]
    fn chunk_markdown(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
    ) -> PyResult<MarkdownChunkIterator> {
        MarkdownChunkIterator::from_input(py, data, max_bytes)
    }
}

#[pymodule]
mod cstr {
    use super::*;

    #[pymodule_export]
    use crate::writers::CStrWriter;

    #[pyfunction]
    fn clamp_until_nul(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
    ) -> PyResult<ClampResult> {
        run_clamp(
            py,
            data,
            max_bytes,
            |s, _is_ascii| {
                let res = strfence::cstr::clamp_str_until_nul(s, max_bytes);
                (res.text().len(), res.original_len(), ())
            },
            |bytes| {
                let res = strfence::cstr::clamp_utf8_until_nul(bytes, max_bytes)?;
                Ok((res.text().len(), res.original_len(), ()))
            },
            build_clamp_result,
        )
    }

    /// Plans the longest NUL-free UTF-8 prefix within `max_bytes` and reports whether an
    /// interior `\\0` (`stopped_at_nul`) or the byte cap ended it.
    #[pyfunction]
    fn clamp_until_nul_plan(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
    ) -> PyResult<UntilNulPlan> {
        run_clamp(
            py,
            data,
            max_bytes,
            |s, _is_ascii| {
                let res = strfence::cstr::clamp_str_until_nul_plan(s, max_bytes);
                (res.text().len(), res.original_len(), res.stopped_at_nul())
            },
            |bytes| {
                let res = strfence::cstr::clamp_utf8_until_nul_plan(bytes, max_bytes)?;
                Ok((res.text().len(), res.original_len(), res.stopped_at_nul()))
            },
            build_until_nul_plan,
        )
    }

    /// Plans a NUL-free UTF-8 prefix within `max_bytes`, reserving `suffix_bytes` only when
    /// the byte cap (not an interior `\\0`) truncated the prefix.
    #[pyfunction]
    fn clamp_until_nul_for_suffix(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
        suffix_bytes: usize,
    ) -> PyResult<UntilNulPlan> {
        run_clamp(
            py,
            data,
            max_bytes,
            |s, _is_ascii| {
                let res =
                    strfence::cstr::clamp_str_until_nul_for_suffix(s, max_bytes, suffix_bytes);
                (res.text().len(), res.original_len(), res.stopped_at_nul())
            },
            |bytes| {
                let res = strfence::cstr::clamp_utf8_until_nul_for_suffix(
                    bytes,
                    max_bytes,
                    suffix_bytes,
                )?;
                Ok((res.text().len(), res.original_len(), res.stopped_at_nul()))
            },
            build_until_nul_plan,
        )
    }

    #[pyfunction]
    fn clamp_nul_sanitized(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
    ) -> PyResult<NulSanitizedClampResult> {
        run_clamp(
            py,
            data,
            max_bytes,
            |s, _is_ascii| {
                let res = strfence::cstr::clamp_str_nul_sanitized(s, max_bytes);
                (
                    res.text().len(),
                    res.original_len(),
                    (res.sanitized_len(), res.had_nul()),
                )
            },
            |bytes| {
                let res = strfence::cstr::clamp_utf8_nul_sanitized(bytes, max_bytes)?;
                Ok((
                    res.text().len(),
                    res.original_len(),
                    (res.sanitized_len(), res.had_nul()),
                ))
            },
            build_nul_sanitized_clamp_result,
        )
    }

    #[pyfunction]
    fn clamp_nul_sanitized_for_suffix(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
        suffix_bytes: usize,
    ) -> PyResult<NulSanitizedClampResult> {
        run_clamp(
            py,
            data,
            max_bytes,
            |s, _is_ascii| {
                let res =
                    strfence::cstr::clamp_str_nul_sanitized_for_suffix(s, max_bytes, suffix_bytes);
                (
                    res.text().len(),
                    res.original_len(),
                    (res.sanitized_len(), res.had_nul()),
                )
            },
            |bytes| {
                let res = strfence::cstr::clamp_utf8_nul_sanitized_for_suffix(
                    bytes,
                    max_bytes,
                    suffix_bytes,
                )?;
                Ok((
                    res.text().len(),
                    res.original_len(),
                    (res.sanitized_len(), res.had_nul()),
                ))
            },
            build_nul_sanitized_clamp_result,
        )
    }

    #[pyfunction]
    fn write_cstr_prefix(
        py: Python<'_>,
        dst: &Bound<'_, PyAny>,
        data: &Bound<'_, PyAny>,
    ) -> PyResult<CStrWriteResult> {
        run_write_into(py, dst, data, |dst_mut, s, orig_len| {
            let res = strfence::cstr::write_cstr_prefix(dst_mut, s);
            CStrWriteResult {
                written_bytes: res.written_bytes(),
                retained_prefix_bytes: res.retained_prefix_bytes(),
                original_len: orig_len,
                nul_terminated: res.nul_terminated(),
                truncated_at_nul: res.truncated_at_nul(),
                suffix_applied: res.suffix_applied(),
            }
        })
    }

    /// Writes a NUL-free, scalar-clamped prefix of `data`, then `suffix` when the payload cap
    /// (`len(dst) - 1`, never an interior `\\0`) truncated it, then a trailing `\\0`, into
    /// `dst`. `suffix` must not contain `\\0`.
    #[pyfunction]
    #[pyo3(
        signature = (dst, data, suffix = Box::default()),
        text_signature = "(dst, data, suffix='')"
    )]
    fn write_cstr_prefix_for_suffix(
        py: Python<'_>,
        dst: &Bound<'_, PyAny>,
        data: &Bound<'_, PyAny>,
        #[pyo3(from_py_with = extract_suffix)] suffix: Box<str>,
    ) -> PyResult<CStrWriteResult> {
        if suffix.as_bytes().contains(&0) {
            return Err(PyValueError::new_err("suffix must not contain NUL"));
        }
        run_write_into(py, dst, data, |dst_mut, s, orig_len| {
            let res = strfence::cstr::write_cstr_prefix_for_suffix(dst_mut, s, &suffix);
            CStrWriteResult {
                written_bytes: res.written_bytes(),
                retained_prefix_bytes: res.retained_prefix_bytes(),
                original_len: orig_len,
                nul_terminated: res.nul_terminated(),
                truncated_at_nul: res.truncated_at_nul(),
                suffix_applied: res.suffix_applied(),
            }
        })
    }

    #[pyfunction]
    #[pyo3(signature = (dst, data, nul_terminate=true))]
    fn write_nul_sanitized(
        py: Python<'_>,
        dst: &Bound<'_, PyAny>,
        data: &Bound<'_, PyAny>,
        nul_terminate: bool,
    ) -> PyResult<NulSanitizedWriteResult> {
        run_write_into(py, dst, data, |dst_mut, s, orig_len| {
            let res = strfence::cstr::write_nul_sanitized(dst_mut, s, nul_terminate);
            NulSanitizedWriteResult {
                written_bytes: res.written_bytes(),
                raw_prefix_len: res.raw_prefix_len(),
                original_len: orig_len,
                had_nul: res.had_nul(),
                nul_terminated: res.nul_terminated(),
            }
        })
    }
}

/// Extracts exactly one Unicode scalar from a one-character `str`.
fn single_char(py: Python<'_>, ch: &Bound<'_, PyAny>) -> PyResult<char> {
    let py_str = ch
        .cast::<PyString>()
        .map_err(|_| PyTypeError::new_err("expected a one-character str"))?;
    let (_keep, view, _is_ascii) = input::extract_py_str_view(py, py_str)?;
    // SAFETY: `_keep` stays alive for the rest of this function.
    let s = unsafe { view.as_str() };
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(single), None) => Ok(single),
        _ => Err(PyValueError::new_err("expected exactly one character")),
    }
}

#[pymodule]
mod hygiene {
    use super::*;

    #[pymodule_init]
    fn init(m: &Bound<'_, PyModule>) -> PyResult<()> {
        let py = m.py();
        m.add(
            "BIDI_CONTROLS",
            PyTuple::new(
                py,
                BIDI_CONTROLS
                    .iter()
                    .map(|ch| ch.to_string())
                    .collect::<Vec<_>>(),
            )?,
        )?;
        m.add(
            "LINE_SEPARATOR_CONTROLS",
            PyTuple::new(
                py,
                LINE_SEPARATOR_CONTROLS
                    .iter()
                    .map(|ch| ch.to_string())
                    .collect::<Vec<_>>(),
            )?,
        )?;
        Ok(())
    }

    /// Returns `True` if `ch` is one of the 12 bidirectional formatting controls
    /// covered by Trojan Source (`CVE-2021-42574`).
    #[pyfunction]
    fn is_bidi_control(py: Python<'_>, ch: &Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(strfence::hygiene::is_bidi_control(single_char(py, ch)?))
    }

    /// Returns `True` if `ch` is a potentially deceptive or terminal-affecting control
    /// character: C0 controls other than `\t`, `\n`, and `\r` (including NUL `\0` and ANSI
    /// ESC `\x1b`), ASCII DEL (`\x7f`), C1 controls (`U+0080..=U+009F`), or any
    /// bidirectional control in `BIDI_CONTROLS`.
    ///
    /// This predicate permits `\r` for CRLF compatibility and does not flag
    /// `U+2028`/`U+2029`. Callers that also want to reject bare-CR terminal
    /// line-overwrite spoofing (`"ok\rFAKE"`) or Unicode line/paragraph separators can
    /// combine this check with `contains_bare_cr` and `is_line_separator_control`.
    #[pyfunction]
    fn is_unsafe_display_control(py: Python<'_>, ch: &Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(strfence::hygiene::is_unsafe_display_control(single_char(
            py, ch,
        )?))
    }

    /// Returns `True` if `ch` is the Unicode line (`U+2028`) or paragraph (`U+2029`) separator.
    #[pyfunction]
    fn is_line_separator_control(py: Python<'_>, ch: &Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(strfence::hygiene::is_line_separator_control(single_char(
            py, ch,
        )?))
    }

    #[pyfunction]
    fn contains_bidi_control(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<bool> {
        run_inspect(
            py,
            data,
            |s, is_ascii| {
                if is_ascii {
                    false
                } else {
                    strfence::hygiene::contains_bidi_control(s)
                }
            },
            |bytes| {
                let s = core::str::from_utf8(bytes)?;
                Ok(strfence::hygiene::contains_bidi_control(s))
            },
        )
    }

    #[pyfunction]
    fn first_bidi_control(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
    ) -> PyResult<Option<(usize, char)>> {
        run_inspect(
            py,
            data,
            |s, is_ascii| {
                if is_ascii {
                    None
                } else {
                    strfence::hygiene::first_bidi_control(s)
                }
            },
            |bytes| {
                let s = core::str::from_utf8(bytes)?;
                Ok(strfence::hygiene::first_bidi_control(s))
            },
        )
    }

    #[pyfunction]
    fn contains_unsafe_display_control(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<bool> {
        run_inspect(
            py,
            data,
            |s, _is_ascii| strfence::hygiene::contains_unsafe_display_control(s),
            |bytes| {
                let s = core::str::from_utf8(bytes)?;
                Ok(strfence::hygiene::contains_unsafe_display_control(s))
            },
        )
    }

    #[pyfunction]
    fn first_unsafe_display_control(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
    ) -> PyResult<Option<(usize, char)>> {
        run_inspect(
            py,
            data,
            |s, _is_ascii| strfence::hygiene::first_unsafe_display_control(s),
            |bytes| {
                let s = core::str::from_utf8(bytes)?;
                Ok(strfence::hygiene::first_unsafe_display_control(s))
            },
        )
    }

    #[pyfunction]
    fn contains_line_separator_control(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<bool> {
        run_inspect(
            py,
            data,
            |s, is_ascii| {
                if is_ascii {
                    false
                } else {
                    strfence::hygiene::contains_line_separator_control(s)
                }
            },
            |bytes| {
                let s = core::str::from_utf8(bytes)?;
                Ok(strfence::hygiene::contains_line_separator_control(s))
            },
        )
    }

    #[pyfunction]
    fn first_line_separator_control(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
    ) -> PyResult<Option<(usize, char)>> {
        run_inspect(
            py,
            data,
            |s, is_ascii| {
                if is_ascii {
                    None
                } else {
                    strfence::hygiene::first_line_separator_control(s)
                }
            },
            |bytes| {
                let s = core::str::from_utf8(bytes)?;
                Ok(strfence::hygiene::first_line_separator_control(s))
            },
        )
    }

    #[pyfunction]
    fn contains_bare_cr(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<bool> {
        run_inspect(
            py,
            data,
            |s, _is_ascii| strfence::hygiene::contains_bare_cr(s),
            |bytes| {
                let s = core::str::from_utf8(bytes)?;
                Ok(strfence::hygiene::contains_bare_cr(s))
            },
        )
    }

    #[pyfunction]
    fn first_bare_cr(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<Option<usize>> {
        run_inspect(
            py,
            data,
            |s, _is_ascii| strfence::hygiene::first_bare_cr(s),
            |bytes| {
                let s = core::str::from_utf8(bytes)?;
                Ok(strfence::hygiene::first_bare_cr(s))
            },
        )
    }
}

#[pymodule]
fn _strfence(m: &Bound<'_, PyModule>) -> PyResult<()> {
    error::register_exceptions(m)?;
    results::register_results(m)?;
    stream::register_stream(m)?;
    io::register_chunk_writer(m)?;
    m.add_function(wrap_pyfunction!(truncate, m)?)?;
    m.add_function(wrap_pyfunction!(truncate_for_suffix, m)?)?;
    m.add_function(wrap_pyfunction!(truncate_chars, m)?)?;
    m.add_function(wrap_pyfunction!(truncate_chars_for_suffix, m)?)?;
    m.add_function(wrap_pyfunction!(floor_char_boundary, m)?)?;
    m.add_function(wrap_pyfunction!(chunk, m)?)?;
    m.add_wrapped(wrap_pymodule!(preview))?;
    m.add_wrapped(wrap_pymodule!(utf16))?;
    m.add_wrapped(wrap_pymodule!(json))?;
    m.add_wrapped(wrap_pymodule!(csv))?;
    m.add_wrapped(wrap_pymodule!(url))?;
    m.add_wrapped(wrap_pymodule!(xml))?;
    m.add_wrapped(wrap_pymodule!(markdown))?;
    m.add_wrapped(wrap_pymodule!(cstr))?;
    m.add_wrapped(wrap_pymodule!(hygiene))?;
    m.add_wrapped(wrap_pymodule!(writers::writer))?;
    m.add_wrapped(wrap_pymodule!(io::io_module))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::types::{PyByteArray, PyBytes, PyDict, PyMemoryView};

    #[test]
    fn truncate_and_chunk_via_embedded_python() {
        Python::initialize();
        Python::attach(|py| {
            let m = PyModule::new(py, "_strfence").unwrap();
            _strfence(&m).unwrap();

            let locals = PyDict::new(py);
            locals.set_item("m", m).unwrap();

            py.run(
                c"
res = m.truncate('café!', 4)
assert res.text == 'caf'
assert res.end == 3
assert res.original_len == 6
assert res.was_truncated is True
assert res.dropped_bytes == 3
assert 'caf' not in repr(res)

buf = bytearray(b'caf\\xc3\\xa9!')
bres = m.truncate(buf, 4)
mv = bres.slice(buf)
assert bytes(mv) == b'caf'
buf[:] = b'XXXXXX'
assert bres.text == 'caf'

assert list(m.chunk('café!', 4)) == ['caf', 'é!']
",
                None,
                Some(&locals),
            )
            .unwrap();

            let ba = PyByteArray::new(py, b"hello");
            let mv = PyMemoryView::from(&ba).unwrap();
            assert_eq!(mv.len().unwrap(), 5);
            let b = PyBytes::new(py, b"ok\xff");
            let err = truncate(py, b.as_any(), 2).unwrap_err();
            assert!(err.is_instance_of::<error::StrfenceUtf8Error>(py));
        });
    }

    #[test]
    fn submodules_streaming_and_privacy_via_embedded_python() {
        Python::initialize();
        Python::attach(|py| {
            let m = PyModule::new(py, "_strfence").unwrap();
            _strfence(&m).unwrap();

            let locals = PyDict::new(py);
            locals.set_item("m", m).unwrap();

            py.run(
                c"
assert m.preview.clamp_lines('a\\r\\nb', 2).text == 'a'
assert m.utf16.utf16_len('a🦀') == 3
assert m.json.clamp_json('a\\x00b', 6).text == 'a'
assert m.csv.clamp_csv('a,b', 3).needs_quoting is False
assert m.url.clamp_url('a b', 3).text == 'a'
assert m.xml.clamp_xml('a&b', 5).text == 'a'
assert str(m.markdown.clamp_markdown('```\\nab\\ncd\\n```', 11)) == '```\\nab\\n```'
assert m.cstr.clamp_until_nul('a\\x00b', 5).text == 'a'
assert m.cstr.clamp_nul_sanitized('a\\x00b', 4).sanitized_len == 4
assert m.cstr.clamp_nul_sanitized_for_suffix('a\\x00bc', 5, 1).end == 2
plan = m.cstr.clamp_until_nul_plan('ab\\x00c', 10)
assert plan.text == 'ab' and plan.stopped_at_nul and plan.was_truncated
assert m.cstr.clamp_until_nul_plan('abcdef', 2).stopped_at_nul is False
assert m.cstr.clamp_until_nul_plan('ab\\x00c', 2).stopped_at_nul is True
assert m.cstr.clamp_until_nul_for_suffix('abcdefghij', 8, 3).text == 'abcde'
assert m.cstr.clamp_until_nul_for_suffix('abcdef\\x00gh', 8, 3).text == 'abcdef'
w = m.cstr.write_cstr_prefix_for_suffix(bytearray(5), 'abcdef', '...')
assert (w.written_bytes, w.retained_prefix_bytes, w.end, w.dropped_bytes, w.suffix_applied) == (4, 1, 1, 5, True)
assert m.hygiene.contains_bidi_control('x\\u202ey') is True

sc = m.StreamChunker(4)
assert sc.push(b'caf\\xc3') == []
assert sc.push(b'\\xa9!') == ['caf']
assert sc.finish() == ['é!']

try:
    m.truncate('SECRET\\ud800', 4)
    assert False
except UnicodeEncodeError as exc:
    assert exc.object == ''
    assert 'SECRET' not in str(exc)
",
                None,
                Some(&locals),
            )
            .unwrap();
        });
    }

    #[test]
    fn markdown_reports_what_the_core_returns() {
        use strfence::markdown::{
            MarkdownChunkError, chunk_str_markdown, clamp_str_markdown,
            clamp_str_markdown_for_suffix,
        };

        Python::initialize();
        Python::attach(|py| {
            let m = PyModule::new(py, "_strfence").unwrap();
            _strfence(&m).unwrap();
            let markdown = m.getattr("markdown").unwrap();
            let operator = py.import("operator").unwrap();
            let attributes = |names: &str| {
                let names: Vec<_> = names.split(' ').collect();
                let names = PyTuple::new(py, names).unwrap();
                operator
                    .getattr("attrgetter")
                    .unwrap()
                    .call1(names)
                    .unwrap()
            };
            let of_clamp = attributes(
                "text body end rendered_len original_len dropped_bytes was_truncated closes_fence",
            );
            let of_chunk =
                attributes("text body start end rendered_len reopens_fence closes_fence");
            let of_error = attributes("offset required limit");

            let check_clamp = |res: PyResult<Bound<'_, PyAny>>, piece: MarkdownPiece<'_>| {
                let got = of_clamp.call1((res.unwrap(),)).unwrap();
                let expected = (
                    piece.to_string(),
                    piece.body(),
                    piece.body().len(),
                    piece.rendered_len(),
                    piece.original_len(),
                    piece.dropped_bytes(),
                    piece.was_truncated(),
                    piece.closes_fence(),
                );
                assert!(got.eq(&expected).unwrap(), "{got} is not {expected:?}");
            };
            let check_chunks = |res: PyResult<Bound<'_, PyAny>>, text: &str, max_bytes| {
                let (chunks, mut pieces) = match (res, chunk_str_markdown(text, max_bytes)) {
                    (Ok(chunks), Ok(pieces)) => (chunks, pieces),
                    (Ok(_), Err(expected)) => panic!("no error, but the core says {expected}"),
                    (Err(err), pieces) => {
                        let expected = pieces.unwrap_err();
                        assert_eq!(err.value(py).to_string(), expected.to_string());
                        if let MarkdownChunkError::LimitTooSmall {
                            offset,
                            required,
                            limit,
                        } = expected
                        {
                            assert!(err.is_instance_of::<error::LimitTooSmallError>(py));
                            let got = of_error.call1((err.value(py),)).unwrap();
                            assert!(got.eq((offset, required, limit)).unwrap(), "{got}");
                        }
                        return;
                    }
                };
                for res in chunks.try_iter().unwrap() {
                    let got = of_chunk.call1((res.unwrap(),)).unwrap();
                    let piece = pieces.next().unwrap();
                    let expected = (
                        piece.to_string(),
                        piece.body(),
                        piece.offset(),
                        piece.offset() + piece.body().len(),
                        piece.rendered_len(),
                        piece.reopens_fence(),
                        piece.closes_fence(),
                    );
                    assert!(got.eq(&expected).unwrap(), "{got} is not {expected:?}");
                }
                assert_eq!(pieces.next(), None);
            };

            for text in [
                "",
                "plain",
                "```rust\nlet a = 1;\nlet b = 2;\n```\n",
                "one two\r\n\r\n1. item\n\n   ~~~~ é\n   ab\n   🦀\n   ~~~~\n> x\n> ```\n> y\n> z",
            ] {
                for data in [
                    PyString::new(py, text).into_any(),
                    PyBytes::new(py, text.as_bytes()).into_any(),
                    PyByteArray::new(py, text.as_bytes()).into_any(),
                ] {
                    for max_bytes in 0..text.len() + 2 {
                        check_clamp(
                            markdown.call_method1("clamp_markdown", (&data, max_bytes)),
                            clamp_str_markdown(text, max_bytes),
                        );
                        check_clamp(
                            markdown
                                .call_method1("clamp_markdown_for_suffix", (&data, max_bytes, 3)),
                            clamp_str_markdown_for_suffix(text, max_bytes, 3),
                        );
                        check_chunks(
                            markdown.call_method1("chunk_markdown", (&data, max_bytes)),
                            text,
                            max_bytes,
                        );
                    }
                }
            }
        });
    }

    #[test]
    fn parity_writers_and_io_adapters_via_embedded_python() {
        Python::initialize();
        Python::attach(|py| {
            let m = PyModule::new(py, "_strfence").unwrap();
            _strfence(&m).unwrap();

            let locals = PyDict::new(py);
            locals.set_item("m", m).unwrap();

            py.run(
                c"
import io

# Parity additions: floor_char_boundary, scalar clamping, hygiene predicates/constants.
assert m.floor_char_boundary('café', 4) == 3
assert m.floor_char_boundary('café', 5) == 5
assert m.floor_char_boundary('café', 999) == 5
assert m.floor_char_boundary(b'caf\\xc3\\xa9', 4) == 3
assert m.floor_char_boundary(b'\\xf0\\x9f\\xa6\\x80', 2) == 0
assert m.truncate_chars('aé€🦀z', 3).text == 'aé€'
assert m.truncate_chars('aé€🦀z', 3).end == 6
assert m.truncate_chars(b'a\\xc3\\xa9\\xe2\\x82\\xac\\xf0\\x9f\\xa6\\x80z', 3).text == 'aé€'
assert m.truncate_chars('abc', 9).was_truncated is False
assert m.truncate_chars_for_suffix('aé€🦀z', 4, 3).text == 'a'
assert m.truncate_chars_for_suffix('aé€🦀z', 5, 3).text == 'aé€🦀z'
assert m.truncate_chars_for_suffix('hello', 2, 5).text == ''
assert m.hygiene.is_bidi_control('\\u202e') is True
assert m.hygiene.is_bidi_control('\\u061c') is True
assert m.hygiene.is_bidi_control('a') is False
assert m.hygiene.is_unsafe_display_control('\\x1b') is True
assert m.hygiene.is_unsafe_display_control('\\x7f') is True
assert m.hygiene.is_unsafe_display_control('\\u202e') is True
assert m.hygiene.is_unsafe_display_control('\\t') is False
assert m.hygiene.is_line_separator_control('\\u2028') is True
assert m.hygiene.is_line_separator_control('\\n') is False
assert len(m.hygiene.BIDI_CONTROLS) == 12
assert m.hygiene.BIDI_CONTROLS[0] == '\\u061c'
assert m.hygiene.LINE_SEPARATOR_CONTROLS == ('\\u2028', '\\u2029')

# Bytes output modes.
assert list(m.chunk('café!', 4, output='bytes')) == [b'caf', b'\\xc3\\xa9!']
assert list(m.chunk(b'caf\\xc3\\xa9!', 4)) == ['caf', 'é!']
sc = m.StreamChunker(4)
assert sc.push(b'caf\\xc3', output='bytes') == []
assert sc.push(b'\\xa9!', output='bytes') == [b'caf']
assert sc.finish(output='bytes') == [b'\\xc3\\xa9!']

# Incremental encoded writers.
w = m.json.JsonWriter(6)
w.write('a')
w.write('\\x00b')
assert w.written_bytes == 1 and w.original_len == 3 and w.was_truncated
r = w.finish()
assert r.text == 'a' and r.bytes == b'a'
assert r.retained_raw_bytes == 1 and r.dropped_bytes == 2
try:
    w.write('x')
    assert False
except m.StreamFinishedError:
    pass

w = m.writer.BoundedWriter(7, suffix='...')
w.write('café')
w.write(' world')
r = w.finish()
assert r.text == 'caf...' and r.suffix_applied and r.retained_prefix_bytes == 3

w = m.url.UrlWriter(8)
w.write('a ')
w.write('é')
assert w.finish().text == 'a%20'

w = m.xml.XmlWriter(8)
w.write('a&')
w.write('🦀')
assert w.finish().text == 'a&amp;'

cw = m.cstr.CStrWriter(6, nul_sanitized=True)
cw.write('a\\x00')
cw.write('bc')
assert cw.had_nul
r = cw.finish()
assert r.bytes_with_nul == b'a\\xef\\xbf\\xbdb\\x00'
assert r.nul_terminated and r.had_nul and r.was_truncated

cw = m.cstr.CStrWriter(8)
cw.write('ab\\x00cd')
r = cw.finish()
assert r.bytes_with_nul == b'ab\\x00' and r.had_nul
assert r.suffix_applied is False

cw = m.cstr.CStrWriter(5, suffix='...')
assert cw.suffix == '...' and cw.payload_capacity == 4
cw.write('abcdef\\x00gh')
assert cw.written_bytes == 1
r = cw.finish()
assert r.bytes_with_nul == b'a...\\x00' and r.suffix_applied and r.retained_raw_bytes == 1
assert r.end == 1 and r.dropped_bytes == 8 and not r.had_nul

cw = m.cstr.CStrWriter(6, nul_sanitized=True, suffix='...')
cw.write('a\\x00')
r = cw.finish()
assert r.bytes_with_nul == b'a\\xef\\xbf\\xbd\\x00' and not r.suffix_applied

# io adapters.
sink = io.BytesIO()
w = m.ChunkWriter(sink, 4)
assert w.write(b'caf\\xc3') == 4
assert sink.getvalue() == b''
assert w.write(b'\\xa9!') == 2
assert sink.getvalue() == b'caf'
w.finish()
assert sink.getvalue() == b'caf\\xc3\\xa9!'
assert w.closed
try:
    w.write(b'x')
    assert False
except ValueError:
    pass

out = m.io.clamp_reader(io.BytesIO(b'caf\\xc3\\xa9 world'), 4)
assert out.text == 'caf' and out.original_len == 11 and out.dropped_bytes == 8
assert m.io.read_utf8_stream(io.BytesIO('café'.encode()), 10) == 'café'
try:
    m.io.read_utf8_stream(io.BytesIO(b'abcdef'), 3)
    assert False
except m.InputLimitExceededError as exc:
    assert exc.max_input_bytes == 3
assert repr(out) == 'OwnedStreamClamp(retained_bytes=3, original_len=11, was_truncated=True)'
",
                None,
                Some(&locals),
            )
            .unwrap();
        });
    }
}

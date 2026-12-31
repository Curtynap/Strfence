//! Python extension bindings for `strfence`.

mod error;
mod input;
mod results;
mod stream;

use pyo3::prelude::*;
use pyo3::wrap_pymodule;

use input::{run_clamp, run_inspect, run_write_into};
use results::{
    CStrWriteResult, ClampResult, CsvClampResult, CsvWriteResult, EscapedClampResult,
    EscapedWriteResult, NulSanitizedClampResult, NulSanitizedWriteResult, RetainedText,
    UrlClampResult, UrlWriteResult, Utf16ClampResult,
};
use stream::ChunkIterator;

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

#[pyfunction]
fn truncate(py: Python<'_>, data: &Bound<'_, PyAny>, max_bytes: usize) -> PyResult<ClampResult> {
    run_clamp(
        py,
        data,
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

#[pyfunction]
fn chunk(py: Python<'_>, data: &Bound<'_, PyAny>, max_bytes: usize) -> PyResult<ChunkIterator> {
    ChunkIterator::from_input(py, data, max_bytes)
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

    #[pyfunction]
    fn clamp_words(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
    ) -> PyResult<ClampResult> {
        run_clamp(
            py,
            data,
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
mod cstr {
    use super::*;

    #[pyfunction]
    fn clamp_until_nul(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
    ) -> PyResult<ClampResult> {
        run_clamp(
            py,
            data,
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

    #[pyfunction]
    fn clamp_nul_sanitized(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        max_bytes: usize,
    ) -> PyResult<NulSanitizedClampResult> {
        run_clamp(
            py,
            data,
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
                original_len: orig_len,
                nul_terminated: res.nul_terminated(),
                truncated_at_nul: res.truncated_at_nul(),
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

#[pymodule]
mod hygiene {
    use super::*;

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
    m.add_function(wrap_pyfunction!(truncate, m)?)?;
    m.add_function(wrap_pyfunction!(truncate_for_suffix, m)?)?;
    m.add_function(wrap_pyfunction!(chunk, m)?)?;
    m.add_wrapped(wrap_pymodule!(preview))?;
    m.add_wrapped(wrap_pymodule!(utf16))?;
    m.add_wrapped(wrap_pymodule!(json))?;
    m.add_wrapped(wrap_pymodule!(csv))?;
    m.add_wrapped(wrap_pymodule!(url))?;
    m.add_wrapped(wrap_pymodule!(xml))?;
    m.add_wrapped(wrap_pymodule!(cstr))?;
    m.add_wrapped(wrap_pymodule!(hygiene))?;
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
assert m.cstr.clamp_until_nul('a\\x00b', 5).text == 'a'
assert m.cstr.clamp_nul_sanitized('a\\x00b', 4).sanitized_len == 4
assert m.cstr.clamp_nul_sanitized_for_suffix('a\\x00bc', 5, 1).end == 2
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
}

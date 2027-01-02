//! Cuts a `str` by the characters that CPython stores, without converting all of it to UTF-8.
//!
//! CPython encodes a whole `str` and keeps the result in the object, which then takes up to
//! three times the memory. Only an ASCII `str` is its own UTF-8 (PEP 393).

use pyo3::ffi;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyString, PyStringData, PyStringMethods};

use crate::error::sanitize_unicode_encode_error;
use crate::input::{LOOKAHEAD, clamp_bytes, detach_for};
use crate::results::{ClampResult, RetainedText};

/// What a limit counts.
#[derive(Clone, Copy)]
pub(crate) enum Count {
    Bytes,
    Characters,
}

/// Cuts `data` to `max`, or to `suffix` less than that if it does not fit.
pub(crate) fn truncate(
    data: &Bound<'_, PyAny>,
    max: usize,
    suffix: usize,
    count: Count,
) -> PyResult<ClampResult> {
    if let Ok(py_str) = data.cast::<PyString>() {
        let (keep, end, original_len) = find_cut(py_str, max, suffix, count)?;
        return Ok(ClampResult {
            retained: RetainedText::PyStr(first(py_str, keep)?.unbind()),
            end,
            original_len,
            suffix_applied: false,
        });
    }
    let raw_cap = match count {
        Count::Bytes => max,
        Count::Characters => max.saturating_mul(4),
    };
    let on_bytes = |bytes: &[u8]| {
        let res = match count {
            Count::Bytes => strfence::clamp_utf8_for_suffix(bytes, max, suffix),
            Count::Characters => strfence::clamp_utf8_chars_for_suffix(bytes, max, suffix),
        }?;
        Ok((res.text().len(), res.original_len(), ()))
    };
    clamp_bytes(
        data.py(),
        data,
        raw_cap,
        on_bytes,
        crate::build_clamp_result,
    )
}

/// Returns the start of a `str` that is longer than an operation can use, and the UTF-8 length
/// of all of it.
///
/// The start is the whole `str` or takes at least five bytes more than `keep`. Returns `None`
/// for a `str` that is ASCII or could fit in `keep` bytes, which should be used as it is.
pub(crate) fn start_of_long<'py>(
    py_str: &Bound<'py, PyString>,
    keep: usize,
) -> PyResult<Option<(Bound<'py, PyString>, usize)>> {
    if characters(py_str) <= keep || is_ascii(py_str)? {
        return Ok(None);
    }
    let (start, _, len) = find_cut(py_str, keep.saturating_add(LOOKAHEAD), 0, Count::Bytes)?;
    Ok(Some((first(py_str, start)?, len)))
}

/// Returns the number of characters in `py_str`. A subclass can override `len()`, but not this.
pub(crate) fn characters(py_str: &Bound<'_, PyString>) -> usize {
    // SAFETY: `py_str` is a `str`, for which this cannot fail.
    unsafe { ffi::PyUnicode_GetLength(py_str.as_ptr()) }.unsigned_abs()
}

/// Returns `str.isascii(py_str)`, which reads a flag. A subclass cannot override it here.
fn is_ascii(py_str: &Bound<'_, PyString>) -> PyResult<bool> {
    static ISASCII: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    // SAFETY: Only the kind is looked at.
    if !matches!(unsafe { py_str.data() }?, PyStringData::Ucs1(_)) {
        return Ok(false);
    }
    let py = py_str.py();
    ISASCII
        .get_or_try_init(py, || {
            let method = py.get_type::<PyString>().getattr(intern!(py, "isascii"))?;
            Ok::<_, PyErr>(method.unbind())
        })?
        .bind(py)
        .call1((py_str,))?
        .extract()
}

/// Returns the first `count` characters: `py_str` itself if that is all of it, and a plain `str`
/// for a subclass instance.
fn first<'py>(py_str: &Bound<'py, PyString>, count: usize) -> PyResult<Bound<'py, PyString>> {
    // SAFETY: `py_str` is a `str`. The call returns a new reference, or NULL with an exception.
    unsafe {
        let start = ffi::PyUnicode_Substring(py_str.as_ptr(), 0, count as ffi::Py_ssize_t);
        Ok(Bound::from_owned_ptr_or_err(py_str.py(), start)?.cast_into_unchecked())
    }
}

/// Returns how many characters to keep, their UTF-8 length, and that of all of `py_str`.
///
/// # Errors
///
/// Raises the error of CPython's encoder for a surrogate anywhere in `py_str`.
fn find_cut(
    py_str: &Bound<'_, PyString>,
    max: usize,
    suffix: usize,
    count: Count,
) -> PyResult<(usize, usize, usize)> {
    let py = py_str.py();
    let characters = characters(py_str);
    // Counting the bytes of fewer characters is faster than asking.
    if characters >= 1024 && is_ascii(py_str)? {
        let cut = max.saturating_sub(suffix);
        let keep = if characters <= max { characters } else { cut };
        return Ok((keep, keep, characters));
    }
    // SAFETY: The data is only read, and only while `py_str` is borrowed.
    let data = unsafe { py_str.data() }?;
    let cut = detach_for(py, characters, move || match data {
        PyStringData::Ucs1(units) => find_cut_in(units, max, suffix, count),
        PyStringData::Ucs2(units) => find_cut_in(units, max, suffix, count),
        PyStringData::Ucs4(units) => find_cut_in(units, max, suffix, count),
    });
    cut.ok_or_else(|| {
        let err = py_str.to_str().expect_err("a surrogate has no UTF-8");
        sanitize_unicode_encode_error(py, err)
    })
}

/// [`find_cut`] for the characters in `units`. Returns `None` if one is a surrogate.
fn find_cut_in<U: Copy + Into<u32>>(
    units: &[U],
    max: usize,
    suffix: usize,
    count: Count,
) -> Option<(usize, usize, usize)> {
    let budget = max.saturating_sub(suffix);
    match count {
        Count::Characters => {
            let fits = units.len() <= max;
            let (kept, rest) = units.split_at(if fits { units.len() } else { budget });
            let end = utf8_len(kept)?;
            Some((kept.len(), end, end + utf8_len(rest)?))
        }
        Count::Bytes => {
            let len = utf8_len(units)?;
            if len <= max {
                return Some((units.len(), len, len));
            }
            let (mut keep, mut end) = (0, 0);
            // As many blocks as fit, and then as many characters.
            for size in [64, 8, 1] {
                while let Some(block) = units.get(keep..keep + size) {
                    let more = utf8_len(block)?;
                    if more > budget - end {
                        break;
                    }
                    keep += size;
                    end += more;
                }
            }
            Some((keep, end, len))
        }
    }
}

/// Returns the UTF-8 length of `units`, or `None` if one of them is a surrogate.
fn utf8_len<U: Copy + Into<u32>>(units: &[U]) -> Option<usize> {
    let mut len = units.len();
    // A character adds at most three bytes to its first, so the sum of a block fits in 16 bits.
    // With sums that narrow, vector instructions count eight characters at a time.
    for block in units.chunks(1 << 14) {
        let (mut more, mut surrogate) = (0_u16, false);
        for &unit in block {
            let unit = unit.into();
            more += u16::from(unit > 0x7F) + u16::from(unit > 0x7FF) + u16::from(unit > 0xFFFF);
            surrogate |= unit & 0xFFFF_F800 == 0xD800;
        }
        if surrogate {
            return None;
        }
        len += usize::from(more);
    }
    Some(len)
}

//! Result objects with metadata-only `__repr__` and zero-copy buffer slicing.

use core::fmt;
use std::sync::OnceLock;

use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyMemoryView, PySlice, PyString};

use crate::input::validate_1d_u8_buffer_for_slice;

/// Internal storage for retained UTF-8 prefix text without copying huge immutable inputs.
pub enum RetainedText {
    /// Unmodified original Python `str` (zero copy).
    PyStr(Py<PyString>),
    /// Prefix slice of an immutable `bytes` object; decoded lazily on `.text` access.
    BytesPrefix {
        bytes: Py<PyBytes>,
        end: usize,
        cached: OnceLock<Py<PyString>>,
    },
    /// Owned UTF-8 prefix snapshot (used for truncated `str` or mutable/releasable buffers).
    Owned {
        text: Box<str>,
        cached: OnceLock<Py<PyString>>,
    },
}

impl fmt::Debug for RetainedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PyStr(_) => f.write_str("RetainedText::PyStr(..)"),
            Self::BytesPrefix { end, .. } => f
                .debug_struct("RetainedText::BytesPrefix")
                .field("end", end)
                .finish_non_exhaustive(),
            Self::Owned { text, .. } => f
                .debug_struct("RetainedText::Owned")
                .field("len", &text.len())
                .finish_non_exhaustive(),
        }
    }
}

impl RetainedText {
    /// Threshold above which `bytes` prefixes stay zero-copy rather than snapshotting.
    pub const BYTES_BORROW_THRESHOLD: usize = 4096;

    pub fn from_py_str_slice(py_str: Py<PyString>, s: &str, end: usize) -> Self {
        if end == s.len() {
            Self::PyStr(py_str)
        } else {
            Self::Owned {
                text: Box::from(&s[..end]),
                cached: OnceLock::new(),
            }
        }
    }

    pub fn from_py_bytes_slice(py: Python<'_>, py_bytes: Py<PyBytes>, end: usize) -> Self {
        let slice = py_bytes.as_bytes(py);
        if end > Self::BYTES_BORROW_THRESHOLD || (end == slice.len() && end > 0) {
            Self::BytesPrefix {
                bytes: py_bytes,
                end,
                cached: OnceLock::new(),
            }
        } else {
            // SAFETY: `end` was clamped from validated UTF-8 bytes at a scalar boundary.
            let prefix = unsafe { core::str::from_utf8_unchecked(&slice[..end]) };
            Self::Owned {
                text: Box::from(prefix),
                cached: OnceLock::new(),
            }
        }
    }

    pub fn from_validated_bytes(slice: &[u8], end: usize) -> Self {
        // SAFETY: `end` was clamped from validated UTF-8 bytes at a scalar boundary.
        let prefix = unsafe { core::str::from_utf8_unchecked(&slice[..end]) };
        Self::Owned {
            text: Box::from(prefix),
            cached: OnceLock::new(),
        }
    }

    pub fn from_owned_string(text: String) -> Self {
        Self::Owned {
            text: text.into_boxed_str(),
            cached: OnceLock::new(),
        }
    }

    pub fn to_py_str(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        match self {
            Self::PyStr(s) => Ok(s.clone_ref(py)),
            Self::BytesPrefix { bytes, end, cached } => {
                if let Some(s) = cached.get() {
                    return Ok(s.clone_ref(py));
                }
                let raw = &bytes.as_bytes(py)[..*end];
                let py_str = PyString::from_bytes(py, raw)?.unbind();
                let _ = cached.set(py_str.clone_ref(py));
                Ok(cached.get().map_or(py_str, |s| s.clone_ref(py)))
            }
            Self::Owned { text, cached } => {
                if let Some(s) = cached.get() {
                    return Ok(s.clone_ref(py));
                }
                let py_str = PyString::new(py, text).unbind();
                let _ = cached.set(py_str.clone_ref(py));
                Ok(cached.get().map_or(py_str, |s| s.clone_ref(py)))
            }
        }
    }

    pub fn as_str<'a>(&'a self, py: Python<'a>) -> PyResult<&'a str> {
        match self {
            Self::PyStr(s) => s.to_str(py),
            Self::BytesPrefix { bytes, end, .. } => {
                let raw = &bytes.as_bytes(py)[..*end];
                // SAFETY: `raw` is a scalar-bounded prefix of validated UTF-8 bytes.
                Ok(unsafe { core::str::from_utf8_unchecked(raw) })
            }
            Self::Owned { text, .. } => Ok(text),
        }
    }
}

/// Slices `buf` from `0..end` as a zero-copy `memoryview` after validating buffer invariants.
fn slice_buffer<'py>(
    py: Python<'py>,
    buf: &Bound<'py, PyAny>,
    end: usize,
) -> PyResult<Bound<'py, PyAny>> {
    validate_1d_u8_buffer_for_slice(py, buf, end)?;
    let mv = PyMemoryView::from(buf)?;
    let end_isize = isize::try_from(end)
        .map_err(|_| pyo3::exceptions::PyOverflowError::new_err("slice end exceeds isize::MAX"))?;
    let py_slice = PySlice::new(py, 0, end_isize, 1);
    mv.get_item(py_slice)
}

/// Result of clamping UTF-8 text or bytes to a byte, line, word, or NUL boundary.
#[derive(Debug)]
#[pyclass(frozen, module = "strfence._strfence")]
pub struct ClampResult {
    pub(crate) retained: RetainedText,
    pub(crate) end: usize,
    pub(crate) original_len: usize,
}

#[pymethods]
impl ClampResult {
    /// Retained UTF-8 prefix as a Python `str`.
    #[getter]
    fn text(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        self.retained.to_py_str(py)
    }

    /// Retained UTF-8 byte boundary offset.
    #[getter]
    const fn end(&self) -> usize {
        self.end
    }

    /// Original input length in UTF-8 bytes.
    #[getter]
    const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Whether clamping omitted any input bytes.
    #[getter]
    const fn was_truncated(&self) -> bool {
        self.end < self.original_len
    }

    /// Number of original input bytes omitted from the retained prefix.
    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len - self.end
    }

    /// Returns a zero-copy `memoryview` slice `buf[:self.end]` for a 1D byte buffer.
    fn slice<'py>(&self, py: Python<'py>, buf: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_buffer(py, buf, self.end)
    }

    fn __eq__(&self, py: Python<'_>, other: &Self) -> PyResult<bool> {
        Ok(self.end == other.end
            && self.original_len == other.original_len
            && self.retained.as_str(py)? == other.retained.as_str(py)?)
    }

    fn __repr__(&self) -> String {
        format!(
            "ClampResult(end={}, original_len={}, was_truncated={})",
            self.end,
            self.original_len,
            if self.end < self.original_len {
                "True"
            } else {
                "False"
            }
        )
    }
}

/// Result of clamping UTF-8 input against a JSON- or XML-escaped byte budget.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct EscapedClampResult {
    pub(crate) retained: RetainedText,
    pub(crate) end: usize,
    pub(crate) escaped_len: usize,
    pub(crate) original_len: usize,
}

#[pymethods]
impl EscapedClampResult {
    /// Unescaped UTF-8 prefix whose escaped form fits within the budget.
    #[getter]
    fn text(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        self.retained.to_py_str(py)
    }

    /// Unescaped UTF-8 byte boundary offset.
    #[getter]
    const fn end(&self) -> usize {
        self.end
    }

    /// Exact UTF-8 byte length after escaping.
    #[getter]
    const fn escaped_len(&self) -> usize {
        self.escaped_len
    }

    /// Original unescaped input length in UTF-8 bytes.
    #[getter]
    const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Whether clamping omitted any input bytes.
    #[getter]
    const fn was_truncated(&self) -> bool {
        self.end < self.original_len
    }

    /// Number of original unescaped input bytes omitted.
    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len - self.end
    }

    /// Returns a zero-copy `memoryview` slice `buf[:self.end]` for a 1D byte buffer.
    fn slice<'py>(&self, py: Python<'py>, buf: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_buffer(py, buf, self.end)
    }

    fn __eq__(&self, py: Python<'_>, other: &Self) -> PyResult<bool> {
        Ok(self.end == other.end
            && self.escaped_len == other.escaped_len
            && self.original_len == other.original_len
            && self.retained.as_str(py)? == other.retained.as_str(py)?)
    }

    fn __repr__(&self) -> String {
        format!(
            "EscapedClampResult(end={}, escaped_len={}, original_len={}, was_truncated={})",
            self.end,
            self.escaped_len,
            self.original_len,
            if self.end < self.original_len {
                "True"
            } else {
                "False"
            }
        )
    }
}

/// Result of clamping UTF-8 input against an RFC 4180 CSV field byte budget.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct CsvClampResult {
    pub(crate) retained: RetainedText,
    pub(crate) end: usize,
    pub(crate) encoded_len: usize,
    pub(crate) needs_quoting: bool,
    pub(crate) original_len: usize,
}

#[pymethods]
impl CsvClampResult {
    #[getter]
    fn text(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        self.retained.to_py_str(py)
    }

    #[getter]
    const fn end(&self) -> usize {
        self.end
    }

    #[getter]
    const fn encoded_len(&self) -> usize {
        self.encoded_len
    }

    #[getter]
    const fn needs_quoting(&self) -> bool {
        self.needs_quoting
    }

    #[getter]
    const fn original_len(&self) -> usize {
        self.original_len
    }

    #[getter]
    const fn was_truncated(&self) -> bool {
        self.end < self.original_len
    }

    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len - self.end
    }

    fn slice<'py>(&self, py: Python<'py>, buf: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_buffer(py, buf, self.end)
    }

    fn __eq__(&self, py: Python<'_>, other: &Self) -> PyResult<bool> {
        Ok(self.end == other.end
            && self.encoded_len == other.encoded_len
            && self.needs_quoting == other.needs_quoting
            && self.original_len == other.original_len
            && self.retained.as_str(py)? == other.retained.as_str(py)?)
    }

    fn __repr__(&self) -> String {
        format!(
            "CsvClampResult(end={}, encoded_len={}, needs_quoting={}, original_len={}, was_truncated={})",
            self.end,
            self.encoded_len,
            if self.needs_quoting { "True" } else { "False" },
            self.original_len,
            if self.end < self.original_len {
                "True"
            } else {
                "False"
            }
        )
    }
}

/// Result of clamping UTF-8 input against an RFC 3986 percent-encoded byte budget.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct UrlClampResult {
    pub(crate) retained: RetainedText,
    pub(crate) end: usize,
    pub(crate) encoded_len: usize,
    pub(crate) original_len: usize,
}

#[pymethods]
impl UrlClampResult {
    #[getter]
    fn text(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        self.retained.to_py_str(py)
    }

    #[getter]
    const fn end(&self) -> usize {
        self.end
    }

    #[getter]
    const fn encoded_len(&self) -> usize {
        self.encoded_len
    }

    #[getter]
    const fn original_len(&self) -> usize {
        self.original_len
    }

    #[getter]
    const fn was_truncated(&self) -> bool {
        self.end < self.original_len
    }

    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len - self.end
    }

    fn slice<'py>(&self, py: Python<'py>, buf: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_buffer(py, buf, self.end)
    }

    fn __eq__(&self, py: Python<'_>, other: &Self) -> PyResult<bool> {
        Ok(self.end == other.end
            && self.encoded_len == other.encoded_len
            && self.original_len == other.original_len
            && self.retained.as_str(py)? == other.retained.as_str(py)?)
    }

    fn __repr__(&self) -> String {
        format!(
            "UrlClampResult(end={}, encoded_len={}, original_len={}, was_truncated={})",
            self.end,
            self.encoded_len,
            self.original_len,
            if self.end < self.original_len {
                "True"
            } else {
                "False"
            }
        )
    }
}

/// Result of clamping UTF-8 input against a UTF-16 code-unit budget.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct Utf16ClampResult {
    pub(crate) retained: RetainedText,
    pub(crate) end: usize,
    pub(crate) utf16_len: usize,
    pub(crate) original_len: usize,
}

#[pymethods]
impl Utf16ClampResult {
    #[getter]
    fn text(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        self.retained.to_py_str(py)
    }

    #[getter]
    const fn end(&self) -> usize {
        self.end
    }

    #[getter]
    const fn utf16_len(&self) -> usize {
        self.utf16_len
    }

    #[getter]
    const fn original_len(&self) -> usize {
        self.original_len
    }

    #[getter]
    const fn was_truncated(&self) -> bool {
        self.end < self.original_len
    }

    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len - self.end
    }

    fn slice<'py>(&self, py: Python<'py>, buf: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_buffer(py, buf, self.end)
    }

    fn __eq__(&self, py: Python<'_>, other: &Self) -> PyResult<bool> {
        Ok(self.end == other.end
            && self.utf16_len == other.utf16_len
            && self.original_len == other.original_len
            && self.retained.as_str(py)? == other.retained.as_str(py)?)
    }

    fn __repr__(&self) -> String {
        format!(
            "Utf16ClampResult(end={}, utf16_len={}, original_len={}, was_truncated={})",
            self.end,
            self.utf16_len,
            self.original_len,
            if self.end < self.original_len {
                "True"
            } else {
                "False"
            }
        )
    }
}

/// Result of writing JSON- or XML-escaped bytes into a caller buffer.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct EscapedWriteResult {
    pub(crate) written_bytes: usize,
    pub(crate) raw_prefix_len: usize,
    pub(crate) original_len: usize,
}

#[pymethods]
impl EscapedWriteResult {
    #[getter]
    const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    #[getter]
    const fn raw_prefix_len(&self) -> usize {
        self.raw_prefix_len
    }

    #[getter]
    const fn end(&self) -> usize {
        self.raw_prefix_len
    }

    #[getter]
    const fn original_len(&self) -> usize {
        self.original_len
    }

    #[getter]
    const fn was_truncated(&self) -> bool {
        self.raw_prefix_len < self.original_len
    }

    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len - self.raw_prefix_len
    }

    /// Returns a zero-copy `memoryview` of the written slice `dst[:self.written_bytes]`.
    fn slice<'py>(&self, py: Python<'py>, dst: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_buffer(py, dst, self.written_bytes)
    }

    fn __eq__(&self, other: &Self) -> bool {
        self.written_bytes == other.written_bytes
            && self.raw_prefix_len == other.raw_prefix_len
            && self.original_len == other.original_len
    }

    fn __repr__(&self) -> String {
        format!(
            "EscapedWriteResult(written_bytes={}, raw_prefix_len={}, original_len={}, was_truncated={})",
            self.written_bytes,
            self.raw_prefix_len,
            self.original_len,
            if self.raw_prefix_len < self.original_len {
                "True"
            } else {
                "False"
            }
        )
    }
}

/// Result of writing an RFC 4180 CSV field into a caller buffer.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct CsvWriteResult {
    pub(crate) written_bytes: usize,
    pub(crate) raw_prefix_len: usize,
    pub(crate) original_len: usize,
    pub(crate) quoted: bool,
}

#[pymethods]
impl CsvWriteResult {
    #[getter]
    const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    #[getter]
    const fn raw_prefix_len(&self) -> usize {
        self.raw_prefix_len
    }

    #[getter]
    const fn end(&self) -> usize {
        self.raw_prefix_len
    }

    #[getter]
    const fn original_len(&self) -> usize {
        self.original_len
    }

    #[getter]
    const fn quoted(&self) -> bool {
        self.quoted
    }

    #[getter]
    const fn needs_quoting(&self) -> bool {
        self.quoted
    }

    #[getter]
    const fn was_truncated(&self) -> bool {
        self.raw_prefix_len < self.original_len
    }

    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len - self.raw_prefix_len
    }

    fn slice<'py>(&self, py: Python<'py>, dst: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_buffer(py, dst, self.written_bytes)
    }

    fn __eq__(&self, other: &Self) -> bool {
        self.written_bytes == other.written_bytes
            && self.raw_prefix_len == other.raw_prefix_len
            && self.original_len == other.original_len
            && self.quoted == other.quoted
    }

    fn __repr__(&self) -> String {
        format!(
            "CsvWriteResult(written_bytes={}, raw_prefix_len={}, quoted={}, original_len={}, was_truncated={})",
            self.written_bytes,
            self.raw_prefix_len,
            if self.quoted { "True" } else { "False" },
            self.original_len,
            if self.raw_prefix_len < self.original_len {
                "True"
            } else {
                "False"
            }
        )
    }
}

/// Result of writing RFC 3986 percent-encoded bytes into a caller buffer.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct UrlWriteResult {
    pub(crate) written_bytes: usize,
    pub(crate) raw_prefix_len: usize,
    pub(crate) original_len: usize,
}

#[pymethods]
impl UrlWriteResult {
    #[getter]
    const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    #[getter]
    const fn raw_prefix_len(&self) -> usize {
        self.raw_prefix_len
    }

    #[getter]
    const fn end(&self) -> usize {
        self.raw_prefix_len
    }

    #[getter]
    const fn original_len(&self) -> usize {
        self.original_len
    }

    #[getter]
    const fn was_truncated(&self) -> bool {
        self.raw_prefix_len < self.original_len
    }

    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len - self.raw_prefix_len
    }

    fn slice<'py>(&self, py: Python<'py>, dst: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_buffer(py, dst, self.written_bytes)
    }

    fn __eq__(&self, other: &Self) -> bool {
        self.written_bytes == other.written_bytes
            && self.raw_prefix_len == other.raw_prefix_len
            && self.original_len == other.original_len
    }

    fn __repr__(&self) -> String {
        format!(
            "UrlWriteResult(written_bytes={}, raw_prefix_len={}, original_len={}, was_truncated={})",
            self.written_bytes,
            self.raw_prefix_len,
            self.original_len,
            if self.raw_prefix_len < self.original_len {
                "True"
            } else {
                "False"
            }
        )
    }
}

/// Result of writing a NUL-terminated UTF-8 prefix into a caller buffer.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct CStrWriteResult {
    pub(crate) written_bytes: usize,
    pub(crate) original_len: usize,
    pub(crate) nul_terminated: bool,
    pub(crate) truncated_at_nul: bool,
}

#[pymethods]
impl CStrWriteResult {
    #[getter]
    const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    #[getter]
    const fn end(&self) -> usize {
        self.written_bytes
    }

    #[getter]
    const fn original_len(&self) -> usize {
        self.original_len
    }

    #[getter]
    const fn nul_terminated(&self) -> bool {
        self.nul_terminated
    }

    #[getter]
    const fn truncated_at_nul(&self) -> bool {
        self.truncated_at_nul
    }

    #[getter]
    const fn was_truncated(&self) -> bool {
        self.written_bytes < self.original_len
    }

    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len - self.written_bytes
    }

    /// Returns a zero-copy `memoryview` of the written payload bytes `dst[:self.written_bytes]`.
    fn slice<'py>(&self, py: Python<'py>, dst: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_buffer(py, dst, self.written_bytes)
    }

    fn __eq__(&self, other: &Self) -> bool {
        self.written_bytes == other.written_bytes
            && self.original_len == other.original_len
            && self.nul_terminated == other.nul_terminated
            && self.truncated_at_nul == other.truncated_at_nul
    }

    fn __repr__(&self) -> String {
        format!(
            "CStrWriteResult(written_bytes={}, nul_terminated={}, truncated_at_nul={}, original_len={}, was_truncated={})",
            self.written_bytes,
            if self.nul_terminated { "True" } else { "False" },
            if self.truncated_at_nul {
                "True"
            } else {
                "False"
            },
            self.original_len,
            if self.written_bytes < self.original_len {
                "True"
            } else {
                "False"
            }
        )
    }
}

/// Result of clamping UTF-8 input against a `\0`-to-U+FFFD sanitized byte budget.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct NulSanitizedClampResult {
    pub(crate) retained: RetainedText,
    pub(crate) end: usize,
    pub(crate) sanitized_len: usize,
    pub(crate) had_nul: bool,
    pub(crate) original_len: usize,
}

#[pymethods]
impl NulSanitizedClampResult {
    /// Raw UTF-8 prefix whose `\0`-to-U+FFFD sanitized output fits within the budget.
    #[getter]
    fn text(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        self.retained.to_py_str(py)
    }

    /// Raw UTF-8 byte boundary offset.
    #[getter]
    const fn end(&self) -> usize {
        self.end
    }

    /// Exact UTF-8 byte length after replacing each `\0` in `self.text` with U+FFFD (3 bytes).
    #[getter]
    const fn sanitized_len(&self) -> usize {
        self.sanitized_len
    }

    /// Whether `self.text` contains at least one `\0` that will be replaced.
    #[getter]
    const fn had_nul(&self) -> bool {
        self.had_nul
    }

    /// Original input length in UTF-8 bytes.
    #[getter]
    const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Whether clamping omitted any original input bytes.
    #[getter]
    const fn was_truncated(&self) -> bool {
        self.end < self.original_len
    }

    /// Number of original input bytes omitted.
    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len - self.end
    }

    /// Returns a zero-copy `memoryview` slice `buf[:self.end]` for a 1D byte buffer.
    fn slice<'py>(&self, py: Python<'py>, buf: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_buffer(py, buf, self.end)
    }

    fn __eq__(&self, py: Python<'_>, other: &Self) -> PyResult<bool> {
        Ok(self.end == other.end
            && self.sanitized_len == other.sanitized_len
            && self.had_nul == other.had_nul
            && self.original_len == other.original_len
            && self.retained.as_str(py)? == other.retained.as_str(py)?)
    }

    fn __repr__(&self) -> String {
        format!(
            "NulSanitizedClampResult(end={}, sanitized_len={}, had_nul={}, original_len={}, was_truncated={})",
            self.end,
            self.sanitized_len,
            if self.had_nul { "True" } else { "False" },
            self.original_len,
            if self.end < self.original_len {
                "True"
            } else {
                "False"
            }
        )
    }
}

/// Result of writing a `\0`-to-U+FFFD sanitized UTF-8 prefix into a caller buffer.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct NulSanitizedWriteResult {
    pub(crate) written_bytes: usize,
    pub(crate) raw_prefix_len: usize,
    pub(crate) original_len: usize,
    pub(crate) had_nul: bool,
    pub(crate) nul_terminated: bool,
}

#[pymethods]
impl NulSanitizedWriteResult {
    #[getter]
    const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    #[getter]
    const fn raw_prefix_len(&self) -> usize {
        self.raw_prefix_len
    }

    #[getter]
    const fn end(&self) -> usize {
        self.raw_prefix_len
    }

    #[getter]
    const fn original_len(&self) -> usize {
        self.original_len
    }

    #[getter]
    const fn had_nul(&self) -> bool {
        self.had_nul
    }

    #[getter]
    const fn nul_terminated(&self) -> bool {
        self.nul_terminated
    }

    #[getter]
    const fn was_truncated(&self) -> bool {
        self.raw_prefix_len < self.original_len
    }

    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len - self.raw_prefix_len
    }

    /// Returns a zero-copy `memoryview` of the written payload bytes `dst[:self.written_bytes]`.
    fn slice<'py>(&self, py: Python<'py>, dst: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_buffer(py, dst, self.written_bytes)
    }

    fn __eq__(&self, other: &Self) -> bool {
        self.written_bytes == other.written_bytes
            && self.raw_prefix_len == other.raw_prefix_len
            && self.original_len == other.original_len
            && self.had_nul == other.had_nul
            && self.nul_terminated == other.nul_terminated
    }

    fn __repr__(&self) -> String {
        format!(
            "NulSanitizedWriteResult(written_bytes={}, raw_prefix_len={}, had_nul={}, nul_terminated={}, original_len={}, was_truncated={})",
            self.written_bytes,
            self.raw_prefix_len,
            if self.had_nul { "True" } else { "False" },
            if self.nul_terminated { "True" } else { "False" },
            self.original_len,
            if self.raw_prefix_len < self.original_len {
                "True"
            } else {
                "False"
            }
        )
    }
}

/// Registers all result classes on the Python module.
pub fn register_results(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<ClampResult>()?;
    m.add_class::<EscapedClampResult>()?;
    m.add_class::<CsvClampResult>()?;
    m.add_class::<UrlClampResult>()?;
    m.add_class::<Utf16ClampResult>()?;
    m.add_class::<EscapedWriteResult>()?;
    m.add_class::<CsvWriteResult>()?;
    m.add_class::<UrlWriteResult>()?;
    m.add_class::<CStrWriteResult>()?;
    m.add_class::<NulSanitizedClampResult>()?;
    m.add_class::<NulSanitizedWriteResult>()?;
    Ok(())
}

//! Result objects with metadata-only `__repr__` and zero-copy buffer slicing.

use core::fmt::{self, Write as _};
use core::ops::Range;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::OnceLock;

use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyMemoryView, PySlice, PyString};
use strfence::markdown::MarkdownChunk as CoreMarkdownChunk;

use crate::error::{ReadError, utf8_error_to_py};
use crate::input::{copy_str, validate_1d_u8_buffer_for_slice};

/// Decodes valid UTF-8 into a new `str`, raising `MemoryError` where `PyString::new` panics.
pub(crate) fn new_py_str<'py>(py: Python<'py>, utf8: &[u8]) -> PyResult<Bound<'py, PyString>> {
    PyString::from_bytes(py, utf8).map_err(|err| match core::str::from_utf8(utf8) {
        Ok(_) => err,
        // CPython's `UnicodeDecodeError` would carry the payload in `.object`.
        Err(invalid) => utf8_error_to_py(py, invalid),
    })
}

/// Copies `raw` into a new `bytes`, raising `MemoryError` where `PyBytes::new` panics.
pub(crate) fn new_py_bytes<'py>(py: Python<'py>, raw: &[u8]) -> PyResult<Bound<'py, PyBytes>> {
    let len = ffi::Py_ssize_t::try_from(raw.len())
        .map_err(|_| pyo3::exceptions::PyOverflowError::new_err("length exceeds isize::MAX"))?;
    // SAFETY: `raw` is valid for `len` bytes, and the call returns a new `bytes` object or NULL
    // with an exception set.
    unsafe {
        let bytes = ffi::PyBytes_FromStringAndSize(raw.as_ptr().cast(), len);
        Ok(Bound::from_owned_ptr_or_err(py, bytes)?.cast_into_unchecked())
    }
}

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

    /// Keeps an uncut `py_str` itself only if it is exactly a `str`. A subclass instance can format
    /// as other text (an enum member as its name), and it can refer back to the result, a cycle
    /// that the garbage collector cannot see.
    pub fn from_py_str_slice(
        py: Python<'_>,
        py_str: Py<PyString>,
        s: &str,
        end: usize,
    ) -> Result<Self, ReadError> {
        if end == s.len() && py_str.bind(py).is_exact_instance_of::<PyString>() {
            Ok(Self::PyStr(py_str))
        } else {
            Ok(Self::from_owned_string(copy_str(&s[..end])?))
        }
    }

    /// Like [`from_py_str_slice`](Self::from_py_str_slice), copies from a subclass instance.
    pub fn from_py_bytes_slice(
        py: Python<'_>,
        py_bytes: Py<PyBytes>,
        end: usize,
    ) -> Result<Self, ReadError> {
        let slice = py_bytes.as_bytes(py);
        if (end > Self::BYTES_BORROW_THRESHOLD || (end == slice.len() && end > 0))
            && py_bytes.bind(py).is_exact_instance_of::<PyBytes>()
        {
            Ok(Self::BytesPrefix {
                bytes: py_bytes,
                end,
                cached: OnceLock::new(),
            })
        } else {
            // SAFETY: `end` was clamped from validated UTF-8 at a scalar boundary, and a `bytes`
            // object never changes.
            let prefix = unsafe { core::str::from_utf8_unchecked(&slice[..end]) };
            Ok(Self::from_owned_string(copy_str(prefix)?))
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
                let py_str = new_py_str(py, raw)?.unbind();
                let _ = cached.set(py_str.clone_ref(py));
                Ok(cached.get().map_or(py_str, |s| s.clone_ref(py)))
            }
            Self::Owned { text, cached } => {
                if let Some(s) = cached.get() {
                    return Ok(s.clone_ref(py));
                }
                let py_str = new_py_str(py, text.as_bytes())?.unbind();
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
                // SAFETY: `raw` is a scalar-bounded prefix of validated UTF-8 in a `bytes`
                // object, which never changes.
                Ok(unsafe { core::str::from_utf8_unchecked(raw) })
            }
            Self::Owned { text, .. } => Ok(text),
        }
    }
}

/// Hashes exactly the fields a result's `__eq__` compares, so equal results hash equal. The
/// `isize` is what PyO3 returns from `__hash__`; it remaps a `-1` result to `-2` itself.
fn hash_fields(fields: impl Hash) -> isize {
    let mut hasher = DefaultHasher::new();
    fields.hash(&mut hasher);
    hasher.finish() as isize
}

/// Slices `buf` from `0..end` as a zero-copy `memoryview` after validating buffer invariants.
fn slice_buffer<'py>(
    py: Python<'py>,
    buf: &Bound<'py, PyAny>,
    end: usize,
) -> PyResult<Bound<'py, PyAny>> {
    slice_range(py, buf, 0..end)
}

/// Slices `buf` like [`slice_buffer`], from any start. The range must not be reversed.
fn slice_range<'py>(
    py: Python<'py>,
    buf: &Bound<'py, PyAny>,
    range: Range<usize>,
) -> PyResult<Bound<'py, PyAny>> {
    validate_1d_u8_buffer_for_slice(py, buf, range.end)?;
    let mv = PyMemoryView::from(buf)?;
    let to_isize = |offset| {
        isize::try_from(offset)
            .map_err(|_| pyo3::exceptions::PyOverflowError::new_err("slice end exceeds isize::MAX"))
    };
    let py_slice = PySlice::new(py, to_isize(range.start)?, to_isize(range.end)?, 1);
    mv.get_item(py_slice)
}

/// Renders a Markdown piece or chunk into a `String` of `len` bytes, reporting a failed
/// allocation.
pub(crate) fn render(piece: &impl fmt::Display, len: usize) -> Result<String, ReadError> {
    let mut out = String::new();
    out.try_reserve_exact(len)
        .map_err(|_| ReadError::OutOfMemory)?;
    let _ = write!(out, "{piece}");
    Ok(out)
}

/// Result of clamping UTF-8 text or bytes to a byte, line, word, or NUL boundary.
///
/// `text` includes a suffix appended by a `StreamClamper`; `end`, `was_truncated`,
/// `dropped_bytes` and `slice(buf)` describe the retained input prefix alone.
#[derive(Debug)]
#[pyclass(frozen, module = "strfence._strfence")]
pub struct ClampResult {
    pub(crate) retained: RetainedText,
    pub(crate) end: usize,
    pub(crate) original_len: usize,
    pub(crate) suffix_applied: bool,
}

#[pymethods]
impl ClampResult {
    /// Retained UTF-8 prefix, including an appended truncation suffix, as a Python `str`.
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

    /// Whether a non-empty truncation suffix was appended to `.text`, which only a
    /// `StreamClamper` created with `suffix=` does.
    #[getter]
    const fn suffix_applied(&self) -> bool {
        self.suffix_applied
    }

    /// Returns a zero-copy `memoryview` slice `buf[:self.end]` for a 1D byte buffer.
    fn slice<'py>(&self, py: Python<'py>, buf: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_buffer(py, buf, self.end)
    }

    fn __eq__(&self, py: Python<'_>, other: &Self) -> PyResult<bool> {
        Ok(self.end == other.end
            && self.original_len == other.original_len
            && self.suffix_applied == other.suffix_applied
            && self.retained.as_str(py)? == other.retained.as_str(py)?)
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        Ok(hash_fields((
            self.end,
            self.original_len,
            self.suffix_applied,
            self.retained.as_str(py)?,
        )))
    }

    fn __repr__(&self) -> String {
        format!(
            "ClampResult(end={}, original_len={}, was_truncated={}, suffix_applied={})",
            self.end,
            self.original_len,
            if self.end < self.original_len {
                "True"
            } else {
                "False"
            },
            if self.suffix_applied { "True" } else { "False" }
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

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        Ok(hash_fields((
            self.end,
            self.escaped_len,
            self.original_len,
            self.retained.as_str(py)?,
        )))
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

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        Ok(hash_fields((
            self.end,
            self.encoded_len,
            self.needs_quoting,
            self.original_len,
            self.retained.as_str(py)?,
        )))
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

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        Ok(hash_fields((
            self.end,
            self.encoded_len,
            self.original_len,
            self.retained.as_str(py)?,
        )))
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

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        Ok(hash_fields((
            self.end,
            self.utf16_len,
            self.original_len,
            self.retained.as_str(py)?,
        )))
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

/// Result of clamping Markdown to a byte budget that covers the closing fence it may need.
///
/// `text` is the preview to show. `body`, `end`, `was_truncated`, `dropped_bytes` and
/// `slice(buf)` describe the retained input prefix alone.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct MarkdownClampResult {
    pub(crate) retained: RetainedText,
    /// The body and its closing fence, or `None` when the body is shown as it is.
    pub(crate) closed: Option<RetainedText>,
    pub(crate) end: usize,
    pub(crate) rendered_len: usize,
    pub(crate) original_len: usize,
}

impl MarkdownClampResult {
    fn rendered(&self) -> &RetainedText {
        self.closed.as_ref().unwrap_or(&self.retained)
    }
}

#[pymethods]
impl MarkdownClampResult {
    /// Rendered preview as a Python `str`: `.body` and the closing fence it needs, if any.
    #[getter]
    fn text(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        self.rendered().to_py_str(py)
    }

    /// Retained prefix of the input as a Python `str`.
    #[getter]
    fn body(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        self.retained.to_py_str(py)
    }

    /// Retained UTF-8 byte boundary offset.
    #[getter]
    const fn end(&self) -> usize {
        self.end
    }

    /// Length of `.text` in UTF-8 bytes, which is what the byte budget limits.
    #[getter]
    const fn rendered_len(&self) -> usize {
        self.rendered_len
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

    /// Whether `.text` adds a closing fence to `.body`.
    #[getter]
    const fn closes_fence(&self) -> bool {
        self.closed.is_some()
    }

    /// Returns a zero-copy `memoryview` slice `buf[:self.end]` for a 1D byte buffer.
    fn slice<'py>(&self, py: Python<'py>, buf: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_buffer(py, buf, self.end)
    }

    fn __eq__(&self, py: Python<'_>, other: &Self) -> PyResult<bool> {
        Ok(self.end == other.end
            && self.rendered_len == other.rendered_len
            && self.original_len == other.original_len
            && self.rendered().as_str(py)? == other.rendered().as_str(py)?)
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        Ok(hash_fields((
            self.end,
            self.rendered_len,
            self.original_len,
            self.rendered().as_str(py)?,
        )))
    }

    fn __str__(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        self.text(py)
    }

    fn __repr__(&self) -> String {
        format!(
            "MarkdownClampResult(end={}, rendered_len={}, original_len={}, was_truncated={}, closes_fence={})",
            self.end,
            self.rendered_len,
            self.original_len,
            if self.end < self.original_len {
                "True"
            } else {
                "False"
            },
            if self.closed.is_some() {
                "True"
            } else {
                "False"
            }
        )
    }
}

/// One piece of a Markdown document split by `chunk_markdown`.
///
/// `text` is the chunk to show. `body`, `start`, `end` and `slice(buf)` describe the part of the
/// input it carries, without the fences, list markers and `>` prefixes that `text` can add.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct MarkdownChunk {
    text: Py<PyString>,
    body: Py<PyString>,
    start: usize,
    end: usize,
    rendered_len: usize,
    reopens_fence: bool,
    closes_fence: bool,
}

impl MarkdownChunk {
    pub(crate) fn from_core(py: Python<'_>, chunk: &CoreMarkdownChunk<'_>) -> PyResult<Self> {
        let raw = chunk.body().as_bytes();
        let rendered_len = chunk.rendered_len();
        let body = new_py_str(py, raw)?.unbind();
        let text = if rendered_len == raw.len() {
            body.clone_ref(py)
        } else {
            let rendered = render(chunk, rendered_len).map_err(|err| err.into_py(py))?;
            new_py_str(py, rendered.as_bytes())?.unbind()
        };
        Ok(Self {
            text,
            body,
            start: chunk.offset(),
            end: chunk.offset() + raw.len(),
            rendered_len,
            reopens_fence: chunk.reopens_fence(),
            closes_fence: chunk.closes_fence(),
        })
    }
}

#[pymethods]
impl MarkdownChunk {
    /// Rendered chunk as a Python `str`: `.body` and what it needs to stand on its own.
    #[getter]
    fn text(&self, py: Python<'_>) -> Py<PyString> {
        self.text.clone_ref(py)
    }

    /// Part of the input in this chunk, as a Python `str`. Joining every body gives the input.
    #[getter]
    fn body(&self, py: Python<'_>) -> Py<PyString> {
        self.body.clone_ref(py)
    }

    /// UTF-8 byte offset in the input where `.body` starts.
    #[getter]
    const fn start(&self) -> usize {
        self.start
    }

    /// UTF-8 byte offset in the input where `.body` ends.
    #[getter]
    const fn end(&self) -> usize {
        self.end
    }

    /// Length of `.text` in UTF-8 bytes, which is what the chunk limit bounds.
    #[getter]
    const fn rendered_len(&self) -> usize {
        self.rendered_len
    }

    /// Whether `.text` reopens a code block that an earlier chunk closed.
    #[getter]
    const fn reopens_fence(&self) -> bool {
        self.reopens_fence
    }

    /// Whether `.text` adds a closing fence after `.body`.
    #[getter]
    const fn closes_fence(&self) -> bool {
        self.closes_fence
    }

    /// Returns a zero-copy `memoryview` slice `buf[self.start:self.end]` for a 1D byte buffer.
    fn slice<'py>(&self, py: Python<'py>, buf: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_range(py, buf, self.start..self.end)
    }

    fn __eq__(&self, py: Python<'_>, other: &Self) -> PyResult<bool> {
        Ok(self.start == other.start
            && self.end == other.end
            && self.rendered_len == other.rendered_len
            && self.reopens_fence == other.reopens_fence
            && self.closes_fence == other.closes_fence
            && self.body.to_str(py)? == other.body.to_str(py)?
            && self.text.to_str(py)? == other.text.to_str(py)?)
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        Ok(hash_fields((
            self.start,
            self.end,
            self.rendered_len,
            self.reopens_fence,
            self.closes_fence,
            self.body.to_str(py)?,
            self.text.to_str(py)?,
        )))
    }

    fn __str__(&self, py: Python<'_>) -> Py<PyString> {
        self.text(py)
    }

    fn __repr__(&self) -> String {
        format!(
            "MarkdownChunk(start={}, end={}, rendered_len={}, reopens_fence={}, closes_fence={})",
            self.start,
            self.end,
            self.rendered_len,
            if self.reopens_fence { "True" } else { "False" },
            if self.closes_fence { "True" } else { "False" }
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

    fn __hash__(&self) -> isize {
        hash_fields((self.written_bytes, self.raw_prefix_len, self.original_len))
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

    fn __hash__(&self) -> isize {
        hash_fields((
            self.written_bytes,
            self.raw_prefix_len,
            self.original_len,
            self.quoted,
        ))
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

    fn __hash__(&self) -> isize {
        hash_fields((self.written_bytes, self.raw_prefix_len, self.original_len))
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

/// Result of writing a NUL-terminated UTF-8 prefix, with an optional truncation suffix,
/// into a caller buffer.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct CStrWriteResult {
    pub(crate) written_bytes: usize,
    pub(crate) retained_prefix_bytes: usize,
    pub(crate) original_len: usize,
    pub(crate) nul_terminated: bool,
    pub(crate) truncated_at_nul: bool,
    pub(crate) suffix_applied: bool,
}

#[pymethods]
impl CStrWriteResult {
    /// Payload bytes written, including an applied truncation suffix but excluding the `\0`.
    #[getter]
    const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    /// Input bytes retained in the payload, excluding an applied truncation suffix.
    #[getter]
    const fn retained_prefix_bytes(&self) -> usize {
        self.retained_prefix_bytes
    }

    /// Alias of `.retained_prefix_bytes` (excludes an applied truncation suffix).
    #[getter]
    const fn end(&self) -> usize {
        self.retained_prefix_bytes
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
        self.retained_prefix_bytes < self.original_len
    }

    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len - self.retained_prefix_bytes
    }

    /// Whether a truncation suffix was appended after the retained prefix (never after a
    /// prefix that an interior `\0` stopped).
    #[getter]
    const fn suffix_applied(&self) -> bool {
        self.suffix_applied
    }

    /// Returns a zero-copy `memoryview` of the written payload bytes `dst[:self.written_bytes]`
    /// (including an applied truncation suffix).
    fn slice<'py>(&self, py: Python<'py>, dst: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        slice_buffer(py, dst, self.written_bytes)
    }

    fn __eq__(&self, other: &Self) -> bool {
        self.written_bytes == other.written_bytes
            && self.retained_prefix_bytes == other.retained_prefix_bytes
            && self.original_len == other.original_len
            && self.nul_terminated == other.nul_terminated
            && self.truncated_at_nul == other.truncated_at_nul
            && self.suffix_applied == other.suffix_applied
    }

    fn __hash__(&self) -> isize {
        hash_fields((
            self.written_bytes,
            self.retained_prefix_bytes,
            self.original_len,
            self.nul_terminated,
            self.truncated_at_nul,
            self.suffix_applied,
        ))
    }

    fn __repr__(&self) -> String {
        format!(
            "CStrWriteResult(written_bytes={}, retained_prefix_bytes={}, nul_terminated={}, truncated_at_nul={}, original_len={}, was_truncated={}, suffix_applied={})",
            self.written_bytes,
            self.retained_prefix_bytes,
            if self.nul_terminated { "True" } else { "False" },
            if self.truncated_at_nul {
                "True"
            } else {
                "False"
            },
            self.original_len,
            if self.retained_prefix_bytes < self.original_len {
                "True"
            } else {
                "False"
            },
            if self.suffix_applied { "True" } else { "False" }
        )
    }
}

/// Plan describing the longest NUL-free UTF-8 prefix of the input within a byte budget and
/// why it ended: an interior `\0` (`.stopped_at_nul` is `True`) or the byte cap.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct UntilNulPlan {
    pub(crate) retained: RetainedText,
    pub(crate) end: usize,
    pub(crate) original_len: usize,
    pub(crate) stopped_at_nul: bool,
}

#[pymethods]
impl UntilNulPlan {
    /// Retained NUL-free UTF-8 prefix as a Python `str`.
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

    /// Whether an interior `\0` stopped the prefix (the byte at `.end` is NUL, including one
    /// exactly at the byte cap). `False` when the byte cap or the end of the input ended it.
    #[getter]
    const fn stopped_at_nul(&self) -> bool {
        self.stopped_at_nul
    }

    /// Whether the `\0` or the byte cap omitted any input bytes.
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
            && self.stopped_at_nul == other.stopped_at_nul
            && self.retained.as_str(py)? == other.retained.as_str(py)?)
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        Ok(hash_fields((
            self.end,
            self.original_len,
            self.stopped_at_nul,
            self.retained.as_str(py)?,
        )))
    }

    fn __repr__(&self) -> String {
        format!(
            "UntilNulPlan(end={}, original_len={}, was_truncated={}, stopped_at_nul={})",
            self.end,
            self.original_len,
            if self.end < self.original_len {
                "True"
            } else {
                "False"
            },
            if self.stopped_at_nul { "True" } else { "False" }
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

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        Ok(hash_fields((
            self.end,
            self.sanitized_len,
            self.had_nul,
            self.original_len,
            self.retained.as_str(py)?,
        )))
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

    fn __hash__(&self) -> isize {
        hash_fields((
            self.written_bytes,
            self.raw_prefix_len,
            self.original_len,
            self.had_nul,
            self.nul_terminated,
        ))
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

/// Result of finalizing an incremental JSON-, URL-, or XML-encoded writer.
///
/// `text`, `bytes` and `written_bytes` include an appended truncation suffix;
/// `retained_raw_bytes`, `end`, `was_truncated` and `dropped_bytes` exclude it.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct EncodedWriteResult {
    pub(crate) retained: RetainedText,
    pub(crate) bytes: Py<PyBytes>,
    pub(crate) written_bytes: usize,
    pub(crate) retained_raw_bytes: usize,
    pub(crate) original_len: usize,
    pub(crate) was_truncated: bool,
    pub(crate) suffix_applied: bool,
}

impl EncodedWriteResult {
    /// Wraps the encoded `bytes` written into a finalized writer's buffer.
    pub fn from_encoded_bytes(
        py: Python<'_>,
        bytes: Bound<'_, PyBytes>,
        retained_raw_bytes: usize,
        original_len: usize,
        was_truncated: bool,
        suffix_applied: bool,
    ) -> Self {
        let written_bytes = bytes.as_bytes().len();
        let bytes = bytes.unbind();
        Self {
            retained: RetainedText::BytesPrefix {
                bytes: bytes.clone_ref(py),
                end: written_bytes,
                cached: OnceLock::new(),
            },
            bytes,
            written_bytes,
            retained_raw_bytes,
            original_len,
            was_truncated,
            suffix_applied,
        }
    }
}

#[pymethods]
impl EncodedWriteResult {
    /// Encoded UTF-8 output as a Python `str` (decoded lazily from `.bytes`).
    #[getter]
    fn text(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        self.retained.to_py_str(py)
    }

    /// Encoded output as an immutable `bytes` object, copied once by `finish()`.
    #[getter]
    fn bytes(&self, py: Python<'_>) -> Py<PyBytes> {
        self.bytes.clone_ref(py)
    }

    /// Encoded UTF-8 byte count, equal to `len(self.bytes)`.
    #[getter]
    const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    /// Number of raw unencoded input bytes represented by `.bytes` before any appended suffix.
    #[getter]
    const fn retained_raw_bytes(&self) -> usize {
        self.retained_raw_bytes
    }

    /// Alias of `.retained_raw_bytes`, matching the other `*WriteResult` types.
    #[getter]
    const fn end(&self) -> usize {
        self.retained_raw_bytes
    }

    /// Total raw unencoded bytes passed to the writer, including dropped bytes.
    #[getter]
    const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Whether any encoded scalar could not fit within the writer capacity.
    #[getter]
    const fn was_truncated(&self) -> bool {
        self.was_truncated
    }

    /// Raw unencoded input bytes omitted from `.bytes`.
    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len.saturating_sub(self.retained_raw_bytes)
    }

    /// Whether a non-empty truncation suffix was appended to `.bytes`.
    #[getter]
    const fn suffix_applied(&self) -> bool {
        self.suffix_applied
    }

    fn __eq__(&self, py: Python<'_>, other: &Self) -> bool {
        self.retained_raw_bytes == other.retained_raw_bytes
            && self.original_len == other.original_len
            && self.was_truncated == other.was_truncated
            && self.suffix_applied == other.suffix_applied
            && self.bytes.as_bytes(py) == other.bytes.as_bytes(py)
    }

    fn __hash__(&self, py: Python<'_>) -> isize {
        hash_fields((
            self.retained_raw_bytes,
            self.original_len,
            self.was_truncated,
            self.suffix_applied,
            self.bytes.as_bytes(py),
        ))
    }

    fn __repr__(&self) -> String {
        format!(
            "EncodedWriteResult(written_bytes={}, retained_raw_bytes={}, original_len={}, was_truncated={}, suffix_applied={})",
            self.written_bytes,
            self.retained_raw_bytes,
            self.original_len,
            if self.was_truncated { "True" } else { "False" },
            if self.suffix_applied { "True" } else { "False" }
        )
    }
}

/// Result of finalizing a `BoundedWriter` (bounded UTF-8 with optional truncation suffix).
#[pyclass(frozen, module = "strfence._strfence")]
pub struct BoundedWriteResult {
    pub(crate) retained: RetainedText,
    pub(crate) bytes: Py<PyBytes>,
    pub(crate) written_bytes: usize,
    pub(crate) retained_prefix_bytes: usize,
    pub(crate) original_len: usize,
    pub(crate) was_truncated: bool,
    pub(crate) suffix_applied: bool,
}

impl BoundedWriteResult {
    pub fn from_encoded_bytes(
        py: Python<'_>,
        bytes: Bound<'_, PyBytes>,
        retained_prefix_bytes: usize,
        original_len: usize,
        was_truncated: bool,
        suffix_applied: bool,
    ) -> Self {
        let written_bytes = bytes.as_bytes().len();
        let bytes = bytes.unbind();
        Self {
            retained: RetainedText::BytesPrefix {
                bytes: bytes.clone_ref(py),
                end: written_bytes,
                cached: OnceLock::new(),
            },
            bytes,
            written_bytes,
            retained_prefix_bytes,
            original_len,
            was_truncated,
            suffix_applied,
        }
    }
}

#[pymethods]
impl BoundedWriteResult {
    /// Finalized UTF-8 text, including any appended truncation suffix.
    #[getter]
    fn text(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        self.retained.to_py_str(py)
    }

    /// Finalized bytes (retained prefix plus any suffix) as an immutable `bytes` object.
    #[getter]
    fn bytes(&self, py: Python<'_>) -> Py<PyBytes> {
        self.bytes.clone_ref(py)
    }

    /// Total bytes written into the buffer, equal to `len(self.bytes)`.
    #[getter]
    const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    /// Original formatted input bytes retained before any appended suffix.
    #[getter]
    const fn retained_prefix_bytes(&self) -> usize {
        self.retained_prefix_bytes
    }

    /// Alias of `.retained_prefix_bytes`.
    #[getter]
    const fn end(&self) -> usize {
        self.retained_prefix_bytes
    }

    #[getter]
    const fn original_len(&self) -> usize {
        self.original_len
    }

    #[getter]
    const fn was_truncated(&self) -> bool {
        self.was_truncated
    }

    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len.saturating_sub(self.retained_prefix_bytes)
    }

    /// Whether a non-empty truncation suffix was appended to `.text`.
    #[getter]
    const fn suffix_applied(&self) -> bool {
        self.suffix_applied
    }

    fn __eq__(&self, py: Python<'_>, other: &Self) -> bool {
        self.retained_prefix_bytes == other.retained_prefix_bytes
            && self.original_len == other.original_len
            && self.was_truncated == other.was_truncated
            && self.suffix_applied == other.suffix_applied
            && self.bytes.as_bytes(py) == other.bytes.as_bytes(py)
    }

    fn __hash__(&self, py: Python<'_>) -> isize {
        hash_fields((
            self.retained_prefix_bytes,
            self.original_len,
            self.was_truncated,
            self.suffix_applied,
            self.bytes.as_bytes(py),
        ))
    }

    fn __repr__(&self) -> String {
        format!(
            "BoundedWriteResult(written_bytes={}, retained_prefix_bytes={}, original_len={}, was_truncated={}, suffix_applied={})",
            self.written_bytes,
            self.retained_prefix_bytes,
            self.original_len,
            if self.was_truncated { "True" } else { "False" },
            if self.suffix_applied { "True" } else { "False" }
        )
    }
}

/// Result of finalizing a `CStrWriter` (NUL-terminated C-FFI bounded writer).
#[pyclass(frozen, module = "strfence._strfence")]
pub struct BoundedCStrResult {
    pub(crate) retained: RetainedText,
    pub(crate) bytes: Py<PyBytes>,
    pub(crate) bytes_with_nul: Py<PyBytes>,
    pub(crate) written_bytes: usize,
    pub(crate) retained_raw_bytes: usize,
    pub(crate) original_len: usize,
    pub(crate) was_truncated: bool,
    pub(crate) nul_terminated: bool,
    pub(crate) had_nul: bool,
    pub(crate) suffix_applied: bool,
}

impl BoundedCStrResult {
    #[allow(clippy::too_many_arguments)]
    pub fn from_encoded_bytes(
        py: Python<'_>,
        bytes: Bound<'_, PyBytes>,
        bytes_with_nul: Bound<'_, PyBytes>,
        retained_raw_bytes: usize,
        original_len: usize,
        was_truncated: bool,
        nul_terminated: bool,
        had_nul: bool,
        suffix_applied: bool,
    ) -> Self {
        let written_bytes = bytes.as_bytes().len();
        let bytes = bytes.unbind();
        let bytes_with_nul = bytes_with_nul.unbind();
        Self {
            retained: RetainedText::BytesPrefix {
                bytes: bytes.clone_ref(py),
                end: written_bytes,
                cached: OnceLock::new(),
            },
            bytes,
            bytes_with_nul,
            written_bytes,
            retained_raw_bytes,
            original_len,
            was_truncated,
            nul_terminated,
            had_nul,
            suffix_applied,
        }
    }
}

#[pymethods]
impl BoundedCStrResult {
    /// Valid NUL-free UTF-8 payload excluding the trailing `\0` terminator and including an
    /// appended truncation suffix.
    #[getter]
    fn text(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        self.retained.to_py_str(py)
    }

    /// UTF-8 payload bytes without the trailing `\0` (including an appended suffix).
    #[getter]
    fn bytes(&self, py: Python<'_>) -> Py<PyBytes> {
        self.bytes.clone_ref(py)
    }

    /// Payload bytes including the trailing `\0`, or `b""` if the writer capacity was zero.
    #[getter]
    fn bytes_with_nul(&self, py: Python<'_>) -> Py<PyBytes> {
        self.bytes_with_nul.clone_ref(py)
    }

    /// Payload byte count excluding the trailing `\0`, including an appended suffix.
    #[getter]
    const fn written_bytes(&self) -> usize {
        self.written_bytes
    }

    /// Raw input bytes represented by the payload before any appended suffix.
    #[getter]
    const fn retained_raw_bytes(&self) -> usize {
        self.retained_raw_bytes
    }

    /// Alias of `.retained_raw_bytes` (excludes an appended suffix).
    #[getter]
    const fn end(&self) -> usize {
        self.retained_raw_bytes
    }

    #[getter]
    const fn original_len(&self) -> usize {
        self.original_len
    }

    #[getter]
    const fn was_truncated(&self) -> bool {
        self.was_truncated
    }

    /// Raw input bytes omitted from the payload; an appended suffix is not counted.
    #[getter]
    const fn dropped_bytes(&self) -> usize {
        self.original_len.saturating_sub(self.retained_raw_bytes)
    }

    /// Whether a trailing `\0` terminator was written (`False` only for a zero-capacity writer).
    #[getter]
    const fn nul_terminated(&self) -> bool {
        self.nul_terminated
    }

    /// Whether an interior `\0` stopped the output in `until_nul` mode, or, in `nul_sanitized`
    /// mode, whether the retained output contains a `\0` replaced with U+FFFD. Making room for
    /// a suffix can drop the only replaced `\0`, and this is then `False`.
    #[getter]
    const fn had_nul(&self) -> bool {
        self.had_nul
    }

    /// Whether a non-empty truncation suffix was appended to `.text` before the `\0`, which
    /// happens only when the payload capacity (never an interior `\0` stop) truncated the
    /// input and the suffix fits the payload capacity.
    #[getter]
    const fn suffix_applied(&self) -> bool {
        self.suffix_applied
    }

    fn __eq__(&self, py: Python<'_>, other: &Self) -> bool {
        self.retained_raw_bytes == other.retained_raw_bytes
            && self.original_len == other.original_len
            && self.was_truncated == other.was_truncated
            && self.nul_terminated == other.nul_terminated
            && self.had_nul == other.had_nul
            && self.suffix_applied == other.suffix_applied
            && self.bytes_with_nul.as_bytes(py) == other.bytes_with_nul.as_bytes(py)
    }

    fn __hash__(&self, py: Python<'_>) -> isize {
        hash_fields((
            self.retained_raw_bytes,
            self.original_len,
            self.was_truncated,
            self.nul_terminated,
            self.had_nul,
            self.suffix_applied,
            self.bytes_with_nul.as_bytes(py),
        ))
    }

    fn __repr__(&self) -> String {
        format!(
            "BoundedCStrResult(written_bytes={}, retained_raw_bytes={}, original_len={}, was_truncated={}, nul_terminated={}, had_nul={}, suffix_applied={})",
            self.written_bytes,
            self.retained_raw_bytes,
            self.original_len,
            if self.was_truncated { "True" } else { "False" },
            if self.nul_terminated { "True" } else { "False" },
            if self.had_nul { "True" } else { "False" },
            if self.suffix_applied { "True" } else { "False" }
        )
    }
}

/// Owned result produced by `strfence.io.clamp_reader`.
#[pyclass(frozen, module = "strfence._strfence")]
pub struct OwnedStreamClamp {
    pub(crate) text: Box<str>,
    pub(crate) original_len: u64,
}

#[pymethods]
impl OwnedStreamClamp {
    /// Retained UTF-8 prefix of the stream.
    #[getter]
    fn text(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        Ok(new_py_str(py, self.text.as_bytes())?.unbind())
    }

    /// Total byte length of the validated stream.
    #[getter]
    const fn original_len(&self) -> u64 {
        self.original_len
    }

    /// Whether clamping removed any bytes from the stream.
    #[getter]
    const fn was_truncated(&self) -> bool {
        (self.text.len() as u64) < self.original_len
    }

    /// Stream bytes omitted from the retained prefix.
    #[getter]
    const fn dropped_bytes(&self) -> u64 {
        self.original_len - (self.text.len() as u64)
    }

    fn __eq__(&self, other: &Self) -> bool {
        self.text == other.text && self.original_len == other.original_len
    }

    fn __hash__(&self) -> isize {
        hash_fields((&self.text, self.original_len))
    }

    fn __str__(&self) -> String {
        self.text.to_string()
    }

    fn __repr__(&self) -> String {
        format!(
            "OwnedStreamClamp(retained_bytes={}, original_len={}, was_truncated={})",
            self.text.len(),
            self.original_len,
            if (self.text.len() as u64) < self.original_len {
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
    m.add_class::<MarkdownClampResult>()?;
    m.add_class::<MarkdownChunk>()?;
    m.add_class::<EscapedWriteResult>()?;
    m.add_class::<CsvWriteResult>()?;
    m.add_class::<UrlWriteResult>()?;
    m.add_class::<CStrWriteResult>()?;
    m.add_class::<UntilNulPlan>()?;
    m.add_class::<NulSanitizedClampResult>()?;
    m.add_class::<NulSanitizedWriteResult>()?;
    m.add_class::<EncodedWriteResult>()?;
    m.add_class::<BoundedWriteResult>()?;
    m.add_class::<BoundedCStrResult>()?;
    m.add_class::<OwnedStreamClamp>()?;
    Ok(())
}

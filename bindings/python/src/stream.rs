//! Pull-based streaming classes and lossless chunk iterators.

use core::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind, set_hook, take_hook};
use std::sync::Once;

use pyo3::exceptions::{PyBufferError, PyMemoryError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyList, PyString};
use pyo3::{PyTraverseError, PyVisit};
use strfence::markdown::{MarkdownChunks, chunk_str_markdown, chunk_utf8_markdown};
use strfence::stream::{StreamChunkError, clamp_prefix_end};

use crate::error::{
    BufferTooSmallError, StreamFinishedError, chunk_error_to_py, markdown_chunk_error_to_py,
    stream_chunk_error_to_py, stream_utf8_error_to_py, utf8_error_to_py,
};
use crate::input::{
    SendBytes, SharedBytes, copy_bytes_like, copy_str, detach_for, extract_py_str_view,
    extract_suffix, keep_validated, with_export, with_read_bytes, with_read_bytes_disjoint,
};
use crate::results::{ClampResult, MarkdownChunk, RetainedText, new_py_bytes, new_py_str};
use crate::scratch::{ChunkStorage, Stable};

/// Output element type selected per call for chunk iterators and stream chunkers.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ChunkOutput {
    Text,
    Bytes,
}

impl ChunkOutput {
    /// Parses the `output` keyword (`"str"` or `"bytes"`).
    pub fn parse(output: &str) -> PyResult<Self> {
        match output {
            "str" => Ok(Self::Text),
            "bytes" => Ok(Self::Bytes),
            other => Err(PyValueError::new_err(format!(
                "output must be 'str' or 'bytes', got '{other}'"
            ))),
        }
    }

    /// Copies one validated UTF-8 chunk into a new Python `str` or `bytes` object.
    fn build(self, py: Python<'_>, raw: &[u8]) -> PyResult<Py<PyAny>> {
        Ok(match self {
            Self::Text => new_py_str(py, raw)?.unbind().into_any(),
            Self::Bytes => new_py_bytes(py, raw)?.unbind().into_any(),
        })
    }
}

/// Builds a Python list of `str` or `bytes` chunks from the chunks collected while the GIL was
/// released.
pub fn chunks_to_pylist(
    py: Python<'_>,
    chunks: Vec<String>,
    output: ChunkOutput,
) -> PyResult<Bound<'_, PyList>> {
    let list = PyList::empty(py);
    for chunk in chunks {
        list.append(output.build(py, chunk.as_bytes())?)?;
    }
    Ok(list)
}

/// Storage backing a complete-input chunk iterator.
enum ChunkBacking {
    PyStr {
        keep: Py<PyString>,
        offset: usize,
        limit: usize,
        len: usize,
    },
    PyBytes {
        keep: Py<PyBytes>,
        offset: usize,
        limit: usize,
        len: usize,
    },
    Owned {
        text: Box<str>,
        offset: usize,
        limit: usize,
    },
}

/// Shared lossless chunking cursor over a complete input.
pub struct ChunkCore {
    backing: ChunkBacking,
}

impl ChunkCore {
    pub fn from_input(py: Python<'_>, data: &Bound<'_, PyAny>, max_bytes: usize) -> PyResult<Self> {
        if let Ok(py_str) = data.cast::<PyString>() {
            let (keep, view, _is_ascii) = extract_py_str_view(py, py_str)?;
            // SAFETY: `keep` stays alive across `py.detach` and in `ChunkBacking::PyStr`.
            let len = unsafe { view.as_str() }.len();
            let validate = detach_for(py, view.len(), move || {
                // SAFETY: `keep` stays alive until after `py.detach` returns.
                let slice = unsafe { view.as_str() };
                strfence::chunk_str(slice, max_bytes).map(|_| ())
            });
            validate.map_err(|err| chunk_error_to_py(py, err))?;
            if !py_str.is_exact_instance_of::<PyString>() {
                // SAFETY: `keep` is still alive and its UTF-8 buffer is immutable.
                return Self::from_copy(py, unsafe { view.as_str() }, max_bytes);
            }
            return Ok(Self {
                backing: ChunkBacking::PyStr {
                    keep,
                    offset: 0,
                    limit: max_bytes,
                    len,
                },
            });
        }

        if let Ok(py_bytes) = data.cast::<PyBytes>() {
            let keep = py_bytes.clone().unbind();
            let raw = keep.as_bytes(py);
            let len = raw.len();
            let view = SendBytes::from_slice(raw);
            let validate = detach_for(py, view.len(), move || {
                // SAFETY: `keep` stays alive until after `py.detach` returns.
                let bytes = unsafe { view.as_bytes() };
                strfence::chunk_utf8(bytes, max_bytes).map(|_| ())
            });
            validate.map_err(|err| chunk_error_to_py(py, err))?;
            if !py_bytes.is_exact_instance_of::<PyBytes>() {
                // SAFETY: `chunk_utf8` validated all of `raw`, which never changes.
                let text = unsafe { core::str::from_utf8_unchecked(raw) };
                return Self::from_copy(py, text, max_bytes);
            }
            return Ok(Self {
                backing: ChunkBacking::PyBytes {
                    keep,
                    offset: 0,
                    limit: max_bytes,
                    len,
                },
            });
        }

        // The iterator outlives this call, so it keeps its own copy of any other exporter.
        let text = with_export(py, data, None, usize::MAX, |bytes, _| {
            if let Err(err) = strfence::chunk_utf8(&bytes, max_bytes) {
                return Ok(Err(err));
            }
            let len = bytes.len();
            // SAFETY: `chunk_utf8` validated all of `bytes`.
            Ok(Ok(unsafe { keep_validated(bytes, len) }?))
        })?
        .map_err(|err| chunk_error_to_py(py, err))?;
        Ok(Self {
            backing: ChunkBacking::Owned {
                text: text.into_boxed_str(),
                offset: 0,
                limit: max_bytes,
            },
        })
    }

    /// Copies the text of a `str` or `bytes` subclass instance. That object can refer back to the
    /// iterator, and the garbage collector could not see the cycle if the iterator kept it.
    fn from_copy(py: Python<'_>, text: &str, limit: usize) -> PyResult<Self> {
        let text = copy_str(text).map_err(|err| err.into_py(py))?;
        Ok(Self {
            backing: ChunkBacking::Owned {
                text: text.into_boxed_str(),
                offset: 0,
                limit,
            },
        })
    }

    fn remaining_bytes(&self) -> usize {
        match &self.backing {
            ChunkBacking::PyStr { offset, len, .. } | ChunkBacking::PyBytes { offset, len, .. } => {
                len - offset
            }
            ChunkBacking::Owned { text, offset, .. } => text.len() - offset,
        }
    }

    const fn limit(&self) -> usize {
        match &self.backing {
            ChunkBacking::PyStr { limit, .. }
            | ChunkBacking::PyBytes { limit, .. }
            | ChunkBacking::Owned { limit, .. } => *limit,
        }
    }

    /// Yields the next lossless chunk (`str` or `bytes`), or `None` once exhausted.
    fn next(&mut self, py: Python<'_>, output: ChunkOutput) -> PyResult<Option<Py<PyAny>>> {
        match &mut self.backing {
            ChunkBacking::PyStr {
                keep,
                offset,
                limit,
                len,
            } => {
                if *offset >= *len {
                    return Ok(None);
                }
                let s = keep.to_str(py)?;
                let rest = &s[*offset..];
                let end = strfence::floor_char_boundary(rest, *limit);
                let out = output.build(py, &rest.as_bytes()[..end])?;
                *offset += end;
                Ok(Some(out))
            }
            ChunkBacking::PyBytes {
                keep,
                offset,
                limit,
                len,
            } => {
                if *offset >= *len {
                    return Ok(None);
                }
                let raw = keep.as_bytes(py);
                let rest = &raw[*offset..];
                let end = strfence::floor_char_boundary_utf8(rest, *limit);
                let out = output.build(py, &rest[..end])?;
                *offset += end;
                Ok(Some(out))
            }
            ChunkBacking::Owned {
                text,
                offset,
                limit,
            } => {
                if *offset >= text.len() {
                    return Ok(None);
                }
                let rest = &text[*offset..];
                let end = strfence::floor_char_boundary(rest, *limit);
                let out = output.build(py, &rest.as_bytes()[..end])?;
                *offset += end;
                Ok(Some(out))
            }
        }
    }

    fn repr(&self, class: &str) -> String {
        format!(
            "{}(remaining_bytes={}, limit={})",
            class,
            self.remaining_bytes(),
            self.limit()
        )
    }
}

/// Lossless iterator producing consecutive UTF-8 `str` chunks within `max_bytes`.
#[pyclass(module = "strfence._strfence")]
pub struct ChunkIterator {
    pub(crate) core: ChunkCore,
}

#[pymethods]
impl ChunkIterator {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        self.core.next(py, ChunkOutput::Text)
    }

    fn __repr__(&self) -> String {
        self.core.repr("ChunkIterator")
    }
}

/// Lossless iterator producing consecutive `bytes` chunks within `max_bytes`.
#[pyclass(module = "strfence._strfence")]
pub struct BytesChunkIterator {
    pub(crate) core: ChunkCore,
}

#[pymethods]
impl BytesChunkIterator {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        self.core.next(py, ChunkOutput::Bytes)
    }

    fn __repr__(&self) -> String {
        self.core.repr("BytesChunkIterator")
    }
}

/// What holds the text that a `MarkdownChunkIterator` borrows.
#[allow(dead_code)] // Never read, only held.
enum MarkdownInput {
    /// A `str` or `bytes`, which is not copied.
    Object(Py<PyAny>),
    /// A private copy of any other exporter, or of a subclass instance: as in
    /// [`ChunkCore::from_copy`], that object could refer back to the iterator.
    Copy(Stable<[u8]>),
}

impl MarkdownInput {
    /// Holds `bytes`, and returns a view that is valid for as long as the result is.
    fn own(bytes: Vec<u8>) -> (Self, SendBytes) {
        let copy = Stable::new(bytes.into_boxed_slice());
        // SAFETY: The caller uses the view only while it holds the copy.
        let view = SendBytes::from_slice(unsafe { copy.borrow() });
        (Self::Copy(copy), view)
    }
}

/// Lossless iterator producing the consecutive `MarkdownChunk`s of a document.
#[pyclass(module = "strfence._strfence")]
pub struct MarkdownChunkIterator {
    // Declared first: fields drop in order, so the borrow ends before the input is released.
    chunks: MarkdownChunks<'static>,
    _input: MarkdownInput,
    remaining_bytes: usize,
    limit: usize,
}

impl MarkdownChunkIterator {
    pub fn from_input(py: Python<'_>, data: &Bound<'_, PyAny>, max_bytes: usize) -> PyResult<Self> {
        let is_str = data.is_instance_of::<PyString>();
        let (input, view) = if let Ok(py_str) = data.cast::<PyString>() {
            let (keep, view, _is_ascii) = extract_py_str_view(py, py_str)?;
            if py_str.is_exact_instance_of::<PyString>() {
                (MarkdownInput::Object(keep.into_any()), view)
            } else {
                // SAFETY: `keep` is still alive and its UTF-8 buffer is immutable.
                let text = copy_str(unsafe { view.as_str() }).map_err(|err| err.into_py(py))?;
                MarkdownInput::own(text.into_bytes())
            }
        } else if let Ok(py_bytes) = data.cast_exact::<PyBytes>() {
            let view = SendBytes::from_slice(py_bytes.as_bytes());
            (MarkdownInput::Object(data.clone().unbind()), view)
        } else {
            MarkdownInput::own(copy_bytes_like(py, data)?)
        };
        let chunks = detach_for(py, view.len(), move || {
            // SAFETY: `input` keeps these bytes alive and unchanged, here and in the
            // iterator, which drops the borrow first.
            let bytes: &'static [u8] = unsafe { &*core::ptr::from_ref(view.as_bytes()) };
            if is_str {
                // SAFETY: These are the UTF-8 bytes of a `str`.
                let text = unsafe { core::str::from_utf8_unchecked(bytes) };
                chunk_str_markdown(text, max_bytes)
            } else {
                chunk_utf8_markdown(bytes, max_bytes)
            }
        })
        .map_err(|err| markdown_chunk_error_to_py(py, err))?;
        Ok(Self {
            chunks,
            _input: input,
            remaining_bytes: view.len(),
            limit: max_bytes,
        })
    }
}

#[pymethods]
impl MarkdownChunkIterator {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<Py<MarkdownChunk>>> {
        // Advance a copy, so that a `MemoryError` below cannot lose a chunk.
        let mut chunks = self.chunks.clone();
        let Some(chunk) = chunks.next() else {
            return Ok(None);
        };
        let out = Py::new(py, MarkdownChunk::from_core(py, &chunk)?)?;
        self.remaining_bytes -= chunk.body().len();
        self.chunks = chunks;
        Ok(Some(out))
    }

    fn __repr__(&self) -> String {
        format!(
            "MarkdownChunkIterator(remaining_bytes={}, limit={})",
            self.remaining_bytes, self.limit
        )
    }
}

/// Fail-closed incremental UTF-8 validator across arbitrary byte stream splits.
#[pyclass(module = "strfence._strfence")]
pub struct Utf8StreamValidator {
    inner: strfence::stream::Utf8StreamValidator,
    latched_error: Option<strfence::stream::StreamUtf8Error>,
    finished: bool,
}

#[pymethods]
impl Utf8StreamValidator {
    #[new]
    const fn new() -> Self {
        Self {
            inner: strfence::stream::Utf8StreamValidator::new(),
            latched_error: None,
            finished: false,
        }
    }

    /// Total accepted bytes so far, including any pending partial scalar.
    #[getter]
    const fn total_bytes(&self) -> u64 {
        self.inner.total_bytes()
    }

    /// Validates the next byte chunk; raises `StrfenceUtf8Error` immediately on invalid bytes.
    fn push(&mut self, py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<()> {
        if let Some(err) = self.latched_error {
            return Err(stream_utf8_error_to_py(py, err, None));
        }
        if self.finished {
            return Err(StreamFinishedError::new_err((
                "stream has already finished",
            )));
        }
        let validator = &mut self.inner;
        let res = with_read_bytes(py, data, |bytes| validator.push(bytes))?;
        if let Err(err) = res {
            self.latched_error = Some(err);
            return Err(stream_utf8_error_to_py(py, err, None));
        }
        Ok(())
    }

    /// Finalizes the stream, rejecting any trailing incomplete UTF-8 sequence.
    fn finish(&mut self, py: Python<'_>) -> PyResult<u64> {
        if let Some(err) = self.latched_error {
            return Err(stream_utf8_error_to_py(py, err, None));
        }
        if self.finished {
            return Err(StreamFinishedError::new_err((
                "stream has already finished",
            )));
        }
        match self.inner.clone().finish() {
            Ok(total) => {
                self.finished = true;
                Ok(total)
            }
            Err(err) => {
                self.latched_error = Some(err);
                Err(stream_utf8_error_to_py(py, err, None))
            }
        }
    }

    fn __repr__(&self) -> String {
        let state = if self.latched_error.is_some() {
            "failed"
        } else if self.finished {
            "finished"
        } else {
            "open"
        };
        format!(
            "Utf8StreamValidator(total_bytes={}, state='{}')",
            self.inner.total_bytes(),
            state
        )
    }
}

/// Fail-closed streaming UTF-8 validator and prefix clamper with `O(max_bytes)` memory and an
/// optional truncation suffix.
#[pyclass(module = "strfence._strfence")]
pub struct StreamClamper {
    validator: strfence::stream::Utf8StreamValidator,
    prefix: Vec<u8>,
    max_bytes: usize,
    suffix: Box<str>,
    first_dropped_byte: Option<u8>,
    latched_error: Option<strfence::stream::StreamUtf8Error>,
    finished: bool,
}

#[pymethods]
impl StreamClamper {
    /// Creates a clamper retaining at most `max_bytes` leading bytes of the stream.
    ///
    /// `suffix` is appended verbatim to the result's `text` only when the stream is longer than
    /// `max_bytes`, and only then is room reserved for it. A suffix longer than `max_bytes` is
    /// never appended, and a truncated stream then retains nothing.
    #[new]
    #[pyo3(
        signature = (max_bytes, suffix = Box::default()),
        text_signature = "(max_bytes, suffix='')"
    )]
    fn new(max_bytes: usize, #[pyo3(from_py_with = extract_suffix)] suffix: Box<str>) -> Self {
        Self {
            validator: strfence::stream::Utf8StreamValidator::new(),
            prefix: Vec::new(),
            max_bytes,
            suffix,
            first_dropped_byte: None,
            latched_error: None,
            finished: false,
        }
    }

    #[getter]
    const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// The configured truncation suffix (appended only when the stream exceeds `max_bytes`).
    #[getter]
    fn suffix(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        Ok(new_py_str(py, self.suffix.as_bytes())?.unbind())
    }

    #[getter]
    const fn total_bytes(&self) -> u64 {
        self.validator.total_bytes()
    }

    /// Validates `data` and captures leading bytes fitting within `max_bytes`.
    fn push(&mut self, py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<()> {
        if let Some(err) = self.latched_error {
            return Err(stream_utf8_error_to_py(py, err, None));
        }
        if self.finished {
            return Err(StreamFinishedError::new_err((
                "stream has already finished",
            )));
        }

        let validator = &mut self.validator;
        let prefix = &mut self.prefix;
        let max_bytes = self.max_bytes;
        let first_dropped = &mut self.first_dropped_byte;

        let res = with_read_bytes(py, data, move |chunk| -> Result<(), PushFailure> {
            let take = chunk.len().min(max_bytes.saturating_sub(prefix.len()));
            // Reserve first: a push that runs out of memory must not count the chunk.
            prefix
                .try_reserve(take)
                .map_err(|_| PushFailure::OutOfMemory)?;
            validator.push(chunk).map_err(PushFailure::Utf8)?;
            prefix.extend_from_slice(&chunk[..take]);
            if first_dropped.is_none() {
                *first_dropped = chunk.get(take).copied();
            }
            Ok(())
        })?;

        match res {
            Ok(()) => Ok(()),
            Err(PushFailure::Utf8(err)) => {
                self.latched_error = Some(err);
                Err(stream_utf8_error_to_py(py, err, None))
            }
            Err(PushFailure::OutOfMemory) => Err(PyMemoryError::new_err(
                "failed to reserve memory for stream prefix",
            )),
        }
    }

    /// Finalizes validation and returns a `ClampResult` for the retained prefix.
    ///
    /// Its `text` includes an appended suffix, which `suffix_applied` reports; `end`,
    /// `dropped_bytes`, `was_truncated` and `slice(buf)` describe the retained prefix alone.
    fn finish(&mut self, py: Python<'_>) -> PyResult<Py<ClampResult>> {
        if let Some(err) = self.latched_error {
            return Err(stream_utf8_error_to_py(py, err, None));
        }
        if self.finished {
            return Err(StreamFinishedError::new_err((
                "stream has already finished",
            )));
        }

        let total_bytes = match self.validator.clone().finish() {
            Ok(total) => total,
            Err(err) => {
                self.latched_error = Some(err);
                return Err(stream_utf8_error_to_py(py, err, None));
            }
        };

        let mut end = clamp_prefix_end(&self.prefix, self.prefix.len(), self.first_dropped_byte);
        let mut suffix = "";
        if (end as u64) < total_bytes {
            // Like the core's `StreamClamper`, give up the suffix's room even if it cannot fit.
            let room = self.max_bytes.saturating_sub(self.suffix.len());
            end = strfence::floor_char_boundary_utf8(&self.prefix[..end], room);
            if self.suffix.len() <= self.max_bytes {
                suffix = &self.suffix;
            }
        }

        let retained = match core::str::from_utf8(&self.prefix[..end]) {
            Ok(text) => text,
            Err(err) => return Err(utf8_error_to_py(py, err)),
        };
        let mut text = String::new();
        text.try_reserve_exact(end + suffix.len())
            .map_err(|_| PyMemoryError::new_err("failed to allocate the clamped text"))?;
        text.push_str(retained);
        text.push_str(suffix);
        let original_len = usize::try_from(total_bytes).map_err(|_| {
            pyo3::exceptions::PyOverflowError::new_err("stream length exceeds usize::MAX")
        })?;
        let result = ClampResult {
            retained: RetainedText::copy(py, &text)?,
            end,
            original_len,
            suffix_applied: !suffix.is_empty(),
        };
        // Last, so that a call that ran out of memory can be repeated.
        let result = Py::new(py, result)?;
        self.finished = true;
        Ok(result)
    }

    fn __repr__(&self) -> String {
        let state = if self.latched_error.is_some() {
            "failed"
        } else if self.finished {
            "finished"
        } else {
            "open"
        };
        format!(
            "StreamClamper(max_bytes={}, buffered_bytes={}, total_bytes={}, state='{}')",
            self.max_bytes,
            self.prefix.len(),
            self.validator.total_bytes(),
            state
        )
    }
}

enum PushFailure {
    Utf8(strfence::stream::StreamUtf8Error),
    OutOfMemory,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ChunkerState {
    Open,
    Failed,
    Finished,
}

impl ChunkerState {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Failed => "failed",
            Self::Finished => "finished",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ChunkerOp {
    Push,
    Flush,
    Finish,
}

/// What one chunker operation produced.
pub(crate) struct ChunkerStep {
    /// Chunks completed before the operation ended, even if it failed.
    pub(crate) chunks: Vec<String>,
    /// Input bytes consumed, or the core error.
    pub(crate) result: Result<usize, StreamChunkError>,
}

/// Why a chunker lost buffered text. It can only report that from then on.
#[derive(Clone, Copy)]
enum ChunkerFault {
    /// The lent `bytearray` no longer holds the characters that were buffered in it.
    ScratchModified,
    OutOfMemory,
}

impl ChunkerFault {
    fn to_py(self) -> PyErr {
        match self {
            Self::ScratchModified => PyBufferError::new_err(
                "the lent buffer was modified while the chunker was using it as scratch",
            ),
            Self::OutOfMemory => PyMemoryError::new_err("failed to allocate a chunk"),
        }
    }
}

/// A core chunker together with the scratch it borrows.
struct LiveChunker {
    // Declared first: fields drop in order, so the borrow ends before the storage is released.
    chunker: strfence::stream::StreamChunker<'static>,
    storage: ChunkStorage,
}

/// The chunker behind `StreamChunker` and `ChunkWriter`, with their shared bookkeeping.
///
/// Python code can write a lent `bytearray` at any time, although the contract forbids it. Text
/// buffered there is therefore not trusted: every chunk is copied out before it is validated, and
/// a chunk that is no longer UTF-8 ends the chunker with a `BufferError`.
pub(crate) struct ChunkerCore {
    /// `None` once the garbage collector has cleared the owner.
    live: Option<LiveChunker>,
    fault: Option<ChunkerFault>,
    max_bytes: usize,
    total_bytes: u64,
    state: ChunkerState,
}

impl ChunkerCore {
    pub(crate) fn new(
        py: Python<'_>,
        max_bytes: usize,
        buffer: Option<&Bound<'_, PyAny>>,
        what: &str,
    ) -> PyResult<Self> {
        if max_bytes < 4 {
            let msg = format!("live UTF-8 chunking requires at least 4 bytes, got {max_bytes}");
            let err = BufferTooSmallError::new_err((msg,));
            let _ = err.value(py).setattr("provided", max_bytes);
            return Err(err);
        }
        // SAFETY: `LiveChunker` drops the chunker before the storage it borrows from.
        let (scratch, storage) = unsafe { ChunkStorage::acquire(py, max_bytes, buffer, what) }?;
        let chunker = strfence::stream::StreamChunker::new(scratch)
            .map_err(|err| stream_chunk_error_to_py(py, err, None))?;
        Ok(Self {
            live: Some(LiveChunker { chunker, storage }),
            fault: None,
            max_bytes,
            total_bytes: 0,
            state: ChunkerState::Open,
        })
    }

    pub(crate) const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub(crate) const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub(crate) const fn state(&self) -> ChunkerState {
        self.state
    }

    /// Marks the stream as failed for a reason outside the chunker.
    pub(crate) const fn mark_failed(&mut self) {
        self.state = ChunkerState::Failed;
    }

    pub(crate) fn borrows_buffer(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|live| live.storage.lent_range().is_some())
    }

    pub(crate) fn buffer_kind(&self) -> &'static str {
        if self.borrows_buffer() {
            "borrowed"
        } else {
            "owned"
        }
    }

    /// Runs one operation with the GIL released. `input` is for [`ChunkerOp::Push`]; input
    /// overlapping lent scratch is refused with `BufferError` before the operation runs.
    pub(crate) fn run(
        &mut self,
        py: Python<'_>,
        input: Option<&Bound<'_, PyAny>>,
        op: ChunkerOp,
    ) -> PyResult<ChunkerStep> {
        if let Some(fault) = self.fault {
            return Err(fault.to_py());
        }
        let Some(live) = self.live.as_mut() else {
            return Err(stream_chunk_error_to_py(
                py,
                StreamChunkError::Finished,
                None,
            ));
        };
        let scratch = live.storage.lent_range();
        let chunker = &mut live.chunker;
        let mut step = move |bytes: &[u8]| run_step(chunker, bytes, op, scratch.is_some());
        let outcome = match input {
            Some(data) => with_read_bytes_disjoint(py, data, scratch, step)?,
            None => detach_for(py, self.max_bytes, || step(&[])),
        };
        let step = outcome.map_err(|fault| self.latch(fault))?;
        self.record(op, &step.result);
        Ok(step)
    }

    /// Returns any valid undelivered text once after a failure, or `None`.
    pub(crate) fn recover(&mut self) -> PyResult<Option<String>> {
        if let Some(fault) = self.fault {
            return Err(fault.to_py());
        }
        let Some(live) = self.live.as_mut() else {
            return Ok(None);
        };
        let lent = live.storage.lent_range().is_some();
        let chunker = &mut live.chunker;
        guard_scratch(lent, || {
            chunker
                .recover()
                .map(|part| own_chunk(part, lent))
                .transpose()
        })
        .map_err(|fault| self.latch(fault))
    }

    /// Fails the stream because text that left the chunker never reached Python. A caller that
    /// handles the error could otherwise go on without noticing the gap.
    pub(crate) fn lose_output(&mut self, err: PyErr) -> PyErr {
        self.latch(ChunkerFault::OutOfMemory);
        err
    }

    fn latch(&mut self, fault: ChunkerFault) -> PyErr {
        self.fault = Some(fault);
        self.state = ChunkerState::Failed;
        fault.to_py()
    }

    fn record(&mut self, op: ChunkerOp, result: &Result<usize, StreamChunkError>) {
        match (op, result) {
            (ChunkerOp::Push, Ok(consumed)) => {
                self.total_bytes = self.total_bytes.saturating_add(*consumed as u64);
            }
            (ChunkerOp::Push, Err(StreamChunkError::InvalidUtf8(err))) => {
                self.state = ChunkerState::Failed;
                self.total_bytes = self.total_bytes.max(err.valid_up_to());
            }
            (ChunkerOp::Push, Err(StreamChunkError::OffsetOverflow)) => {
                self.state = ChunkerState::Failed;
            }
            (ChunkerOp::Finish, Ok(_)) => self.state = ChunkerState::Finished,
            (ChunkerOp::Finish, Err(err)) if *err != StreamChunkError::Finished => {
                self.state = ChunkerState::Failed;
            }
            _ => {}
        }
    }

    pub(crate) fn traverse(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        match &self.live {
            Some(live) => live.storage.traverse(visit),
            None => Ok(()),
        }
    }

    /// Releases the chunker and its scratch; the stream reads as finished from then on.
    pub(crate) fn clear(&mut self) {
        self.state = ChunkerState::Finished;
        self.live = None;
    }
}

fn run_step(
    chunker: &mut strfence::stream::StreamChunker<'static>,
    bytes: &[u8],
    op: ChunkerOp,
    lent: bool,
) -> Result<ChunkerStep, ChunkerFault> {
    guard_scratch(lent, || {
        let mut chunks: Result<Vec<String>, ChunkerFault> = Ok(Vec::new());
        let mut emit = |part: &str| {
            if let Ok(out) = &mut chunks {
                let pushed = own_chunk(part, lent).and_then(|chunk| {
                    out.try_reserve(1).map_err(|_| ChunkerFault::OutOfMemory)?;
                    out.push(chunk);
                    Ok(())
                });
                if let Err(fault) = pushed {
                    chunks = Err(fault);
                }
            }
        };
        let result = match op {
            ChunkerOp::Push => chunker.push(bytes, &mut emit),
            ChunkerOp::Flush => chunker.flush(&mut emit),
            ChunkerOp::Finish => chunker.finish(&mut emit),
        };
        Ok(ChunkerStep {
            chunks: chunks?,
            result: result.map(|()| bytes.len()),
        })
    })
}

/// Copies an emitted chunk out of the chunker.
///
/// A chunk in lent scratch can change even after the core has validated it, so there the private
/// copy is what gets validated.
fn own_chunk(part: &str, lent: bool) -> Result<String, ChunkerFault> {
    if !lent {
        return copy_str(part).map_err(|_| ChunkerFault::OutOfMemory);
    }
    // SAFETY: `part` is valid for reads of its length and is only used right here.
    let shared = unsafe { SharedBytes::new(part.as_ptr(), part.len()) };
    let copy = shared.to_vec().map_err(|_| ChunkerFault::OutOfMemory)?;
    String::from_utf8(copy).map_err(|_| ChunkerFault::ScratchModified)
}

thread_local! {
    /// Set while a panic on this thread would only mean that lent scratch was modified.
    static EXPECT_PANIC: Cell<bool> = const { Cell::new(false) };
}

/// Keeps the message of a panic that `guard_scratch` expects off stderr.
///
/// The extension links its own copy of `std`, so the hook sees only panics raised inside it, and
/// it passes every other one on. Module import installs it, attached to the interpreter: no other
/// thread can fork then, which would leave the hook's lock held for good in the child.
fn quiet_expected_panics() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let previous = take_hook();
        set_hook(Box::new(move |info| {
            if !EXPECT_PANIC.get() {
                previous(info);
            }
        }));
    });
}

/// Runs `step` on a core chunker, reporting modified lent scratch as a fault.
///
/// In safe Rust nothing can write scratch the core borrows exclusively, so the core treats text
/// there that is no longer UTF-8 as a bug and panics. For a lent `bytearray` it is a caller's
/// mistake. The chunker is never used again after a fault, so its state does not matter.
fn guard_scratch<T>(
    lent: bool,
    step: impl FnOnce() -> Result<T, ChunkerFault>,
) -> Result<T, ChunkerFault> {
    if !lent {
        return step();
    }
    EXPECT_PANIC.set(true);
    let outcome = catch_unwind(AssertUnwindSafe(step));
    EXPECT_PANIC.set(false);
    outcome.unwrap_or(Err(ChunkerFault::ScratchModified))
}

/// Pull-based lossless UTF-8 stream chunker backed by `strfence::stream::StreamChunker`.
#[pyclass(module = "strfence._strfence")]
pub struct StreamChunker {
    core: ChunkerCore,
}

#[pymethods]
impl StreamChunker {
    /// Creates a lossless UTF-8 chunker emitting chunks of at most `max_bytes` bytes.
    ///
    /// By default a zeroed `max_bytes` working buffer is allocated. Pass a `bytearray` as
    /// `buffer` (at least `max_bytes` bytes) to borrow caller-managed storage instead: no
    /// allocation is made, the first `max_bytes` bytes are used as scratch (zeroed on
    /// construction, unspecified afterwards), and the `bytearray` cannot be resized until
    /// the chunker is garbage-collected (`BufferError`).
    ///
    /// Do not write to those bytes at all, from any thread, while the chunker is alive. Lending
    /// them to a second chunker, passing them to a `write_*_into` function as the destination, or
    /// passing them (or a view overlapping them) back as `push` input raises `BufferError` and
    /// changes nothing. Any other write can garble the emitted text, or end the chunker: it then
    /// raises `BufferError` from that call on.
    #[new]
    #[pyo3(signature = (max_bytes, buffer = None))]
    fn new<'py>(
        py: Python<'py>,
        max_bytes: usize,
        buffer: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Self> {
        Ok(Self {
            core: ChunkerCore::new(py, max_bytes, buffer, "stream chunker")?,
        })
    }

    #[getter]
    const fn max_bytes(&self) -> usize {
        self.core.max_bytes()
    }

    /// Whether the working buffer is a caller-supplied `bytearray` rather than an owned allocation.
    #[getter]
    fn borrows_buffer(&self) -> bool {
        self.core.borrows_buffer()
    }

    #[getter]
    const fn total_bytes(&self) -> u64 {
        self.core.total_bytes()
    }

    /// Processes `data` and returns a list of completed UTF-8 chunks (`str` or `bytes` per `output`)
    /// without per-chunk GIL callbacks. Raises `BufferError` without consuming anything when
    /// `data` overlaps the borrowed `buffer`.
    #[pyo3(signature = (data, *, output = "str"))]
    fn push(
        &mut self,
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        output: &str,
    ) -> PyResult<Py<PyAny>> {
        let mode = ChunkOutput::parse(output)?;
        let step = self.core.run(py, Some(data), ChunkerOp::Push)?;
        let list =
            chunks_to_pylist(py, step.chunks, mode).map_err(|err| self.core.lose_output(err))?;
        match step.result {
            Ok(_) => Ok(list.unbind().into_any()),
            Err(err) => Err(stream_chunk_error_to_py(py, err, Some(&list))),
        }
    }

    /// Delivers any buffered complete characters immediately as a `list[str]` or `list[bytes]`.
    #[pyo3(signature = (*, output = "str"))]
    fn flush(&mut self, py: Python<'_>, output: &str) -> PyResult<Py<PyAny>> {
        self.drain(py, output, ChunkerOp::Flush)
    }

    /// Closes the stream and delivers any final buffered chunk as a `list[str]` or `list[bytes]`.
    #[pyo3(signature = (*, output = "str"))]
    fn finish(&mut self, py: Python<'_>, output: &str) -> PyResult<Py<PyAny>> {
        self.drain(py, output, ChunkerOp::Finish)
    }

    /// Returns any valid undelivered buffered text once after a failure, or `None`.
    #[pyo3(signature = (*, output = "str"))]
    fn recover(&mut self, py: Python<'_>, output: &str) -> PyResult<Option<Py<PyAny>>> {
        let mode = ChunkOutput::parse(output)?;
        self.core
            .recover()?
            .map(|part| mode.build(py, part.as_bytes()))
            .transpose()
            .map_err(|err| self.core.lose_output(err))
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        self.core.traverse(&visit)
    }

    fn __clear__(&mut self) {
        self.core.clear();
    }

    fn __repr__(&self) -> String {
        format!(
            "StreamChunker(max_bytes={}, total_bytes={}, state='{}', buffer='{}')",
            self.core.max_bytes(),
            self.core.total_bytes(),
            self.core.state().name(),
            self.core.buffer_kind()
        )
    }
}

impl StreamChunker {
    fn drain(&mut self, py: Python<'_>, output: &str, op: ChunkerOp) -> PyResult<Py<PyAny>> {
        let mode = ChunkOutput::parse(output)?;
        let step = self.core.run(py, None, op)?;
        let list =
            chunks_to_pylist(py, step.chunks, mode).map_err(|err| self.core.lose_output(err))?;
        match step.result {
            Ok(_) => Ok(list.unbind().into_any()),
            Err(err) => Err(stream_chunk_error_to_py(py, err, None)),
        }
    }
}

/// Registers streaming classes on the Python module.
pub fn register_stream(m: &Bound<'_, PyModule>) -> PyResult<()> {
    quiet_expected_panics();
    m.add_class::<ChunkIterator>()?;
    m.add_class::<BytesChunkIterator>()?;
    m.add_class::<MarkdownChunkIterator>()?;
    m.add_class::<Utf8StreamValidator>()?;
    m.add_class::<StreamClamper>()?;
    m.add_class::<StreamChunker>()?;
    Ok(())
}

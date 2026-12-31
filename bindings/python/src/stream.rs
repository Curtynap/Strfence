//! Pull-based streaming classes and lossless chunk iterator.

use core::mem::ManuallyDrop;
use core::ptr::NonNull;

use pyo3::exceptions::PyMemoryError;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyString};

use crate::error::{
    BufferTooSmallError, StreamFinishedError, chunk_error_to_py, stream_chunk_error_to_py,
    stream_utf8_error_to_py, utf8_error_to_py,
};
use crate::input::{SendBytes, acquire_1d_u8_buffer, extract_py_str_view, with_read_bytes};
use crate::results::{ClampResult, RetainedText};

/// Storage backing `ChunkIterator`.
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

/// Lossless iterator producing consecutive UTF-8 `str` chunks within `max_bytes`.
#[pyclass(module = "strfence._strfence")]
pub struct ChunkIterator {
    backing: ChunkBacking,
}

impl ChunkIterator {
    pub fn from_input(py: Python<'_>, data: &Bound<'_, PyAny>, max_bytes: usize) -> PyResult<Self> {
        if let Ok(py_str) = data.cast::<PyString>() {
            let (keep, view, _is_ascii) = extract_py_str_view(py, py_str)?;
            // SAFETY: `keep` stays alive across `py.detach` and in `ChunkBacking::PyStr`.
            let len = unsafe { view.as_str() }.len();
            let validate = py.detach(move || {
                // SAFETY: `keep` stays alive until after `py.detach` returns.
                let slice = unsafe { view.as_str() };
                strfence::chunk_str(slice, max_bytes).map(|_| ())
            });
            validate.map_err(|err| chunk_error_to_py(py, err))?;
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
            let validate = py.detach(move || {
                // SAFETY: `keep` stays alive until after `py.detach` returns.
                let bytes = unsafe { view.as_bytes() };
                strfence::chunk_utf8(bytes, max_bytes).map(|_| ())
            });
            validate.map_err(|err| chunk_error_to_py(py, err))?;
            return Ok(Self {
                backing: ChunkBacking::PyBytes {
                    keep,
                    offset: 0,
                    limit: max_bytes,
                    len,
                },
            });
        }

        let buf = acquire_1d_u8_buffer(py, data)?;
        let len = buf.len_bytes();
        let view = SendBytes::from_raw(buf.buf_ptr().cast::<u8>(), len);
        let validate = py.detach(move || {
            // SAFETY: `buf` pins the exporter until `buf.release(py)` below.
            let bytes = unsafe { view.as_bytes() };
            strfence::chunk_utf8(bytes, max_bytes).map(|_| ())
        });
        let backing_res = match validate {
            Ok(()) => {
                // SAFETY: `buf` is still pinned and `chunk_utf8` validated all `len` bytes.
                let text = unsafe { view.as_str() };
                Ok(ChunkBacking::Owned {
                    text: Box::from(text),
                    offset: 0,
                    limit: max_bytes,
                })
            }
            Err(err) => Err(chunk_error_to_py(py, err)),
        };
        buf.release(py);
        Ok(Self {
            backing: backing_res?,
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
}

#[pymethods]
impl ChunkIterator {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<Py<PyString>>> {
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
                let out = PyString::new(py, &rest[..end]).unbind();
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
                // SAFETY: Validated UTF-8 at construction; `*offset` is on a scalar boundary.
                let rest = unsafe { core::str::from_utf8_unchecked(&raw[*offset..]) };
                let end = strfence::floor_char_boundary(rest, *limit);
                let out = PyString::from_bytes(py, &rest.as_bytes()[..end])?.unbind();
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
                let out = PyString::new(py, &rest[..end]).unbind();
                *offset += end;
                Ok(Some(out))
            }
        }
    }

    fn __repr__(&self) -> String {
        format!(
            "ChunkIterator(remaining_bytes={}, limit={})",
            self.remaining_bytes(),
            self.limit()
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

/// Fail-closed streaming UTF-8 validator and prefix clamper with `O(max_bytes)` memory.
#[pyclass(module = "strfence._strfence")]
pub struct StreamClamper {
    validator: strfence::stream::Utf8StreamValidator,
    prefix: Vec<u8>,
    max_bytes: usize,
    first_dropped_byte: Option<u8>,
    latched_error: Option<strfence::stream::StreamUtf8Error>,
    finished: bool,
}

#[pymethods]
impl StreamClamper {
    #[new]
    const fn new(max_bytes: usize) -> Self {
        Self {
            validator: strfence::stream::Utf8StreamValidator::new(),
            prefix: Vec::new(),
            max_bytes,
            first_dropped_byte: None,
            latched_error: None,
            finished: false,
        }
    }

    #[getter]
    const fn max_bytes(&self) -> usize {
        self.max_bytes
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
            validator.push(chunk).map_err(PushFailure::Utf8)?;
            if chunk.is_empty() {
                return Ok(());
            }
            let room = max_bytes.saturating_sub(prefix.len());
            if room > 0 {
                let take = chunk.len().min(room);
                prefix
                    .try_reserve(take)
                    .map_err(|_| PushFailure::OutOfMemory)?;
                prefix.extend_from_slice(&chunk[..take]);
                if take < chunk.len() && first_dropped.is_none() {
                    *first_dropped = Some(chunk[take]);
                }
            } else if first_dropped.is_none() {
                *first_dropped = Some(chunk[0]);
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
    fn finish(&mut self, py: Python<'_>) -> PyResult<ClampResult> {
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

        let mut end = self.prefix.len();
        if let Some(dropped) = self.first_dropped_byte {
            if (dropped & 0xC0) == 0x80 {
                while end > 0 && (self.prefix[end - 1] & 0xC0) == 0x80 {
                    end -= 1;
                }
                end = end.saturating_sub(1);
            }
        }

        let text = match core::str::from_utf8(&self.prefix[..end]) {
            Ok(text) => text,
            Err(err) => return Err(utf8_error_to_py(py, err)),
        };

        self.finished = true;
        let original_len = usize::try_from(total_bytes).map_err(|_| {
            pyo3::exceptions::PyOverflowError::new_err("stream length exceeds usize::MAX")
        })?;
        let retained = RetainedText::from_owned_string(text.to_owned());
        Ok(ClampResult {
            retained,
            end,
            original_len,
        })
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

/// Pull-based lossless UTF-8 stream chunker backed by `strfence::stream::StreamChunker`.
#[pyclass(module = "strfence._strfence")]
pub struct StreamChunker {
    chunker: ManuallyDrop<strfence::stream::StreamChunker<'static>>,
    buf_ptr: NonNull<[u8]>,
    max_bytes: usize,
    total_bytes: u64,
    state: ChunkerState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChunkerState {
    Open,
    Failed,
    Finished,
}

// SAFETY: `StreamChunker` owns `buf_ptr` exclusively and PyO3 enforces exclusive `&mut`
// access via `PyClassGuardMut` across Python threads.
unsafe impl Send for StreamChunker {}
// SAFETY: Shared `&StreamChunker` methods only read immutable/atomic metadata under GIL borrow guard.
unsafe impl Sync for StreamChunker {}

impl Drop for StreamChunker {
    fn drop(&mut self) {
        // SAFETY: Drop `chunker` first so it releases `&'static mut [u8]` before freeing `buf_ptr`.
        unsafe {
            ManuallyDrop::drop(&mut self.chunker);
            drop(Box::from_raw(self.buf_ptr.as_ptr()));
        }
    }
}

#[pymethods]
impl StreamChunker {
    #[new]
    fn new(py: Python<'_>, max_bytes: usize) -> PyResult<Self> {
        if max_bytes < 4 {
            let msg = format!("live UTF-8 chunking requires at least 4 bytes, got {max_bytes}");
            let err = BufferTooSmallError::new_err((msg,));
            let _ = err.value(py).setattr("provided", max_bytes);
            return Err(err);
        }
        let mut backing = Vec::<u8>::new();
        backing
            .try_reserve_exact(max_bytes)
            .map_err(|_| PyMemoryError::new_err("failed to allocate stream chunker buffer"))?;
        backing.resize(max_bytes, 0);
        let boxed = backing.into_boxed_slice();
        let raw_ptr = Box::into_raw(boxed);
        // SAFETY: `raw_ptr` came from `Box::into_raw` and is non-null and valid for `max_bytes` bytes.
        let buf_ptr = unsafe { NonNull::new_unchecked(raw_ptr) };
        // SAFETY: `buf_ptr` stays at a fixed heap address until `Drop` after `chunker` is dropped.
        let buf_ref: &'static mut [u8] = unsafe { &mut *buf_ptr.as_ptr() };
        let chunker = strfence::stream::StreamChunker::new(buf_ref)
            .map_err(|err| stream_chunk_error_to_py(py, err, None))?;
        Ok(Self {
            chunker: ManuallyDrop::new(chunker),
            buf_ptr,
            max_bytes,
            total_bytes: 0,
            state: ChunkerState::Open,
        })
    }

    #[getter]
    const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    #[getter]
    const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// Processes `data` and returns a `list[str]` of completed UTF-8 chunks without per-chunk GIL callbacks.
    fn push(&mut self, py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
        let chunker = &mut *self.chunker;
        let total = &mut self.total_bytes;
        let state = &mut self.state;

        let (chunks, res) = with_read_bytes(py, data, move |bytes| {
            let mut out = Vec::new();
            let res = chunker.push(bytes, |part| out.push(part.to_owned()));
            match res {
                Ok(()) => {
                    *total = total.saturating_add(bytes.len() as u64);
                }
                Err(strfence::stream::StreamChunkError::InvalidUtf8(utf8_err)) => {
                    *state = ChunkerState::Failed;
                    *total = (*total).max(utf8_err.valid_up_to());
                }
                Err(strfence::stream::StreamChunkError::OffsetOverflow) => {
                    *state = ChunkerState::Failed;
                }
                Err(
                    strfence::stream::StreamChunkError::Finished
                    | strfence::stream::StreamChunkError::BufferTooSmall { .. },
                ) => {}
            }
            (out, res)
        })?;

        match res {
            Ok(()) => Ok(chunks),
            Err(err) => Err(stream_chunk_error_to_py(py, err, Some(&chunks))),
        }
    }

    /// Delivers any buffered complete characters immediately, returning a `list[str]`.
    fn flush(&mut self, py: Python<'_>) -> PyResult<Vec<String>> {
        let chunker = &mut *self.chunker;
        let mut out = Vec::new();
        chunker
            .flush(|part| out.push(part.to_owned()))
            .map_err(|err| stream_chunk_error_to_py(py, err, None))?;
        Ok(out)
    }

    /// Closes the stream and delivers any final buffered chunk, returning a `list[str]`.
    fn finish(&mut self, py: Python<'_>) -> PyResult<Vec<String>> {
        let chunker = &mut *self.chunker;
        let mut out = Vec::new();
        match chunker.finish(|part| out.push(part.to_owned())) {
            Ok(()) => {
                self.state = ChunkerState::Finished;
                Ok(out)
            }
            Err(err) => {
                if !matches!(err, strfence::stream::StreamChunkError::Finished) {
                    self.state = ChunkerState::Failed;
                }
                Err(stream_chunk_error_to_py(py, err, None))
            }
        }
    }

    /// Returns any valid undelivered buffered text once after a failure, or `None`.
    fn recover(&mut self) -> Option<String> {
        self.chunker.recover().map(str::to_owned)
    }

    fn __repr__(&self) -> String {
        let state = match self.state {
            ChunkerState::Open => "open",
            ChunkerState::Failed => "failed",
            ChunkerState::Finished => "finished",
        };
        format!(
            "StreamChunker(max_bytes={}, total_bytes={}, state='{}')",
            self.max_bytes, self.total_bytes, state
        )
    }
}

/// Registers streaming classes on the Python module.
pub fn register_stream(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<ChunkIterator>()?;
    m.add_class::<Utf8StreamValidator>()?;
    m.add_class::<StreamClamper>()?;
    m.add_class::<StreamChunker>()?;
    Ok(())
}

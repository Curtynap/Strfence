//! Pull-based streaming classes and lossless chunk iterators.

use core::mem::ManuallyDrop;
use core::ptr::NonNull;

use pyo3::buffer::PyUntypedBuffer;
use pyo3::exceptions::{PyMemoryError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyByteArray, PyByteArrayMethods, PyBytes, PyList, PyString};

use crate::error::{
    BufferTooSmallError, StreamFinishedError, chunk_error_to_py, stream_chunk_error_to_py,
    stream_utf8_error_to_py, utf8_error_to_py,
};
use crate::input::{
    SendBytes, acquire_1d_u8_buffer, extract_py_str_view, with_read_bytes, with_read_bytes_disjoint,
};
use crate::results::{ClampResult, RetainedText};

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
    fn build(self, py: Python<'_>, raw: &[u8]) -> Py<PyAny> {
        match self {
            Self::Text => {
                // SAFETY: Every emitted part is a complete valid UTF-8 scalar sequence.
                let text = unsafe { core::str::from_utf8_unchecked(raw) };
                PyString::new(py, text).unbind().into_any()
            }
            Self::Bytes => PyBytes::new(py, raw).unbind().into_any(),
        }
    }
}

/// Builds a Python list of `str` or `bytes` chunks from the raw UTF-8 bytes collected
/// while the GIL was released.
pub fn chunks_to_pylist(
    py: Python<'_>,
    chunks: Vec<Vec<u8>>,
    output: ChunkOutput,
) -> PyResult<Bound<'_, PyList>> {
    let list = PyList::empty(py);
    for raw in chunks {
        list.append(output.build(py, &raw))?;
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
                let out = output.build(py, &rest.as_bytes()[..end]);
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
                let out = output.build(py, &rest.as_bytes()[..end]);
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
                let out = output.build(py, &rest.as_bytes()[..end]);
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

/// Computes the scalar-boundary end of a captured prefix given the first dropped byte.
///
/// Mirrors `strfence::stream`'s internal `clamp_prefix_end`: when the first dropped byte is a
/// continuation byte, the final scalar in `buf` was split and must be removed.
pub fn clamp_prefix_end(buf: &[u8], filled: usize, first_dropped_byte: Option<u8>) -> usize {
    let mut end = filled.min(buf.len());
    if let Some(dropped) = first_dropped_byte {
        if (dropped & 0xC0) == 0x80 {
            while end > 0 && (buf[end - 1] & 0xC0) == 0x80 {
                end -= 1;
            }
            end = end.saturating_sub(1);
        }
    }
    end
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

        let end = clamp_prefix_end(&self.prefix, self.prefix.len(), self.first_dropped_byte);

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

/// Working storage for a streaming chunker.
///
/// A chunker either owns a zeroed `max_bytes` allocation or borrows a caller-supplied
/// `bytearray`. The borrowed variant holds a buffer export for the chunker's lifetime: the
/// export keeps the `bytearray` alive and makes every attempt to resize it raise
/// `BufferError`, so the storage can neither move nor shrink under the live borrow.
pub(crate) enum ChunkStorage {
    Owned(NonNull<[u8]>),
    // Held for its address range and its `Drop`: the export is what pins the `bytearray` and
    // forbids resizing.
    Borrowed(PyUntypedBuffer),
}

impl ChunkStorage {
    /// Returns `true` when the storage is a caller-supplied `bytearray`.
    pub(crate) const fn is_borrowed(&self) -> bool {
        matches!(self, ChunkStorage::Borrowed(_))
    }

    /// Returns the `(start, len)` address range of a borrowed `bytearray`'s scratch, its first
    /// `max_bytes` bytes, or `None` for an owned allocation, which nothing outside the chunker
    /// can alias. Input overlapping a borrowed range must be refused: the chunker holds it as a
    /// live `&'static mut [u8]`. Only `max_bytes` bytes are scratch even when the `bytearray` is
    /// longer, so a view of the rest of it stays ordinary input.
    pub(crate) fn borrowed_range(&self, max_bytes: usize) -> Option<ScratchRange> {
        match self {
            ChunkStorage::Owned(_) => None,
            ChunkStorage::Borrowed(export) => {
                let ptr: *const u8 = export.buf_ptr().cast::<u8>();
                Some((ptr, max_bytes))
            }
        }
    }

    /// Acquires chunking storage of at least `max_bytes` bytes and returns it together with
    /// the `max_bytes`-byte scratch slice a core chunker may borrow.
    ///
    /// `buffer` must be `None` (fresh allocation) or a `bytearray` with at least `max_bytes`
    /// bytes; only its first `max_bytes` bytes are used and they are zeroed. The scratch
    /// slice is borrowed as `'static`: the caller must drop the core chunker holding it
    /// before dropping or releasing the storage.
    pub(crate) fn acquire(
        py: Python<'_>,
        max_bytes: usize,
        buffer: Option<&Bound<'_, PyAny>>,
        what: &str,
    ) -> PyResult<(Self, &'static mut [u8])> {
        let Some(buffer) = buffer else {
            let buf_ptr = allocate_buffer(max_bytes, what)?;
            // SAFETY: `buf_ptr` stays at a fixed heap address until `ChunkStorage::release`.
            let scratch: &'static mut [u8] = unsafe { &mut *buf_ptr.as_ptr() };
            return Ok((ChunkStorage::Owned(buf_ptr), scratch));
        };
        let bytearray = buffer
            .cast::<PyByteArray>()
            .map_err(|_| PyTypeError::new_err(format!("{what} buffer must be a bytearray")))?;
        let export = PyUntypedBuffer::get(bytearray)?;
        let available = export.len_bytes();
        if available < max_bytes {
            let msg =
                format!("{what} needs at least {max_bytes} bytes of buffer space, got {available}");
            let err = BufferTooSmallError::new_err((msg,));
            let _ = err.value(py).setattr("provided", available);
            return Err(err);
        }
        // SAFETY: `bytearray` is a live `PyByteArray`. The export above holds a reference to
        // it and blocks every resize until `ChunkStorage` is dropped, so its storage stays
        // allocated at the same address for the whole `'static` borrow.
        let scratch: &'static mut [u8] =
            unsafe { core::slice::from_raw_parts_mut(bytearray.data(), max_bytes) };
        scratch.fill(0);
        Ok((ChunkStorage::Borrowed(export), scratch))
    }

    /// Releases an owned allocation. Call only after the core chunker that borrowed the
    /// scratch slice has been dropped; borrowed exports are released by `Drop` instead.
    ///
    /// # Safety
    ///
    /// No live borrow of the scratch slice may remain.
    pub(crate) unsafe fn release(&mut self) {
        if let ChunkStorage::Owned(buf_ptr) = *self {
            unsafe { free_buffer(buf_ptr) };
        }
    }
}

/// `(start, len)` address range of a chunker's borrowed scratch. A caller can hand a borrowed
/// `bytearray` back as input, so `push` and `write` refuse any input that overlaps this range.
pub(crate) type ScratchRange = (*const u8, usize);

/// Pull-based lossless UTF-8 stream chunker backed by `strfence::stream::StreamChunker`.
#[pyclass(module = "strfence._strfence")]
pub struct StreamChunker {
    chunker: ManuallyDrop<strfence::stream::StreamChunker<'static>>,
    storage: ChunkStorage,
    max_bytes: usize,
    total_bytes: u64,
    state: ChunkerState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ChunkerState {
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
        // SAFETY: Drop `chunker` first so it releases `&'static mut [u8]` before the owned
        // allocation is freed; a borrowed export is released afterwards by `ChunkStorage`'s `Drop`.
        unsafe {
            ManuallyDrop::drop(&mut self.chunker);
            self.storage.release();
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ChunkerOp {
    Push,
    Flush,
    Finish,
}

/// Runs one chunker operation with the GIL released, returning the raw emitted chunks and the
/// core result. Only `push` updates `total_bytes`/`state` on failure (matching the original
/// per-method bookkeeping: `flush` and `finish` leave both untouched). Input overlapping a
/// borrowed `scratch` range is refused with `BufferError` before the operation runs.
/// Raw chunks emitted by one chunker step plus the core result for that step.
pub(crate) type ChunkRunOutput = (Vec<Vec<u8>>, Result<(), strfence::stream::StreamChunkError>);

pub(crate) fn run_chunker(
    py: Python<'_>,
    chunker: &mut strfence::stream::StreamChunker<'static>,
    scratch: Option<ScratchRange>,
    total: &mut u64,
    state: &mut ChunkerState,
    input: Option<&Bound<'_, PyAny>>,
    op: ChunkerOp,
) -> PyResult<ChunkRunOutput> {
    let mut run = move |bytes: &[u8]| {
        let mut out = Vec::new();
        let mut emit = |part: &str| out.push(part.as_bytes().to_vec());
        let res = match op {
            ChunkerOp::Push => {
                let res = chunker.push(bytes, &mut emit);
                match &res {
                    Ok(()) => *total = total.saturating_add(bytes.len() as u64),
                    Err(strfence::stream::StreamChunkError::InvalidUtf8(utf8_err)) => {
                        *state = ChunkerState::Failed;
                        *total = (*total).max(utf8_err.valid_up_to());
                    }
                    Err(strfence::stream::StreamChunkError::OffsetOverflow) => {
                        *state = ChunkerState::Failed;
                    }
                    Err(_) => {}
                }
                res
            }
            ChunkerOp::Flush => chunker.flush(&mut emit),
            ChunkerOp::Finish => chunker.finish(&mut emit),
        };
        (out, res)
    };
    match input {
        Some(data) => with_read_bytes_disjoint(py, data, scratch, run),
        None => Ok(py.detach(|| run(&[]))),
    }
}

#[pymethods]
impl StreamChunker {
    /// Creates a lossless UTF-8 chunker emitting chunks of at most `max_bytes` bytes.
    ///
    /// By default a zeroed `max_bytes` working buffer is allocated. Pass a `bytearray` as
    /// `buffer` (at least `max_bytes` bytes) to borrow caller-managed storage instead: no
    /// allocation is made, the first `max_bytes` bytes are used as scratch (zeroed on
    /// construction, unspecified afterwards), and the `bytearray` cannot be resized until
    /// the chunker is garbage-collected (`BufferError`). Do not write to it from other
    /// threads while the chunker is alive. Passing that `bytearray`, or a view overlapping its
    /// first `max_bytes` bytes, back as `push` input raises `BufferError` without consuming
    /// anything: the chunker holds those bytes as live scratch.
    #[new]
    #[pyo3(signature = (max_bytes, buffer = None))]
    fn new<'py>(
        py: Python<'py>,
        max_bytes: usize,
        buffer: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Self> {
        if max_bytes < 4 {
            let msg = format!("live UTF-8 chunking requires at least 4 bytes, got {max_bytes}");
            let err = BufferTooSmallError::new_err((msg,));
            let _ = err.value(py).setattr("provided", max_bytes);
            return Err(err);
        }
        let (storage, scratch) = ChunkStorage::acquire(py, max_bytes, buffer, "stream chunker")?;
        let chunker = strfence::stream::StreamChunker::new(scratch)
            .map_err(|err| stream_chunk_error_to_py(py, err, None))?;
        Ok(Self {
            chunker: ManuallyDrop::new(chunker),
            storage,
            max_bytes,
            total_bytes: 0,
            state: ChunkerState::Open,
        })
    }

    #[getter]
    const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Whether the working buffer is a caller-supplied `bytearray` rather than an owned allocation.
    #[getter]
    const fn borrows_buffer(&self) -> bool {
        self.storage.is_borrowed()
    }

    #[getter]
    const fn total_bytes(&self) -> u64 {
        self.total_bytes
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
        let (chunks, res) = run_chunker(
            py,
            &mut self.chunker,
            self.storage.borrowed_range(self.max_bytes),
            &mut self.total_bytes,
            &mut self.state,
            Some(data),
            ChunkerOp::Push,
        )?;
        let list = chunks_to_pylist(py, chunks, mode)?;
        match res {
            Ok(()) => Ok(list.unbind().into_any()),
            Err(err) => Err(stream_chunk_error_to_py(py, err, Some(&list))),
        }
    }

    /// Delivers any buffered complete characters immediately as a `list[str]` or `list[bytes]`.
    #[pyo3(signature = (*, output = "str"))]
    fn flush(&mut self, py: Python<'_>, output: &str) -> PyResult<Py<PyAny>> {
        let mode = ChunkOutput::parse(output)?;
        let (chunks, res) = run_chunker(
            py,
            &mut self.chunker,
            None,
            &mut self.total_bytes,
            &mut self.state,
            None,
            ChunkerOp::Flush,
        )?;
        let list = chunks_to_pylist(py, chunks, mode)?;
        match res {
            Ok(()) => Ok(list.unbind().into_any()),
            Err(err) => Err(stream_chunk_error_to_py(py, err, None)),
        }
    }

    /// Closes the stream and delivers any final buffered chunk as a `list[str]` or `list[bytes]`.
    #[pyo3(signature = (*, output = "str"))]
    fn finish(&mut self, py: Python<'_>, output: &str) -> PyResult<Py<PyAny>> {
        let mode = ChunkOutput::parse(output)?;
        let (chunks, res) = run_chunker(
            py,
            &mut self.chunker,
            None,
            &mut self.total_bytes,
            &mut self.state,
            None,
            ChunkerOp::Finish,
        )?;
        let list = chunks_to_pylist(py, chunks, mode)?;
        match res {
            Ok(()) => {
                self.state = ChunkerState::Finished;
                Ok(list.unbind().into_any())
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
    #[pyo3(signature = (*, output = "str"))]
    fn recover(&mut self, py: Python<'_>, output: &str) -> PyResult<Option<Py<PyAny>>> {
        let mode = ChunkOutput::parse(output)?;
        Ok(self
            .chunker
            .recover()
            .map(|part| mode.build(py, part.as_bytes())))
    }

    fn __repr__(&self) -> String {
        let state = match self.state {
            ChunkerState::Open => "open",
            ChunkerState::Failed => "failed",
            ChunkerState::Finished => "finished",
        };
        format!(
            "StreamChunker(max_bytes={}, total_bytes={}, state='{}', buffer='{}')",
            self.max_bytes,
            self.total_bytes,
            state,
            if self.storage.is_borrowed() {
                "borrowed"
            } else {
                "owned"
            }
        )
    }
}

/// Allocates a zeroed, heap-stable buffer of exactly `capacity` bytes for a stream or writer.
///
/// The buffer is meant to be borrowed as `&'static mut [u8]` by a core writer that is dropped
/// (via [`free_buffer`]) before the allocation itself is released.
pub fn allocate_buffer(capacity: usize, what: &str) -> PyResult<NonNull<[u8]>> {
    let mut backing = Vec::<u8>::new();
    backing
        .try_reserve_exact(capacity)
        .map_err(|_| PyMemoryError::new_err(format!("failed to allocate {what} buffer")))?;
    backing.resize(capacity, 0);
    let boxed = backing.into_boxed_slice();
    let raw_ptr = Box::into_raw(boxed);
    // SAFETY: `raw_ptr` came from `Box::into_raw` and is non-null and valid for `capacity` bytes.
    Ok(unsafe { NonNull::new_unchecked(raw_ptr) })
}

/// Frees a buffer returned by [`allocate_buffer`].
///
/// # Safety
///
/// No live `&'static mut [u8]` borrow of the buffer may remain.
pub unsafe fn free_buffer(buf_ptr: NonNull<[u8]>) {
    // SAFETY: Caller guarantees the buffer came from `allocate_buffer` and is unaliased.
    unsafe {
        drop(Box::from_raw(buf_ptr.as_ptr()));
    }
}

/// Registers streaming classes on the Python module.
pub fn register_stream(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<ChunkIterator>()?;
    m.add_class::<BytesChunkIterator>()?;
    m.add_class::<Utf8StreamValidator>()?;
    m.add_class::<StreamClamper>()?;
    m.add_class::<StreamChunker>()?;
    Ok(())
}

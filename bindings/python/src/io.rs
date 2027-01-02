//! Python `io` adapters: bounded UTF-8 clamping over binary readers and a chunking sink writer.
//!
//! Mirrors the core `std` adapters (`stream::clamp_reader`, `stream::read_utf8_stream`,
//! `stream::ChunkWriter`) on top of Python file-like objects. Reader callbacks run under the
//! GIL; each chunk is validated with the GIL released.

use core::mem::ManuallyDrop;

use pyo3::exceptions::{
    PyBlockingIOError, PyInterruptedError, PyMemoryError, PyOSError, PyTypeError, PyValueError,
};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyString};
use pyo3::wrap_pyfunction;

use strfence::stream::{StreamChunker, Utf8StreamValidator};

use crate::error::{
    BufferTooSmallError, input_limit_exceeded_to_py, stream_chunk_error_to_py,
    stream_utf8_error_to_py, utf8_error_to_py,
};
use crate::results::OwnedStreamClamp;
use crate::stream::{ChunkStorage, ChunkerOp, ChunkerState, clamp_prefix_end, run_chunker};

const READ_CHUNK_BYTES: usize = 8 * 1024;

/// Read size that probes at most one byte past the remaining input ceiling (`None` = unbounded)
/// so exceeding it is detected immediately.
fn probe_read(remaining: Option<u64>) -> usize {
    match remaining {
        Some(0) => 1,
        Some(rem) => usize::try_from(rem.saturating_add(1))
            .map_or(READ_CHUNK_BYTES, |cap| cap.min(READ_CHUNK_BYTES)),
        None => READ_CHUNK_BYTES,
    }
}

/// Reads one chunk from a binary file-like object, retrying on `InterruptedError`.
///
/// `None` (non-blocking raw stream) is rejected rather than treated as end of input so a
/// stalled reader can never silently truncate the stream.
fn read_chunk(reader: &Bound<'_, PyAny>, py: Python<'_>, max_read: usize) -> PyResult<Vec<u8>> {
    loop {
        let obj = match reader.call_method1("read", (max_read,)) {
            Ok(obj) => obj,
            Err(err) if err.is_instance_of::<PyInterruptedError>(py) => continue,
            Err(err) => return Err(err),
        };
        if obj.is_none() {
            return Err(PyBlockingIOError::new_err(
                "reader.read() returned None: non-blocking readers are not supported",
            ));
        }
        return obj
            .extract::<Vec<u8>>()
            .map_err(|_| PyTypeError::new_err("reader.read() must return a bytes-like object"));
    }
}

/// Incrementally validates a binary reader as strict UTF-8 and retains up to `max_prefix_bytes`
/// on a scalar boundary, mirroring `strfence::stream::clamp_reader`.
fn clamp_reader_impl(
    py: Python<'_>,
    reader: &Bound<'_, PyAny>,
    max_prefix_bytes: usize,
    max_input_bytes: Option<u64>,
) -> PyResult<(String, u64)> {
    let mut validator = Utf8StreamValidator::new();
    let mut prefix: Vec<u8> = Vec::new();
    let mut first_dropped_byte: Option<u8> = None;
    let mut remaining = max_input_bytes;

    loop {
        let chunk = read_chunk(reader, py, probe_read(remaining))?;
        if chunk.is_empty() {
            break;
        }

        // The ceiling is checked before the chunk is validated (matching the core's precedence).
        if let Some(rem) = remaining.as_mut() {
            let count = chunk.len() as u64;
            if count > *rem {
                return Err(input_limit_exceeded_to_py(py, max_input_bytes.unwrap_or(0)));
            }
            *rem -= count;
        }

        let pushed = py.detach(|| validator.push(&chunk));
        if let Err(err) = pushed {
            return Err(stream_utf8_error_to_py(py, err, None));
        }

        let room = max_prefix_bytes.saturating_sub(prefix.len());
        if room > 0 {
            let take = chunk.len().min(room);
            prefix.try_reserve(take).map_err(|_| {
                PyMemoryError::new_err("failed to reserve memory for stream prefix")
            })?;
            prefix.extend_from_slice(&chunk[..take]);
            if take < chunk.len() && first_dropped_byte.is_none() {
                first_dropped_byte = Some(chunk[take]);
            }
        } else if first_dropped_byte.is_none() {
            first_dropped_byte = Some(chunk[0]);
        }
    }

    let total_bytes = match validator.finish() {
        Ok(total) => total,
        Err(err) => return Err(stream_utf8_error_to_py(py, err, None)),
    };
    let filled = prefix.len();
    let end = clamp_prefix_end(&prefix, filled, first_dropped_byte);
    prefix.truncate(end);
    let text = String::from_utf8(prefix).map_err(|err| utf8_error_to_py(py, err.utf8_error()))?;
    Ok((text, total_bytes))
}

fn check_reader(reader: &Bound<'_, PyAny>) -> PyResult<()> {
    if reader.hasattr("read")? {
        Ok(())
    } else {
        Err(PyTypeError::new_err("reader must have a read() method"))
    }
}

/// Validates a binary reader as strict UTF-8 and retains up to `max_prefix_bytes` on a scalar
/// boundary, optionally failing fast once the stream exceeds `max_input_bytes`.
///
/// Reader contract: each `read(n)` must return a bytes-like object; `None` (a non-blocking raw
/// stream) raises `BlockingIOError` instead of ending the input early, and `InterruptedError`
/// is retried.
#[pyfunction]
#[pyo3(signature = (reader, max_prefix_bytes, max_input_bytes = None))]
fn clamp_reader(
    py: Python<'_>,
    reader: &Bound<'_, PyAny>,
    max_prefix_bytes: usize,
    max_input_bytes: Option<u64>,
) -> PyResult<OwnedStreamClamp> {
    check_reader(reader)?;
    let (text, original_len) = clamp_reader_impl(py, reader, max_prefix_bytes, max_input_bytes)?;
    Ok(OwnedStreamClamp {
        text: text.into_boxed_str(),
        original_len,
    })
}

/// Reads a binary reader to EOF without validating it, failing as soon as the stream exceeds
/// `max_input_bytes`.
fn read_bytes_stream(
    py: Python<'_>,
    reader: &Bound<'_, PyAny>,
    max_input_bytes: u64,
) -> PyResult<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    let mut remaining = max_input_bytes;
    loop {
        let chunk = read_chunk(reader, py, probe_read(Some(remaining)))?;
        if chunk.is_empty() {
            break;
        }
        let count = chunk.len() as u64;
        if count > remaining {
            return Err(input_limit_exceeded_to_py(py, max_input_bytes));
        }
        remaining -= count;
        out.try_reserve(chunk.len())
            .map_err(|_| PyMemoryError::new_err("failed to reserve memory for stream bytes"))?;
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Reads a complete UTF-8 stream bounded to at most `max_input_bytes`.
///
/// With the default `errors="strict"` (or `None`) every chunk is validated fail-fast: the
/// first invalid byte raises `StrfenceUtf8Error` and nothing further is read. Any other
/// stdlib error handler (`"replace"`, `"ignore"`, `"surrogateescape"`, a name registered with
/// `codecs.register_error`, ...) is opt-in; the bounded input bytes are then decoded by
/// `CPython`'s own decoder, so the result equals `data.decode("utf-8", errors)`. Unknown
/// handler names raise `LookupError` before anything is read.
///
/// Reader contract: each `read(n)` must return a bytes-like object; `None` (a non-blocking raw
/// stream) raises `BlockingIOError` instead of ending the input early, and `InterruptedError`
/// is retried.
#[pyfunction]
#[pyo3(signature = (reader, max_input_bytes, errors = "strict"))]
fn read_utf8_stream(
    py: Python<'_>,
    reader: &Bound<'_, PyAny>,
    max_input_bytes: usize,
    errors: Option<&str>,
) -> PyResult<Py<PyString>> {
    check_reader(reader)?;
    let limit = u64::try_from(max_input_bytes)
        .map_err(|_| pyo3::exceptions::PyOverflowError::new_err("max_input_bytes exceeds u64"))?;
    match errors {
        None | Some("strict") => {
            let (text, _) = clamp_reader_impl(py, reader, max_input_bytes, Some(limit))?;
            Ok(PyString::new(py, &text).unbind())
        }
        Some(errors) => {
            py.import("codecs")?
                .call_method1("lookup_error", (errors,))?;
            let bytes = read_bytes_stream(py, reader, limit)?;
            let decoded = PyBytes::new(py, &bytes).call_method1("decode", ("utf-8", errors))?;
            Ok(decoded.cast_into::<PyString>()?.unbind())
        }
    }
}

/// `strfence.io` submodule: reader adapters and the chunking sink writer.
#[pymodule(name = "io")]
pub fn io_module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(clamp_reader, m)?)?;
    m.add_function(wrap_pyfunction!(read_utf8_stream, m)?)?;
    m.add_class::<ChunkWriter>()?;
    Ok(())
}

/// Writes all of `data` to a binary sink, honouring partial writes reported by raw streams.
///
/// A `None` return is accepted as a complete write (the convention for custom sinks).
fn write_all_to_sink(py: Python<'_>, sink: &Bound<'_, PyAny>, mut data: &[u8]) -> PyResult<()> {
    while !data.is_empty() {
        let written = sink.call_method1("write", (PyBytes::new(py, data),))?;
        if written.is_none() {
            return Ok(());
        }
        let count: usize = written.extract().map_err(|_| {
            PyTypeError::new_err("sink.write() must return an int byte count or None")
        })?;
        if count == 0 {
            return Err(PyOSError::new_err("sink.write() made no progress"));
        }
        if count > data.len() {
            return Err(PyOSError::new_err(
                "sink.write() reported more bytes than provided",
            ));
        }
        data = &data[count..];
    }
    Ok(())
}

/// Push-style `io` adapter: validates arbitrary byte writes as strict UTF-8 across write
/// boundaries and delivers each complete nonempty chunk (at most `max_bytes`) to `sink.write`.
///
/// Mirrors the core `stream::ChunkWriter` error semantics: malformed UTF-8 and an incomplete
/// trailing scalar at `finish` fail closed; a sink exception stops delivery immediately and
/// latches so later calls re-raise it without invoking the sink again.
///
/// `sink.write(data)` return contract: an `int` means that many bytes of `data` were accepted
/// and the remainder is written again, `None` means the whole chunk was accepted, `0` raises
/// `OSError` ("made no progress"), a count above `len(data)` raises `OSError` ("reported more
/// bytes than provided"), and any other value raises `TypeError`; like a sink exception, these
/// latch.
#[pyclass(module = "strfence._strfence")]
pub struct ChunkWriter {
    chunker: ManuallyDrop<StreamChunker<'static>>,
    storage: ChunkStorage,
    sink: Py<PyAny>,
    sink_error: Option<PyErr>,
    max_bytes: usize,
    total_bytes: u64,
    state: ChunkerState,
    closed: bool,
}

// SAFETY: `StreamChunker` owns its working storage exclusively (an owned allocation, or a
// `bytearray` pinned by a held buffer export that also forbids resizing) and PyO3 enforces
// exclusive `&mut` access via `PyClassGuardMut` across Python threads; `Py<PyAny>`/`PyErr`/
// `PyUntypedBuffer` are `Send + Sync`.
unsafe impl Send for ChunkWriter {}
// SAFETY: Shared `&ChunkWriter` methods only read immutable metadata under the GIL borrow guard.
unsafe impl Sync for ChunkWriter {}

impl Drop for ChunkWriter {
    fn drop(&mut self) {
        // SAFETY: Drop `chunker` first so it releases `&'static mut [u8]` before the owned
        // allocation is freed; a borrowed export is released afterwards by `ChunkStorage`'s `Drop`.
        unsafe {
            ManuallyDrop::drop(&mut self.chunker);
            self.storage.release();
        }
    }
}

impl ChunkWriter {
    /// Delivers queued chunks to the sink, latching the first sink exception.
    ///
    /// Not a Python method: the chunks are written unchecked, so only the chunker's validated
    /// output reaches the sink through it (`write`, `flush`, `finish` and `close`).
    fn deliver(&mut self, py: Python<'_>, chunks: Vec<Vec<u8>>) -> PyResult<()> {
        let sink = self.sink.bind(py);
        for chunk in &chunks {
            if let Err(err) = write_all_to_sink(py, sink, chunk) {
                self.sink_error = Some(err.clone_ref(py));
                return Err(err);
            }
        }
        Ok(())
    }
}

fn closed_error() -> PyErr {
    PyValueError::new_err("I/O operation on closed file.")
}

#[pymethods]
impl ChunkWriter {
    /// Creates a chunking writer delivering UTF-8 chunks of at most `max_bytes` to `sink.write`.
    ///
    /// Pass a `bytearray` as `buffer` (at least `max_bytes` bytes) to borrow caller-managed
    /// scratch space instead of allocating it; see `strfence.StreamChunker` for the contract.
    /// Never pass that `bytearray`, or a view overlapping its first `max_bytes` bytes, back as
    /// `write` input: it is scratch the writer overwrites while reading the input, so doing so
    /// raises `BufferError` without consuming anything.
    #[new]
    #[pyo3(signature = (sink, max_bytes = 8192, buffer = None))]
    fn new<'py>(
        py: Python<'py>,
        sink: &Bound<'py, PyAny>,
        max_bytes: usize,
        buffer: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Self> {
        if !sink.hasattr("write")? {
            return Err(PyTypeError::new_err("sink must have a write() method"));
        }
        if max_bytes < 4 {
            let msg = format!("live UTF-8 chunking requires at least 4 bytes, got {max_bytes}");
            let err = BufferTooSmallError::new_err((msg,));
            let _ = err.value(py).setattr("provided", max_bytes);
            return Err(err);
        }
        let (storage, scratch) = ChunkStorage::acquire(py, max_bytes, buffer, "chunk writer")?;
        let chunker =
            StreamChunker::new(scratch).map_err(|err| stream_chunk_error_to_py(py, err, None))?;
        Ok(Self {
            chunker: ManuallyDrop::new(chunker),
            storage,
            sink: sink.clone().unbind(),
            sink_error: None,
            max_bytes,
            total_bytes: 0,
            state: ChunkerState::Open,
            closed: false,
        })
    }

    #[getter]
    const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Total input bytes accepted by `write` so far.
    #[getter]
    const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// Whether the writer has been finalized or closed.
    #[getter]
    const fn closed(&self) -> bool {
        self.closed
    }

    /// Whether the working buffer is a caller-supplied `bytearray` rather than an owned allocation.
    #[getter]
    const fn borrows_buffer(&self) -> bool {
        self.storage.is_borrowed()
    }

    fn writable(&self) -> bool {
        true
    }

    /// Accepts all of `data` on success and returns its length, delivering zero or more chunks.
    /// The return value is the number of input bytes accepted, never a chunk count. Raises
    /// `BufferError` without consuming anything when `data` overlaps the borrowed `buffer`.
    fn write(&mut self, py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<usize> {
        if let Some(err) = &self.sink_error {
            return Err(err.clone_ref(py));
        }
        if self.closed {
            return Err(closed_error());
        }
        let input_len = data.len()?;
        let (chunks, res) = run_chunker(
            py,
            &mut self.chunker,
            self.storage.borrowed_range(self.max_bytes),
            &mut self.total_bytes,
            &mut self.state,
            Some(data),
            ChunkerOp::Push,
        )?;
        self.deliver(py, chunks)?;
        match res {
            Ok(()) => Ok(input_len),
            Err(err) => Err(stream_chunk_error_to_py(py, err, None)),
        }
    }

    /// Delivers buffered complete characters now, retaining a 1..=3 byte partial scalar.
    fn flush(&mut self, py: Python<'_>) -> PyResult<()> {
        if let Some(err) = &self.sink_error {
            return Err(err.clone_ref(py));
        }
        if self.closed {
            return Err(closed_error());
        }
        let (chunks, res) = run_chunker(
            py,
            &mut self.chunker,
            None,
            &mut self.total_bytes,
            &mut self.state,
            None,
            ChunkerOp::Flush,
        )?;
        self.deliver(py, chunks)?;
        match res {
            Ok(()) => Ok(()),
            Err(err) => Err(stream_chunk_error_to_py(py, err, None)),
        }
    }

    /// Delivers the final buffered chunk and closes the writer; fails without delivering
    /// on an incomplete trailing scalar.
    fn finish(&mut self, py: Python<'_>) -> PyResult<()> {
        if let Some(err) = &self.sink_error {
            return Err(err.clone_ref(py));
        }
        if self.closed {
            return Err(closed_error());
        }
        let (chunks, res) = run_chunker(
            py,
            &mut self.chunker,
            None,
            &mut self.total_bytes,
            &mut self.state,
            None,
            ChunkerOp::Finish,
        )?;
        self.deliver(py, chunks)?;
        match res {
            Ok(()) => {
                self.closed = true;
                Ok(())
            }
            Err(err) => {
                if !matches!(err, strfence::stream::StreamChunkError::Finished) {
                    self.state = ChunkerState::Failed;
                }
                Err(stream_chunk_error_to_py(py, err, None))
            }
        }
    }

    /// Returns the valid, undelivered text once after a UTF-8 failure, or `None`.
    fn recover(&mut self, py: Python<'_>) -> Option<Py<PyString>> {
        if self.sink_error.is_some() {
            return None;
        }
        self.chunker
            .recover()
            .map(|text| PyString::new(py, text).unbind())
    }

    /// Finalizes the stream (like `finish`) and marks the writer closed even on failure.
    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        if self.closed {
            return Ok(());
        }
        let res = self.finish(py);
        self.closed = true;
        res
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __exit__(
        &mut self,
        py: Python<'_>,
        _exc_type: Py<PyAny>,
        _exc: Py<PyAny>,
        _tb: Py<PyAny>,
    ) -> PyResult<()> {
        self.close(py)
    }

    fn __repr__(&self) -> String {
        let state = match self.state {
            ChunkerState::Open => "open",
            ChunkerState::Failed => "failed",
            ChunkerState::Finished => "finished",
        };
        format!(
            "ChunkWriter(max_bytes={}, total_bytes={}, closed={}, state='{}', buffer='{}')",
            self.max_bytes,
            self.total_bytes,
            self.closed,
            state,
            if self.storage.is_borrowed() {
                "borrowed"
            } else {
                "owned"
            }
        )
    }
}

/// Registers the chunking sink writer on the top-level module.
pub fn register_chunk_writer(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<ChunkWriter>()?;
    Ok(())
}

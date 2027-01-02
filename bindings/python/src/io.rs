//! Python `io` adapters: bounded UTF-8 clamping over binary readers and a chunking sink writer.
//!
//! Mirrors the core `std` adapters (`stream::clamp_reader`, `stream::read_utf8_stream`,
//! `stream::ChunkWriter`) on top of Python file-like objects. Reader callbacks run under the
//! GIL; each chunk is validated with the GIL released.

use pyo3::exceptions::{
    PyBaseException, PyBlockingIOError, PyBufferError, PyInterruptedError, PyMemoryError,
    PyOSError, PyTypeError, PyValueError,
};
use pyo3::prelude::*;
use pyo3::types::{PyString, PyTraceback};
use pyo3::wrap_pyfunction;
use pyo3::{PyTraverseError, PyVisit};

use strfence::stream::{Utf8StreamValidator, clamp_prefix_end};

use crate::error::{
    input_limit_exceeded_to_py, sanitize_unicode_decode_error, stream_chunk_error_to_py,
    stream_utf8_error_to_py, utf8_error_to_py,
};
use crate::input::{copy_bytes_like, detach_for};
use crate::results::{OwnedStreamClamp, new_py_bytes, new_py_str};
use crate::stream::{ChunkerCore, ChunkerOp};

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
/// stalled reader can never silently truncate the stream. So is anything that does not export
/// bytes: a list of integers or an array of wider items is a reader bug, not stream data.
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
        return copy_bytes_like(py, &obj).map_err(|err| {
            if err.is_instance_of::<PyTypeError>(py) || err.is_instance_of::<PyBufferError>(py) {
                PyTypeError::new_err("reader.read() must return a bytes-like object")
            } else {
                err
            }
        });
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

        let pushed = detach_for(py, chunk.len(), || validator.push(&chunk));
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
/// `CPython`'s own decoder, so the result equals `data.decode("utf-8", errors)`. A
/// `UnicodeDecodeError` from a handler that rejects the input has an empty `object`. Unknown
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
            Ok(new_py_str(py, text.as_bytes())?.unbind())
        }
        Some(errors) => {
            py.import("codecs")?
                .call_method1("lookup_error", (errors,))?;
            let bytes = read_bytes_stream(py, reader, limit)?;
            let decoded = new_py_bytes(py, &bytes)?
                .call_method1("decode", ("utf-8", errors))
                .map_err(|err| sanitize_unicode_decode_error(py, err))?;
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
        let written = sink.call_method1("write", (new_py_bytes(py, data)?,))?;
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
///
/// The writer takes part in garbage collection, so a sink that owns its writer, or a latched
/// exception whose traceback leads back to it, does not keep either alive.
#[pyclass(module = "strfence._strfence")]
pub struct ChunkWriter {
    core: ChunkerCore,
    /// `None` once the garbage collector has cleared the writer.
    sink: Option<Py<PyAny>>,
    sink_error: Option<SinkError>,
    closed: bool,
}

/// The first exception a sink raised, kept as plain Python references that the garbage collector
/// can follow.
struct SinkError {
    value: Py<PyBaseException>,
    traceback: Option<Py<PyTraceback>>,
}

impl SinkError {
    fn new(py: Python<'_>, err: &PyErr) -> Self {
        Self {
            value: err.value(py).clone().unbind(),
            traceback: err.traceback(py).map(Bound::unbind),
        }
    }

    /// Returns the exception as it first left the sink. Each raise extends the traceback of the
    /// one exception object, so without the reset it would grow with every later call.
    fn to_err(&self, py: Python<'_>) -> PyErr {
        let err = PyErr::from_value(self.value.bind(py).clone().into_any());
        err.set_traceback(py, self.traceback.as_ref().map(|tb| tb.bind(py).clone()));
        err
    }
}

impl ChunkWriter {
    /// Re-raises a latched sink exception and refuses a closed writer.
    fn check_open(&self, py: Python<'_>) -> PyResult<()> {
        if let Some(err) = &self.sink_error {
            return Err(err.to_err(py));
        }
        if self.closed {
            return Err(closed_error());
        }
        Ok(())
    }

    /// Runs one chunker operation, delivers what it completed and returns the bytes it consumed.
    fn run(
        &mut self,
        py: Python<'_>,
        input: Option<&Bound<'_, PyAny>>,
        op: ChunkerOp,
    ) -> PyResult<usize> {
        self.check_open(py)?;
        let step = self.core.run(py, input, op)?;
        self.deliver(py, step.chunks)?;
        step.result
            .map_err(|err| stream_chunk_error_to_py(py, err, None))
    }

    /// Delivers queued chunks to the sink, latching the first sink exception.
    ///
    /// Not a Python method: the chunks are written unchecked, so only the chunker's validated
    /// output reaches the sink through it (`write`, `flush`, `finish` and `close`).
    fn deliver(&mut self, py: Python<'_>, chunks: Vec<String>) -> PyResult<()> {
        let Some(sink) = &self.sink else {
            return Err(closed_error());
        };
        let sink = sink.bind(py);
        for chunk in &chunks {
            if let Err(err) = write_all_to_sink(py, sink, chunk.as_bytes()) {
                self.sink_error = Some(SinkError::new(py, &err));
                self.core.mark_failed();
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
    /// scratch space instead of allocating it. The contract is that of `strfence.StreamChunker`:
    /// do not write to those bytes at all while the writer is alive. Passing them, or a view
    /// overlapping them, back as `write` input raises `BufferError` without consuming anything.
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
        Ok(Self {
            core: ChunkerCore::new(py, max_bytes, buffer, "chunk writer")?,
            sink: Some(sink.clone().unbind()),
            sink_error: None,
            closed: false,
        })
    }

    #[getter]
    const fn max_bytes(&self) -> usize {
        self.core.max_bytes()
    }

    /// Total input bytes accepted by `write` so far.
    #[getter]
    const fn total_bytes(&self) -> u64 {
        self.core.total_bytes()
    }

    /// Whether the writer has been finalized or closed.
    #[getter]
    const fn closed(&self) -> bool {
        self.closed
    }

    /// Whether the working buffer is a caller-supplied `bytearray` rather than an owned allocation.
    #[getter]
    fn borrows_buffer(&self) -> bool {
        self.core.borrows_buffer()
    }

    fn writable(&self) -> bool {
        true
    }

    /// Accepts all of `data` on success and returns its length in bytes, delivering zero or more
    /// chunks. The return value is the number of input bytes consumed, never a chunk count. Raises
    /// `BufferError` without consuming anything when `data` overlaps the borrowed `buffer`.
    fn write(&mut self, py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<usize> {
        self.run(py, Some(data), ChunkerOp::Push)
    }

    /// Delivers buffered complete characters now, retaining a 1..=3 byte partial scalar.
    fn flush(&mut self, py: Python<'_>) -> PyResult<()> {
        self.run(py, None, ChunkerOp::Flush)?;
        Ok(())
    }

    /// Delivers the final buffered chunk and closes the writer; fails without delivering
    /// on an incomplete trailing scalar.
    fn finish(&mut self, py: Python<'_>) -> PyResult<()> {
        self.run(py, None, ChunkerOp::Finish)?;
        self.closed = true;
        Ok(())
    }

    /// Returns the valid, undelivered text once after a UTF-8 failure, or `None`.
    fn recover(&mut self, py: Python<'_>) -> PyResult<Option<Py<PyString>>> {
        if self.sink_error.is_some() {
            return Ok(None);
        }
        let text = self.core.recover()?;
        text.map(|text| new_py_str(py, text.as_bytes()).map(Bound::unbind))
            .transpose()
            .map_err(|err| self.core.lose_output(err))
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

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.sink)?;
        if let Some(err) = &self.sink_error {
            visit.call(&err.value)?;
            visit.call(&err.traceback)?;
        }
        self.core.traverse(&visit)
    }

    fn __clear__(&mut self) {
        self.closed = true;
        self.core.clear();
        self.sink = None;
        self.sink_error = None;
    }

    fn __repr__(&self) -> String {
        format!(
            "ChunkWriter(max_bytes={}, total_bytes={}, closed={}, state='{}', buffer='{}')",
            self.core.max_bytes(),
            self.core.total_bytes(),
            if self.closed { "True" } else { "False" },
            self.core.state().name(),
            self.core.buffer_kind()
        )
    }
}

/// Registers the chunking sink writer on the top-level module.
pub fn register_chunk_writer(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<ChunkWriter>()?;
    Ok(())
}

//! Incremental bounded and encoded writers over owned, fixed-capacity buffers.
//!
//! Each Python class owns one heap-stable buffer and a core `core::fmt::Write` adapter
//! borrowing it for `'static` (dropped before the buffer is released). Writes release the
//! GIL around the core `write_str`; `finish()` consumes the writer and returns an owned
//! result object.

use core::fmt::Write;
use core::ptr::NonNull;

use pyo3::exceptions::{PyOverflowError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyString};

use strfence::stream_encode::{
    BoundedCStrWriter, BoundedJsonWriter, BoundedUrlWriter, BoundedXmlWriter,
};

use crate::error::StreamFinishedError;
use crate::input::with_validated_str;
use crate::results::{BoundedCStrResult, BoundedWriteResult, EncodedWriteResult};
use crate::stream::{allocate_buffer, free_buffer};

/// Owns a heap-stable buffer and a core writer borrowing it for `'static`.
pub struct WriterState<W> {
    inner: Option<W>,
    buf_ptr: NonNull<[u8]>,
}

impl<W> WriterState<W> {
    /// Allocates `capacity` zeroed bytes and constructs the core writer over them.
    pub fn new(
        capacity: usize,
        what: &str,
        build: impl FnOnce(&'static mut [u8]) -> W,
    ) -> PyResult<Self> {
        if capacity > isize::MAX as usize {
            return Err(PyOverflowError::new_err(format!(
                "{what} capacity exceeds isize::MAX"
            )));
        }
        let buf_ptr = allocate_buffer(capacity, what)?;
        // SAFETY: `buf_ptr` stays at a fixed heap address until `Drop`, which drops `inner`
        // (releasing the borrow) before freeing the buffer.
        let buf: &'static mut [u8] = unsafe { &mut *buf_ptr.as_ptr() };
        Ok(Self {
            inner: Some(build(buf)),
            buf_ptr,
        })
    }

    /// Returns the live writer, or the `StreamFinishedError` after `finish()`.
    fn writer(&mut self) -> PyResult<&mut W> {
        match self.inner.as_mut() {
            Some(writer) => Ok(writer),
            None => Err(finished_error()),
        }
    }

    /// Borrows the live writer for read-only metadata (empty slot yields `None`).
    fn peek(&self) -> Option<&W> {
        self.inner.as_ref()
    }

    /// Takes the writer out for `finish()`; later calls fail closed.
    fn take(&mut self) -> PyResult<W> {
        match self.inner.take() {
            Some(writer) => Ok(writer),
            None => Err(finished_error()),
        }
    }
}

impl<W> Drop for WriterState<W> {
    fn drop(&mut self) {
        // Drop `inner` first so the `'static` borrow ends before the buffer is freed.
        self.inner = None;
        // SAFETY: No live borrow of the buffer remains after `inner` was dropped.
        unsafe { free_buffer(self.buf_ptr) };
    }
}

/// Feeds `data` to `writer` with the GIL released; validates byte buffers before any write.
fn write_input<W: Write + Send>(
    py: Python<'_>,
    writer: &mut W,
    data: &Bound<'_, PyAny>,
) -> PyResult<()> {
    with_validated_str(py, data, |s| {
        let _ = writer.write_str(s);
    })
}

fn finished_error() -> PyErr {
    StreamFinishedError::new_err(("writer has already finished",))
}

/// Generates an incremental encoded writer class (`JsonWriter`, `UrlWriter`, `XmlWriter`)
/// with a uniform surface: `capacity`, `written_bytes`, `retained_raw_bytes`, `original_len`,
/// `was_truncated`, `write(data)`, `finish()`.
macro_rules! encoded_writer {
    ($name:ident, $core:ty, $module:literal, $what:literal, $doc:literal) => {
        #[doc = $doc]
        #[pyclass(module = $module)]
        pub struct $name {
            state: WriterState<$core>,
        }

        // SAFETY: The writer owns its buffer exclusively; PyO3 enforces exclusive `&mut`
        // access via `PyClassGuardMut` across Python threads.
        unsafe impl Send for $name {}
        // SAFETY: Shared `&Self` access only reads metadata; mutation requires `&mut`.
        unsafe impl Sync for $name {}

        #[pymethods]
        impl $name {
            /// Creates a writer that encodes into an owned buffer of exactly `capacity` bytes.
            #[new]
            fn new(capacity: usize) -> PyResult<Self> {
                Ok(Self {
                    state: WriterState::new(capacity, $what, <$core>::new)?,
                })
            }

            /// Total encoded byte capacity of the underlying buffer.
            #[getter]
            fn capacity(&self) -> usize {
                self.state.peek().map_or(0, <$core>::capacity)
            }

            /// Encoded bytes written so far.
            #[getter]
            fn written_bytes(&self) -> usize {
                self.state.peek().map_or(0, <$core>::written_bytes)
            }

            /// Raw unencoded input bytes represented by the output written so far.
            #[getter]
            fn retained_raw_bytes(&self) -> usize {
                self.state.peek().map_or(0, <$core>::retained_raw_bytes)
            }

            /// Total raw unencoded bytes passed to this writer, including dropped bytes.
            #[getter]
            fn original_len(&self) -> usize {
                self.state.peek().map_or(0, <$core>::original_len)
            }

            /// Whether encoded output has exceeded `capacity` after encoding.
            #[getter]
            fn was_truncated(&self) -> bool {
                self.state.peek().is_some_and(<$core>::was_truncated)
            }

            /// Appends the encoded form of `data`, stopping atomically at the first scalar
            /// or escape sequence that no longer fits.
            fn write(&mut self, py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<()> {
                let writer = self.state.writer()?;
                write_input(py, writer, data)
            }

            /// Finalizes the encoded output and closes the writer.
            ///
            /// After `finish()` the writer is consumed: `capacity`, `written_bytes`,
            /// `retained_raw_bytes` and `original_len` read 0, `was_truncated` reads `False`,
            /// and the byte accounting lives on the returned result.
            fn finish(&mut self, py: Python<'_>) -> PyResult<EncodedWriteResult> {
                let writer = self.state.take()?;
                let res = writer.finish();
                let bytes = PyBytes::new(py, res.text().as_bytes());
                Ok(EncodedWriteResult::from_encoded_bytes(
                    py,
                    bytes,
                    res.retained_raw_bytes(),
                    res.original_len(),
                    res.was_truncated(),
                ))
            }

            fn __repr__(&self) -> String {
                let (written, original, truncated) = match self.state.peek() {
                    Some(w) => (w.written_bytes(), w.original_len(), w.was_truncated()),
                    None => (0, 0, false),
                };
                format!(
                    "{}(capacity={}, written_bytes={}, original_len={}, was_truncated={})",
                    stringify!($name),
                    self.capacity(),
                    written,
                    original,
                    if truncated { "True" } else { "False" }
                )
            }
        }
    };
}

encoded_writer!(
    JsonWriter,
    BoundedJsonWriter<'static, 'static>,
    "strfence._strfence",
    "JSON writer",
    "Incremental RFC 8259 JSON-escaping bounded writer over an owned buffer."
);
encoded_writer!(
    UrlWriter,
    BoundedUrlWriter<'static, 'static>,
    "strfence._strfence",
    "URL writer",
    "Incremental RFC 3986 percent-encoding bounded writer over an owned buffer."
);
encoded_writer!(
    XmlWriter,
    BoundedXmlWriter<'static, 'static>,
    "strfence._strfence",
    "XML writer",
    "Incremental XML/HTML-escaping bounded writer over an owned buffer."
);

/// Incremental bounded UTF-8 writer with an optional truncation suffix.
#[pyclass(module = "strfence._strfence")]
pub struct BoundedWriter {
    // Declared first so the core writer (borrowing `suffix`) drops before `suffix` is freed.
    state: WriterState<strfence::writer::BoundedWriter<'static, 'static>>,
    suffix: Box<str>,
}

// SAFETY: The writer owns its buffer exclusively; PyO3 enforces exclusive `&mut` access
// via `PyClassGuardMut` across Python threads.
unsafe impl Send for BoundedWriter {}
// SAFETY: Shared `&Self` access only reads metadata; mutation requires `&mut`.
unsafe impl Sync for BoundedWriter {}

#[pymethods]
impl BoundedWriter {
    /// Creates a bounded UTF-8 writer of exactly `capacity` bytes with an optional truncation
    /// `suffix` appended only when output overflows the capacity.
    #[new]
    #[pyo3(signature = (capacity, suffix = ""))]
    fn new(capacity: usize, suffix: &str) -> PyResult<Self> {
        let suffix: Box<str> = Box::from(suffix);
        let state = WriterState::new(capacity, "bounded writer", |buf| {
            // SAFETY: `suffix` lives in `self.suffix` and is dropped after `state`, so the
            // borrowed `&'static str` never outlives its allocation.
            let suffix_ref: &'static str = unsafe { &*(&*suffix as *const str) };
            strfence::writer::BoundedWriter::with_suffix(buf, suffix_ref)
        })?;
        Ok(Self { state, suffix })
    }

    #[getter]
    fn capacity(&self) -> usize {
        self.state
            .peek()
            .map_or(0, strfence::writer::BoundedWriter::capacity)
    }

    /// The configured truncation suffix (appended only when output overflows `capacity`).
    #[getter]
    fn suffix(&self, py: Python<'_>) -> Py<PyString> {
        PyString::new(py, &self.suffix).unbind()
    }

    /// Total formatted bytes passed to the writer, including dropped bytes.
    #[getter]
    fn original_len(&self) -> usize {
        self.state
            .peek()
            .map_or(0, strfence::writer::BoundedWriter::original_len)
    }

    #[getter]
    fn was_truncated(&self) -> bool {
        self.state
            .peek()
            .is_some_and(strfence::writer::BoundedWriter::was_truncated)
    }

    /// Appends `text`, truncating on a Unicode scalar boundary once output exceeds `capacity`
    /// and reserving room for `suffix` only from that point on.
    fn write(&mut self, py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<()> {
        let writer = self.state.writer()?;
        write_input(py, writer, data)
    }

    /// Finalizes the output, appending the suffix when applicable, and closes the writer.
    ///
    /// After `finish()` the writer is consumed: `capacity` and `original_len` read 0,
    /// `was_truncated` reads `False`, and the byte accounting lives on the returned result;
    /// `suffix` keeps reporting its configured value.
    fn finish(&mut self, py: Python<'_>) -> PyResult<BoundedWriteResult> {
        let writer = self.state.take()?;
        let res = writer.finish();
        let bytes = PyBytes::new(py, res.text().as_bytes());
        Ok(BoundedWriteResult::from_encoded_bytes(
            py,
            bytes,
            res.retained_prefix_bytes(),
            res.original_len(),
            res.was_truncated(),
            res.suffix_applied(),
        ))
    }

    fn __repr__(&self) -> String {
        let (original, truncated) = match self.state.peek() {
            Some(w) => (w.original_len(), w.was_truncated()),
            None => (0, false),
        };
        format!(
            "BoundedWriter(capacity={}, original_len={}, was_truncated={})",
            self.capacity(),
            original,
            if truncated { "True" } else { "False" }
        )
    }
}

/// Incremental NUL-terminated C-FFI bounded writer with an optional truncation suffix.
#[pyclass(module = "strfence._strfence")]
pub struct CStrWriter {
    // Declared first so the core writer (borrowing `suffix`) drops before `suffix` is freed.
    state: WriterState<BoundedCStrWriter<'static, 'static>>,
    suffix: Box<str>,
    nul_sanitized: bool,
}

// SAFETY: The writer owns its buffer exclusively; PyO3 enforces exclusive `&mut` access
// via `PyClassGuardMut` across Python threads.
unsafe impl Send for CStrWriter {}
// SAFETY: Shared `&Self` access only reads metadata; mutation requires `&mut`.
unsafe impl Sync for CStrWriter {}

#[pymethods]
impl CStrWriter {
    /// Creates a C-FFI writer reserving one trailing `\0` byte whenever `capacity > 0`.
    /// `nul_sanitized=False` stops before the first interior `\0`; `True` replaces each
    /// interior `\0` with U+FFFD. `suffix` is appended before the `\0` only when the payload
    /// capacity (`capacity - 1`), never an interior `\0` stop, truncates the output and the
    /// suffix fits it; its room is reserved only once output overflows. `suffix` must not
    /// contain `\0`.
    #[new]
    #[pyo3(signature = (capacity, nul_sanitized = false, suffix = ""))]
    fn new(capacity: usize, nul_sanitized: bool, suffix: &str) -> PyResult<Self> {
        if suffix.as_bytes().contains(&0) {
            return Err(PyValueError::new_err("suffix must not contain NUL"));
        }
        let suffix: Box<str> = Box::from(suffix);
        let state = WriterState::new(capacity, "C string writer", |buf| {
            // SAFETY: `suffix` lives in `self.suffix` and is dropped after `state`, so the
            // borrowed `&'static str` never outlives its allocation.
            let suffix_ref: &'static str = unsafe { &*(&*suffix as *const str) };
            if nul_sanitized {
                BoundedCStrWriter::nul_sanitized_with_suffix(buf, suffix_ref)
            } else {
                BoundedCStrWriter::until_nul_with_suffix(buf, suffix_ref)
            }
        })?;
        Ok(Self {
            state,
            suffix,
            nul_sanitized,
        })
    }

    #[getter]
    fn capacity(&self) -> usize {
        self.state.peek().map_or(0, BoundedCStrWriter::capacity)
    }

    /// Maximum payload bytes before the trailing `\0` (`capacity - 1`). A non-empty `suffix`
    /// is carved out of this capacity only once output overflows.
    #[getter]
    fn payload_capacity(&self) -> usize {
        self.state
            .peek()
            .map_or(0, BoundedCStrWriter::payload_capacity)
    }

    /// The configured truncation suffix (appended only when the payload capacity truncates
    /// the output).
    #[getter]
    fn suffix(&self, py: Python<'_>) -> Py<PyString> {
        PyString::new(py, &self.suffix).unbind()
    }

    #[getter]
    fn written_bytes(&self) -> usize {
        self.state
            .peek()
            .map_or(0, BoundedCStrWriter::written_bytes)
    }

    #[getter]
    fn retained_raw_bytes(&self) -> usize {
        self.state
            .peek()
            .map_or(0, BoundedCStrWriter::retained_raw_bytes)
    }

    #[getter]
    fn original_len(&self) -> usize {
        self.state.peek().map_or(0, BoundedCStrWriter::original_len)
    }

    #[getter]
    fn was_truncated(&self) -> bool {
        self.state
            .peek()
            .is_some_and(BoundedCStrWriter::was_truncated)
    }

    #[getter]
    fn had_nul(&self) -> bool {
        self.state.peek().is_some_and(BoundedCStrWriter::had_nul)
    }

    /// Whether this writer replaces interior `\0` with U+FFFD instead of stopping.
    #[getter]
    const fn nul_sanitized(&self) -> bool {
        self.nul_sanitized
    }

    /// Appends `data`, stopping before an interior `\0` (or replacing it with U+FFFD) and
    /// truncating on a Unicode scalar boundary once the payload overflows, reserving room for
    /// `suffix` only from that point on.
    fn write(&mut self, py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<()> {
        let writer = self.state.writer()?;
        write_input(py, writer, data)
    }

    /// Writes the truncation suffix when applicable, then the trailing `\0` (when
    /// `capacity > 0`), and closes the writer.
    ///
    /// After `finish()` the writer is consumed: `capacity`, `payload_capacity`,
    /// `written_bytes`, `retained_raw_bytes` and `original_len` read 0, `was_truncated`
    /// and `had_nul` read `False`, and the byte accounting lives on the returned result;
    /// `suffix` and `nul_sanitized` keep reporting their configured values.
    fn finish(&mut self, py: Python<'_>) -> PyResult<BoundedCStrResult> {
        let writer = self.state.take()?;
        let res = writer.finish();
        let bytes = PyBytes::new(py, res.text().as_bytes());
        let bytes_with_nul = PyBytes::new(py, res.bytes_with_nul());
        Ok(BoundedCStrResult::from_encoded_bytes(
            py,
            bytes,
            bytes_with_nul,
            res.retained_raw_bytes(),
            res.original_len(),
            res.was_truncated(),
            res.nul_terminated(),
            res.had_nul(),
            res.suffix_applied(),
        ))
    }

    fn __repr__(&self) -> String {
        let (written, original, truncated, had_nul) = match self.state.peek() {
            Some(w) => (
                w.written_bytes(),
                w.original_len(),
                w.was_truncated(),
                w.had_nul(),
            ),
            None => (0, 0, false, false),
        };
        format!(
            "CStrWriter(capacity={}, written_bytes={}, original_len={}, was_truncated={}, nul_sanitized={}, had_nul={})",
            self.capacity(),
            written,
            original,
            if truncated { "True" } else { "False" },
            if self.nul_sanitized { "True" } else { "False" },
            if had_nul { "True" } else { "False" }
        )
    }
}

/// `strfence.writer` submodule: the plain bounded UTF-8 writer.
#[pymodule]
pub mod writer {
    #[pymodule_export]
    use super::BoundedWriter;
}

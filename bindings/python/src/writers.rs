//! Incremental bounded and encoded writers over owned, fixed-capacity buffers.
//!
//! Each Python class owns one heap-stable buffer, a heap-stable suffix and a core
//! `core::fmt::Write` adapter borrowing both for `'static` (dropped before them). Writes release the
//! GIL around the core `write_str`; `finish()` consumes the writer and returns an owned
//! result object.

use core::fmt::Write;

use pyo3::exceptions::{PyOverflowError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyString;

use strfence::stream_encode::{
    BoundedCStrWriter, BoundedJsonWriter, BoundedUrlWriter, BoundedXmlWriter,
};

use crate::error::StreamFinishedError;
use crate::input::{extract_suffix, with_validated_str};
use crate::results::{
    BoundedCStrResult, BoundedWriteResult, EncodedWriteResult, new_py_bytes, new_py_str,
};
use crate::scratch::{Stable, zeroed_buffer};

/// Owns a heap-stable buffer and suffix, and a core writer borrowing them for `'static`.
pub struct WriterState<W> {
    // Declared first: fields drop in order, so the borrows end before the allocations are freed.
    inner: Option<W>,
    _buf: Stable<[u8]>,
    suffix: Stable<str>,
}

impl<W> WriterState<W> {
    /// Allocates `capacity` zeroed bytes and constructs the core writer over them and `suffix`.
    pub fn new(
        capacity: usize,
        what: &str,
        suffix: Box<str>,
        build: impl FnOnce(&'static mut [u8], &'static str) -> W,
    ) -> PyResult<Self> {
        if capacity > isize::MAX as usize {
            return Err(PyOverflowError::new_err(format!(
                "{what} capacity exceeds isize::MAX"
            )));
        }
        let mut buf = zeroed_buffer(capacity, what)?;
        let suffix = Stable::new(suffix);
        // SAFETY: `inner` drops before `buf` and `suffix`, and nothing else ever borrows `buf`.
        let inner = unsafe { build(buf.borrow_mut(), suffix.borrow()) };
        Ok(Self {
            inner: Some(inner),
            _buf: buf,
            suffix,
        })
    }

    /// Copies the configured suffix into a new Python `str`.
    fn suffix(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        // SAFETY: The borrow ends with this call.
        let suffix = unsafe { self.suffix.borrow() };
        Ok(new_py_str(py, suffix.as_bytes())?.unbind())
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
/// with a uniform surface: `capacity`, `suffix`, `written_bytes`, `retained_raw_bytes`,
/// `original_len`, `was_truncated`, `write(data)`, `finish()`.
macro_rules! encoded_writer {
    ($name:ident, $core:ty, $module:literal, $what:literal, $doc:literal) => {
        #[doc = $doc]
        #[pyclass(module = $module)]
        pub struct $name {
            state: WriterState<$core>,
        }

        #[pymethods]
        impl $name {
            /// Creates a writer that encodes into an owned buffer of exactly `capacity` bytes.
            ///
            /// `suffix` is appended verbatim, not encoded, only when the encoded output
            /// overflows `capacity`, and only then is room reserved for it. A suffix longer
            /// than `capacity` is never appended, and overflowing output then retains nothing.
            #[new]
            #[pyo3(signature = (capacity, suffix = Box::default()))]
            #[pyo3(text_signature = "(capacity, suffix='')")]
            fn new(
                capacity: usize,
                #[pyo3(from_py_with = extract_suffix)] suffix: Box<str>,
            ) -> PyResult<Self> {
                Ok(Self {
                    state: WriterState::new(capacity, $what, suffix, <$core>::with_suffix)?,
                })
            }

            /// Total encoded byte capacity of the underlying buffer.
            #[getter]
            fn capacity(&self) -> usize {
                self.state.peek().map_or(0, <$core>::capacity)
            }

            /// The configured truncation suffix (appended only when output overflows `capacity`).
            #[getter]
            fn suffix(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
                self.state.suffix(py)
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
            /// or escape sequence that no longer fits and reserving room for `suffix` only
            /// from that point on.
            fn write(&mut self, py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<()> {
                let writer = self.state.writer()?;
                write_input(py, writer, data)
            }

            /// Finalizes the encoded output, appending the suffix when applicable, and closes
            /// the writer.
            ///
            /// After `finish()` the writer is consumed: `capacity`, `written_bytes`,
            /// `retained_raw_bytes` and `original_len` read 0, `was_truncated` reads `False`,
            /// and the byte accounting lives on the returned result; `suffix` keeps reporting
            /// its configured value.
            fn finish(&mut self, py: Python<'_>) -> PyResult<EncodedWriteResult> {
                let writer = self.state.take()?;
                let res = writer.finish();
                let bytes = new_py_bytes(py, res.text().as_bytes())?;
                Ok(EncodedWriteResult::from_encoded_bytes(
                    py,
                    bytes,
                    res.retained_raw_bytes(),
                    res.original_len(),
                    res.was_truncated(),
                    res.suffix_applied(),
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
    "Incremental RFC 8259 JSON-escaping bounded writer with an optional truncation suffix."
);
encoded_writer!(
    UrlWriter,
    BoundedUrlWriter<'static, 'static>,
    "strfence._strfence",
    "URL writer",
    "Incremental RFC 3986 percent-encoding bounded writer with an optional truncation suffix."
);
encoded_writer!(
    XmlWriter,
    BoundedXmlWriter<'static, 'static>,
    "strfence._strfence",
    "XML writer",
    "Incremental XML/HTML-escaping bounded writer with an optional truncation suffix."
);

/// Incremental bounded UTF-8 writer with an optional truncation suffix.
#[pyclass(module = "strfence._strfence")]
pub struct BoundedWriter {
    state: WriterState<strfence::writer::BoundedWriter<'static, 'static>>,
}

#[pymethods]
impl BoundedWriter {
    /// Creates a bounded UTF-8 writer of exactly `capacity` bytes with an optional truncation
    /// `suffix` appended only when output overflows the capacity.
    #[new]
    #[pyo3(
        signature = (capacity, suffix = Box::default()),
        text_signature = "(capacity, suffix='')"
    )]
    fn new(
        capacity: usize,
        #[pyo3(from_py_with = extract_suffix)] suffix: Box<str>,
    ) -> PyResult<Self> {
        Ok(Self {
            state: WriterState::new(
                capacity,
                "bounded writer",
                suffix,
                strfence::writer::BoundedWriter::with_suffix,
            )?,
        })
    }

    #[getter]
    fn capacity(&self) -> usize {
        self.state
            .peek()
            .map_or(0, strfence::writer::BoundedWriter::capacity)
    }

    /// The configured truncation suffix (appended only when output overflows `capacity`).
    #[getter]
    fn suffix(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        self.state.suffix(py)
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
        let bytes = new_py_bytes(py, res.text().as_bytes())?;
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
    state: WriterState<BoundedCStrWriter<'static, 'static>>,
    nul_sanitized: bool,
}

#[pymethods]
impl CStrWriter {
    /// Creates a C-FFI writer reserving one trailing `\0` byte whenever `capacity > 0`.
    /// `nul_sanitized=False` stops before the first interior `\0`; `True` replaces each
    /// interior `\0` with U+FFFD. `suffix` is appended before the `\0` only when the payload
    /// capacity (`capacity - 1`), never an interior `\0` stop, truncates the output and the
    /// suffix fits it; its room is reserved only once output overflows. `suffix` must not
    /// contain `\0`.
    #[new]
    #[pyo3(
        signature = (capacity, nul_sanitized = false, suffix = Box::default()),
        text_signature = "(capacity, nul_sanitized=False, suffix='')"
    )]
    fn new(
        capacity: usize,
        nul_sanitized: bool,
        #[pyo3(from_py_with = extract_suffix)] suffix: Box<str>,
    ) -> PyResult<Self> {
        if suffix.as_bytes().contains(&0) {
            return Err(PyValueError::new_err("suffix must not contain NUL"));
        }
        let build = if nul_sanitized {
            BoundedCStrWriter::nul_sanitized_with_suffix
        } else {
            BoundedCStrWriter::until_nul_with_suffix
        };
        Ok(Self {
            state: WriterState::new(capacity, "C string writer", suffix, build)?,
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
    fn suffix(&self, py: Python<'_>) -> PyResult<Py<PyString>> {
        self.state.suffix(py)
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

    /// Whether an interior `\0` stopped the output, or, with `nul_sanitized`, whether the output
    /// retained so far contains a replaced `\0`.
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
        let bytes = new_py_bytes(py, res.text().as_bytes())?;
        let bytes_with_nul = new_py_bytes(py, res.bytes_with_nul())?;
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

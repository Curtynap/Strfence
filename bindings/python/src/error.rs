//! Structured, payload-free Python exceptions for `strfence`.

use pyo3::create_exception;
use pyo3::exceptions::{
    PyMemoryError, PyOverflowError, PyUnicodeDecodeError, PyUnicodeEncodeError, PyValueError,
};
use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::types::PyList;
use strfence::ChunkError as CoreChunkError;
use strfence::markdown::MarkdownChunkError;
use strfence::stream::{StreamChunkError, StreamUtf8Error};

create_exception!(
    strfence,
    StrfenceError,
    PyValueError,
    "Base exception for strfence validation, chunking, and streaming errors."
);

create_exception!(
    strfence,
    StrfenceUtf8Error,
    StrfenceError,
    "Raised when strict UTF-8 validation fails; exposes `valid_up_to` and `error_len`."
);

create_exception!(
    strfence,
    ChunkError,
    StrfenceError,
    "Base exception for lossless UTF-8 chunking errors."
);

create_exception!(
    strfence,
    ZeroLimitError,
    ChunkError,
    "Raised when a zero byte chunk limit is passed to `chunk()` or `chunk_markdown()`."
);

create_exception!(
    strfence,
    CharacterTooWideError,
    ChunkError,
    "Raised when a Unicode scalar exceeds the chunk byte limit."
);

create_exception!(
    strfence,
    LimitTooSmallError,
    ChunkError,
    "Raised when a Unicode scalar or a fenced code block needs a larger limit than the one passed to `chunk_markdown()`; exposes `offset`, `required`, and `limit`. `required` is the smallest limit for the text at `offset`; later text can need more, so retry in a loop."
);

create_exception!(
    strfence,
    BufferTooSmallError,
    StrfenceError,
    "Raised when a streaming chunker limit is smaller than 4 bytes, or when a caller-supplied `buffer=` bytearray is shorter than `max_bytes`; exposes `provided` (the offending size)."
);

create_exception!(
    strfence,
    StreamFinishedError,
    StrfenceError,
    "Raised when pushing, flushing, or finishing a stream that has already finished."
);

create_exception!(
    strfence,
    InputLimitExceededError,
    StrfenceError,
    "Raised when a reader stream exceeds the caller-supplied `max_input_bytes`; exposes `max_input_bytes`."
);

/// Builds an `InputLimitExceededError` carrying only the configured ceiling.
pub fn input_limit_exceeded_to_py(py: Python<'_>, max_input_bytes: u64) -> PyErr {
    let err = InputLimitExceededError::new_err((format!(
        "input exceeds the {max_input_bytes}-byte limit"
    ),));
    let _ = err.value(py).setattr("max_input_bytes", max_input_bytes);
    err
}

/// Builds a `StrfenceUtf8Error` with structured offset metadata and zero payload text.
pub fn make_utf8_err(
    py: Python<'_>,
    valid_up_to: u64,
    error_len: Option<u8>,
    chunks: Option<&Bound<'_, PyList>>,
) -> PyErr {
    let msg = match error_len {
        Some(len) => format!("invalid utf-8 sequence of {len} bytes from index {valid_up_to}"),
        None => format!("incomplete utf-8 byte sequence from index {valid_up_to}"),
    };
    let err = StrfenceUtf8Error::new_err((msg,));
    let exc = err.value(py);
    let _ = exc.setattr("valid_up_to", valid_up_to);
    let _ = exc.setattr("error_len", error_len);
    if let Some(emitted) = chunks {
        let _ = exc.setattr("chunks", emitted);
    } else {
        let _ = exc.setattr("chunks", PyList::empty(py));
    }
    err
}

/// Why an input could not be read as strict UTF-8 text.
pub enum ReadError {
    Utf8 {
        valid_up_to: u64,
        error_len: Option<u8>,
    },
    /// There was no memory for a private copy.
    OutOfMemory,
}

impl ReadError {
    pub fn into_py(self, py: Python<'_>) -> PyErr {
        match self {
            Self::Utf8 {
                valid_up_to,
                error_len,
            } => make_utf8_err(py, valid_up_to, error_len, None),
            Self::OutOfMemory => PyMemoryError::new_err("failed to allocate a copy of the input"),
        }
    }
}

impl From<core::str::Utf8Error> for ReadError {
    fn from(err: core::str::Utf8Error) -> Self {
        Self::Utf8 {
            valid_up_to: err.valid_up_to() as u64,
            error_len: err.error_len().and_then(|n| u8::try_from(n).ok()),
        }
    }
}

impl From<StreamUtf8Error> for ReadError {
    fn from(err: StreamUtf8Error) -> Self {
        Self::Utf8 {
            valid_up_to: err.valid_up_to(),
            error_len: err.error_len(),
        }
    }
}

/// Converts a `core::str::Utf8Error` into `StrfenceUtf8Error`.
pub fn utf8_error_to_py(py: Python<'_>, err: core::str::Utf8Error) -> PyErr {
    ReadError::from(err).into_py(py)
}

/// Converts a `StreamUtf8Error` into `StrfenceUtf8Error`.
pub fn stream_utf8_error_to_py(
    py: Python<'_>,
    err: StreamUtf8Error,
    chunks: Option<&Bound<'_, PyList>>,
) -> PyErr {
    make_utf8_err(py, err.valid_up_to(), err.error_len(), chunks)
}

/// Converts a `strfence::ChunkError` into the matching structured Python exception.
pub fn chunk_error_to_py(py: Python<'_>, err: CoreChunkError) -> PyErr {
    match err {
        CoreChunkError::ZeroLimit => {
            ZeroLimitError::new_err(("chunk size must be at least one byte",))
        }
        CoreChunkError::InvalidUtf8(utf8_err) => utf8_error_to_py(py, utf8_err),
        CoreChunkError::CharacterTooWide {
            offset,
            required,
            limit,
        } => {
            let msg = format!(
                "character at byte offset {offset} needs {required} bytes, exceeding the {limit}-byte chunk limit"
            );
            let py_err = CharacterTooWideError::new_err((msg,));
            let exc = py_err.value(py);
            let _ = exc.setattr("offset", offset);
            let _ = exc.setattr("required", required);
            let _ = exc.setattr("limit", limit);
            py_err
        }
    }
}

/// Converts a `MarkdownChunkError` into the matching structured Python exception.
pub fn markdown_chunk_error_to_py(py: Python<'_>, err: MarkdownChunkError) -> PyErr {
    match err {
        MarkdownChunkError::ZeroLimit => chunk_error_to_py(py, CoreChunkError::ZeroLimit),
        MarkdownChunkError::InvalidUtf8(utf8_err) => utf8_error_to_py(py, utf8_err),
        MarkdownChunkError::LimitTooSmall {
            offset,
            required,
            limit,
        } => {
            let py_err = LimitTooSmallError::new_err((err.to_string(),));
            let exc = py_err.value(py);
            let _ = exc.setattr("offset", offset);
            let _ = exc.setattr("required", required);
            let _ = exc.setattr("limit", limit);
            py_err
        }
    }
}

/// Converts a `StreamChunkError` into the matching structured Python exception.
pub fn stream_chunk_error_to_py(
    py: Python<'_>,
    err: StreamChunkError,
    chunks: Option<&Bound<'_, PyList>>,
) -> PyErr {
    match err {
        StreamChunkError::BufferTooSmall { provided } => {
            let msg = format!("live UTF-8 chunking requires at least 4 bytes, got {provided}");
            let py_err = BufferTooSmallError::new_err((msg,));
            let _ = py_err.value(py).setattr("provided", provided);
            py_err
        }
        StreamChunkError::InvalidUtf8(utf8_err) => stream_utf8_error_to_py(py, utf8_err, chunks),
        StreamChunkError::OffsetOverflow => {
            PyOverflowError::new_err("stream length would exceed u64::MAX bytes")
        }
        StreamChunkError::Finished => {
            StreamFinishedError::new_err(("stream has already finished",))
        }
    }
}

/// Replaces `UnicodeEncodeError` objects holding the original input string with a
/// payload-free `UnicodeEncodeError` carrying only offset metadata.
pub fn sanitize_unicode_encode_error(py: Python<'_>, err: PyErr) -> PyErr {
    if !err.is_instance_of::<PyUnicodeEncodeError>(py) {
        return err;
    }
    let exc_ptr = err.value(py).as_ptr();
    let mut start: ffi::Py_ssize_t = 0;
    let mut end: ffi::Py_ssize_t = 0;
    // SAFETY: `exc_ptr` was just verified to be an instance of `UnicodeEncodeError`.
    let (start_ok, end_ok) = unsafe {
        (
            ffi::PyUnicodeEncodeError_GetStart(exc_ptr, &mut start) == 0,
            ffi::PyUnicodeEncodeError_GetEnd(exc_ptr, &mut end) == 0,
        )
    };
    let safe_start = if start_ok && start >= 0 {
        start as usize
    } else {
        0
    };
    let safe_end = if end_ok && end >= start {
        end as usize
    } else {
        safe_start
    };
    PyErr::new::<PyUnicodeEncodeError, _>((
        "utf-8",
        "",
        safe_start,
        safe_end,
        "surrogates not allowed",
    ))
}

/// Replaces a `UnicodeDecodeError` holding the input with one that keeps only its offsets and
/// reason. An error handler's own exception type passes through unchanged.
pub fn sanitize_unicode_decode_error(py: Python<'_>, err: PyErr) -> PyErr {
    let exc = err.value(py);
    if !exc.is_exact_instance_of::<PyUnicodeDecodeError>() {
        return err;
    }
    let fields = || -> PyResult<(isize, isize, String)> {
        Ok((
            exc.getattr("start")?.extract()?,
            exc.getattr("end")?.extract()?,
            exc.getattr("reason")?.extract()?,
        ))
    };
    match fields() {
        Ok((start, end, reason)) => {
            PyErr::new::<PyUnicodeDecodeError, _>(("utf-8", b"", start, end, reason))
        }
        Err(err) => err,
    }
}

/// Registers all strfence exception types on the Python module.
pub fn register_exceptions(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add("StrfenceError", py.get_type::<StrfenceError>())?;
    m.add("StrfenceUtf8Error", py.get_type::<StrfenceUtf8Error>())?;
    m.add("ChunkError", py.get_type::<ChunkError>())?;
    m.add("ZeroLimitError", py.get_type::<ZeroLimitError>())?;
    m.add(
        "CharacterTooWideError",
        py.get_type::<CharacterTooWideError>(),
    )?;
    m.add("LimitTooSmallError", py.get_type::<LimitTooSmallError>())?;
    m.add("BufferTooSmallError", py.get_type::<BufferTooSmallError>())?;
    m.add("StreamFinishedError", py.get_type::<StreamFinishedError>())?;
    m.add(
        "InputLimitExceededError",
        py.get_type::<InputLimitExceededError>(),
    )?;
    Ok(())
}

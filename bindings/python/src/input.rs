//! Zero-copy input extraction for `str` (PEP 393 ASCII / cached UTF-8) and
//! 1D C-contiguous `PyBuffer<u8>` (`bytes`, `bytearray`, `memoryview`), plus GIL release.

use core::ptr::NonNull;

use pyo3::buffer::PyUntypedBuffer;
use pyo3::exceptions::{PyBufferError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyBytesMethods, PyString, PyStringData, PyStringMethods};

use crate::error::{sanitize_unicode_encode_error, utf8_error_to_py};
use crate::results::RetainedText;

/// `Send`-safe view of a pinned immutable byte slice held across `py.detach`.
#[derive(Clone, Copy)]
pub(crate) struct SendBytes {
    ptr: *const u8,
    len: usize,
}

// SAFETY: Callers keep the backing `Py<PyString>`, `Py<PyBytes>`, or pinned `PyUntypedBuffer`
// alive on the stack across `py.detach` and never construct overlapping `&mut`.
unsafe impl Send for SendBytes {}

impl SendBytes {
    #[inline]
    pub(crate) fn from_slice(slice: &[u8]) -> Self {
        Self {
            ptr: slice.as_ptr(),
            len: slice.len(),
        }
    }

    #[inline]
    pub(crate) fn from_raw(ptr: *const u8, len: usize) -> Self {
        Self { ptr, len }
    }

    #[inline]
    pub(crate) unsafe fn as_bytes(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            // SAFETY: Caller guarantees `self.ptr` is valid for `self.len` readable bytes.
            unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
        }
    }

    #[inline]
    pub(crate) unsafe fn as_str(&self) -> &str {
        // SAFETY: Caller guarantees `self.as_bytes()` is valid UTF-8.
        unsafe { core::str::from_utf8_unchecked(self.as_bytes()) }
    }
}

/// `Send`-safe view of a pinned writable byte slice held across `py.detach`.
#[derive(Clone, Copy)]
struct SendMutBytes {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: Callers hold an exclusive pinned `PyBuffer<u8>` on `dst` across `py.detach`
// and resolve any memory overlap with `src` before entering `py.detach`.
unsafe impl Send for SendMutBytes {}

impl SendMutBytes {
    #[inline]
    unsafe fn as_mut_slice(&mut self) -> &mut [u8] {
        if self.len == 0 {
            &mut []
        } else {
            // SAFETY: Caller guarantees `self.ptr` is valid for `self.len` writable bytes.
            unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
        }
    }
}

/// Validates that `buf` is a 1-dimensional, C-contiguous, unit-stride `u8` buffer
/// without indirect suboffsets.
pub fn validate_1d_u8_buffer(buf: &PyUntypedBuffer) -> PyResult<()> {
    buf.as_typed::<u8>()?;
    if buf.suboffsets().is_some() {
        return Err(PyBufferError::new_err(
            "buffer suboffsets are not supported",
        ));
    }
    if buf.dimensions() != 1 {
        return Err(PyBufferError::new_err(
            "expected a 1-dimensional byte buffer",
        ));
    }
    if !buf.is_c_contiguous() || buf.strides() != [1] {
        return Err(PyBufferError::new_err(
            "expected a C-contiguous byte buffer with unit stride",
        ));
    }
    Ok(())
}

/// Validates that `buf` is a 1D C-contiguous unit-stride byte buffer of at least `min_len` bytes.
pub fn validate_1d_u8_buffer_for_slice(
    py: Python<'_>,
    obj: &Bound<'_, PyAny>,
    min_len: usize,
) -> PyResult<()> {
    if let Ok(py_bytes) = obj.cast::<PyBytes>() {
        let len = py_bytes.as_bytes().len();
        if len < min_len {
            return Err(PyValueError::new_err(format!(
                "buffer length {len} is smaller than slice end {min_len}"
            )));
        }
        return Ok(());
    }

    let buf = PyUntypedBuffer::get(obj)?;
    let check = validate_1d_u8_buffer(&buf).and_then(|()| {
        let len = buf.len_bytes();
        if len < min_len {
            Err(PyValueError::new_err(format!(
                "buffer length {len} is smaller than slice end {min_len}"
            )))
        } else {
            Ok(())
        }
    });
    buf.release(py);
    check
}

/// Acquires `buf` as a validated 1D C-contiguous `u8` `PyUntypedBuffer`, releasing it immediately
/// if validation fails.
pub fn acquire_1d_u8_buffer(py: Python<'_>, obj: &Bound<'_, PyAny>) -> PyResult<PyUntypedBuffer> {
    let buf = PyUntypedBuffer::get(obj)?;
    if let Err(err) = validate_1d_u8_buffer(&buf) {
        buf.release(py);
        return Err(err);
    }
    Ok(buf)
}

/// Extracts a `(SendBytes, is_ascii)` view from `py_str` using PEP 393 ASCII fast path
/// or CPython's cached UTF-8 buffer, sanitizing surrogate errors to avoid leaking payload text.
pub(crate) fn extract_py_str_view(
    py: Python<'_>,
    py_str: &Bound<'_, PyString>,
) -> PyResult<(Py<PyString>, SendBytes, bool)> {
    // SAFETY: `py_str` is a valid GIL-bound `PyString` and we only inspect its canonical data.
    if let Ok(PyStringData::Ucs1(raw)) = unsafe { py_str.data() } {
        if raw.is_ascii() {
            let keep = py_str.clone().unbind();
            return Ok((keep, SendBytes::from_slice(raw), true));
        }
    }

    let keep = py_str.clone().unbind();
    let utf8 = keep
        .to_str(py)
        .map_err(|err| sanitize_unicode_encode_error(py, err))?;
    let view = SendBytes::from_slice(utf8.as_bytes());
    Ok((keep, view, false))
}

/// Runs a clamping operation over `str` or a 1D byte buffer (`bytes`/`bytearray`/`memoryview`),
/// releasing the GIL during UTF-8 validation and single-pass clamping.
pub fn run_clamp<M, FStr, FBytes, R, FBuild>(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    on_str: FStr,
    on_bytes: FBytes,
    build: FBuild,
) -> PyResult<R>
where
    M: Send,
    FStr: FnOnce(&str, bool) -> (usize, usize, M) + Send,
    FBytes: FnOnce(&[u8]) -> Result<(usize, usize, M), core::str::Utf8Error> + Send,
    FBuild: FnOnce(RetainedText, usize, usize, M) -> R,
{
    if let Ok(py_str) = data.cast::<PyString>() {
        let (keep, view, is_ascii) = extract_py_str_view(py, py_str)?;
        let (end, original_len, meta) = py.detach(move || {
            // SAFETY: `keep` stays alive until after `py.detach` returns.
            let s = unsafe { view.as_str() };
            on_str(s, is_ascii)
        });
        // SAFETY: `keep` is still alive and its UTF-8 buffer is immutable.
        let s = unsafe { view.as_str() };
        let retained = RetainedText::from_py_str_slice(keep, s, end);
        return Ok(build(retained, end, original_len, meta));
    }

    if let Ok(py_bytes) = data.cast::<PyBytes>() {
        let keep = py_bytes.clone().unbind();
        let raw = keep.as_bytes(py);
        let view = SendBytes::from_slice(raw);
        let result = py.detach(move || {
            // SAFETY: `keep` stays alive until after `py.detach` returns.
            let bytes = unsafe { view.as_bytes() };
            on_bytes(bytes)
        });
        let (end, original_len, meta) = result.map_err(|err| utf8_error_to_py(py, err))?;
        let retained = RetainedText::from_py_bytes_slice(py, keep, end);
        return Ok(build(retained, end, original_len, meta));
    }

    let buf = acquire_1d_u8_buffer(py, data)?;
    let view = SendBytes::from_raw(buf.buf_ptr().cast::<u8>(), buf.len_bytes());
    let result = py.detach(move || {
        // SAFETY: `buf` pins the exporter until `buf.release(py)` below.
        let bytes = unsafe { view.as_bytes() };
        on_bytes(bytes)
    });
    let retained_res = match result {
        Ok((end, original_len, meta)) => {
            // Snapshot only the retained prefix while `buf` is still pinned so later
            // mutations or `memoryview.release()` cannot affect `result.text`.
            // SAFETY: `buf` is still pinned and `end <= view.len` was validated UTF-8.
            let slice = unsafe { view.as_bytes() };
            let retained = RetainedText::from_validated_bytes(slice, end);
            Ok(build(retained, end, original_len, meta))
        }
        Err(err) => Err(utf8_error_to_py(py, err)),
    };
    buf.release(py);
    retained_res
}

/// Runs a pure read-only query (`len`, `needs_quoting`, `hygiene`, etc.) over `str` or a 1D
/// byte buffer, releasing the GIL around validation and scanning.
pub fn run_inspect<T, FStr, FBytes>(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    on_str: FStr,
    on_bytes: FBytes,
) -> PyResult<T>
where
    T: Send,
    FStr: FnOnce(&str, bool) -> T + Send,
    FBytes: FnOnce(&[u8]) -> Result<T, core::str::Utf8Error> + Send,
{
    if let Ok(py_str) = data.cast::<PyString>() {
        let (keep, view, is_ascii) = extract_py_str_view(py, py_str)?;
        let out = py.detach(move || {
            // SAFETY: `keep` stays alive until after `py.detach` returns.
            let s = unsafe { view.as_str() };
            on_str(s, is_ascii)
        });
        drop(keep);
        return Ok(out);
    }

    if let Ok(py_bytes) = data.cast::<PyBytes>() {
        let keep = py_bytes.clone().unbind();
        let view = SendBytes::from_slice(keep.as_bytes(py));
        let out = py.detach(move || {
            // SAFETY: `keep` stays alive until after `py.detach` returns.
            let bytes = unsafe { view.as_bytes() };
            on_bytes(bytes)
        });
        drop(keep);
        return out.map_err(|err| utf8_error_to_py(py, err));
    }

    let buf = acquire_1d_u8_buffer(py, data)?;
    let view = SendBytes::from_raw(buf.buf_ptr().cast::<u8>(), buf.len_bytes());
    let out = py.detach(move || {
        // SAFETY: `buf` pins the exporter until `buf.release(py)` below.
        let bytes = unsafe { view.as_bytes() };
        on_bytes(bytes)
    });
    buf.release(py);
    out.map_err(|err| utf8_error_to_py(py, err))
}

/// Runs a read-only native byte-buffer closure over `bytes`, `bytearray`, `memoryview`, or
/// any 1D C-contiguous `u8` buffer while releasing the GIL.
pub fn with_read_bytes<T, F>(py: Python<'_>, data: &Bound<'_, PyAny>, f: F) -> PyResult<T>
where
    T: Send,
    F: FnOnce(&[u8]) -> T + Send,
{
    with_read_bytes_disjoint(py, data, None, f)
}

/// Runs `f` over `data` like [`with_read_bytes`], but refuses any buffer whose bytes overlap
/// the address range `exclude` (`Some((start, len))`) with `BufferError` before `f` runs: the
/// chunkers hold their borrowed scratch as a live `&'static mut [u8]`, so reading it back as
/// input would alias it. The test runs on the same export `f` reads through, so nothing can
/// move the input between the check and the read.
pub fn with_read_bytes_disjoint<T, F>(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    exclude: Option<(*const u8, usize)>,
    f: F,
) -> PyResult<T>
where
    T: Send,
    F: FnOnce(&[u8]) -> T + Send,
{
    // Immutable `bytes` never share storage with a `bytearray`, so only exporters need the check.
    if let Ok(py_bytes) = data.cast::<PyBytes>() {
        let keep = py_bytes.clone().unbind();
        let view = SendBytes::from_slice(keep.as_bytes(py));
        let out = py.detach(move || {
            // SAFETY: `keep` stays alive until after `py.detach` returns.
            let bytes = unsafe { view.as_bytes() };
            f(bytes)
        });
        drop(keep);
        return Ok(out);
    }

    let buf = acquire_1d_u8_buffer(py, data)?;
    let ptr: *const u8 = buf.buf_ptr().cast::<u8>();
    let len = buf.len_bytes();
    if let Some((exclude_ptr, exclude_len)) = exclude {
        if ranges_overlap(ptr, len, exclude_ptr, exclude_len) {
            buf.release(py);
            return Err(PyBufferError::new_err(
                "input buffer overlaps the chunker's borrowed scratch buffer",
            ));
        }
    }
    let view = SendBytes::from_raw(ptr, len);
    let out = py.detach(move || {
        // SAFETY: `buf` pins the exporter until `buf.release(py)` below.
        let bytes = unsafe { view.as_bytes() };
        f(bytes)
    });
    buf.release(py);
    Ok(out)
}

/// Runs `f` exactly once over a validated `&str` view of `data` while releasing the GIL.
///
/// `str` input uses the PEP 393 / cached UTF-8 view; byte buffers are validated as strict UTF-8
/// *before* `f` runs, so a write either happens atomically or raises without side effects.
/// The single closure lets callers hand `f` an exclusive `&mut` writer.
pub fn with_validated_str<R, F>(py: Python<'_>, data: &Bound<'_, PyAny>, f: F) -> PyResult<R>
where
    R: Send,
    F: FnOnce(&str) -> R + Send,
{
    if let Ok(py_str) = data.cast::<PyString>() {
        let (keep, view, _is_ascii) = extract_py_str_view(py, py_str)?;
        let out = py.detach(move || {
            // SAFETY: `keep` stays alive until after `py.detach` returns.
            let s = unsafe { view.as_str() };
            f(s)
        });
        drop(keep);
        return Ok(out);
    }

    // Byte buffers are validated completely before `f` runs inside the same detached closure.
    let out = with_read_bytes(py, data, move |bytes| -> Result<R, core::str::Utf8Error> {
        let s = core::str::from_utf8(bytes)?;
        Ok(f(s))
    })?;
    out.map_err(|err| utf8_error_to_py(py, err))
}

/// Returns `true` if two non-empty byte ranges overlap in address space.
#[inline]
pub(crate) fn ranges_overlap(
    a_ptr: *const u8,
    a_len: usize,
    b_ptr: *const u8,
    b_len: usize,
) -> bool {
    if a_len == 0 || b_len == 0 {
        return false;
    }
    let a_start = a_ptr as usize;
    let b_start = b_ptr as usize;
    let a_end = a_start.saturating_add(a_len);
    let b_end = b_start.saturating_add(b_len);
    a_start < b_end && b_start < a_end
}

/// Validates `src` as strict UTF-8 and runs `writer(dst_mut, src_str, original_src_len)`
/// into a writable 1D C-contiguous destination buffer while releasing the GIL.
///
/// If `src` is a buffer whose memory overlaps `dst`, validates `src` completely first and
/// snapshots only the prefix up to `dst.len()` bytes before writing into `dst`, preventing
/// aliasing undefined behavior while preserving exact `original_len`.
pub fn run_write_into<R, F>(
    py: Python<'_>,
    dst: &Bound<'_, PyAny>,
    src: &Bound<'_, PyAny>,
    writer: F,
) -> PyResult<R>
where
    R: Send,
    F: FnOnce(&mut [u8], &str, usize) -> R + Send,
{
    let dst_buf = acquire_1d_u8_buffer(py, dst)?;
    if dst_buf.readonly() {
        dst_buf.release(py);
        return Err(PyBufferError::new_err("destination buffer is read-only"));
    }
    let dst_len = dst_buf.len_bytes();
    let dst_ptr = if dst_len == 0 {
        NonNull::<u8>::dangling().as_ptr()
    } else {
        dst_buf.buf_ptr().cast::<u8>()
    };
    let mut dst_view = SendMutBytes {
        ptr: dst_ptr,
        len: dst_len,
    };

    if let Ok(py_str) = src.cast::<PyString>() {
        let res = match extract_py_str_view(py, py_str) {
            Ok((keep, src_view, _is_ascii)) => {
                let out = py.detach(move || {
                    // SAFETY: `keep` and `dst_buf` stay pinned across `py.detach`; immutable `str`
                    // cannot alias mutable `dst_buf`.
                    let s = unsafe { src_view.as_str() };
                    let dst_mut = unsafe { dst_view.as_mut_slice() };
                    writer(dst_mut, s, s.len())
                });
                drop(keep);
                Ok(out)
            }
            Err(err) => Err(err),
        };
        dst_buf.release(py);
        return res;
    }

    if let Ok(py_bytes) = src.cast::<PyBytes>() {
        let keep = py_bytes.clone().unbind();
        let src_view = SendBytes::from_slice(keep.as_bytes(py));
        let out = py.detach(move || {
            // SAFETY: `keep` and `dst_buf` stay pinned across `py.detach`; immutable `bytes`
            // cannot alias mutable `dst_buf`.
            let raw = unsafe { src_view.as_bytes() };
            let text = core::str::from_utf8(raw)?;
            let dst_mut = unsafe { dst_view.as_mut_slice() };
            Ok(writer(dst_mut, text, text.len()))
        });
        drop(keep);
        dst_buf.release(py);
        return out.map_err(|err| utf8_error_to_py(py, err));
    }

    let src_buf = match acquire_1d_u8_buffer(py, src) {
        Ok(b) => b,
        Err(err) => {
            dst_buf.release(py);
            return Err(err);
        }
    };
    let src_len = src_buf.len_bytes();
    let src_ptr = src_buf.buf_ptr().cast::<u8>();
    let src_view = SendBytes::from_raw(src_ptr, src_len);

    if ranges_overlap(src_ptr, src_len, dst_ptr, dst_len) {
        let validated = py.detach(move || {
            // SAFETY: `src_buf` is pinned; we only read `src_view` before writing `dst_view`.
            let raw = unsafe { src_view.as_bytes() };
            let text = core::str::from_utf8(raw)?;
            let orig_len = text.len();
            let prefix = strfence::truncate_str(text, dst_len).text().to_owned();
            Ok((prefix, orig_len))
        });
        src_buf.release(py);
        let res = match validated {
            Ok((prefix, orig_len)) => Ok(py.detach(move || {
                // SAFETY: `src_buf` is released and `prefix` is an owned copy; `dst_buf` is pinned.
                let dst_mut = unsafe { dst_view.as_mut_slice() };
                writer(dst_mut, &prefix, orig_len)
            })),
            Err(err) => Err(utf8_error_to_py(py, err)),
        };
        dst_buf.release(py);
        return res;
    }

    let out = py.detach(move || {
        // SAFETY: `src_buf` and `dst_buf` are disjoint and both pinned.
        let raw = unsafe { src_view.as_bytes() };
        let text = core::str::from_utf8(raw)?;
        let dst_mut = unsafe { dst_view.as_mut_slice() };
        Ok(writer(dst_mut, text, text.len()))
    });
    src_buf.release(py);
    dst_buf.release(py);
    out.map_err(|err| utf8_error_to_py(py, err))
}

//! Input extraction for `str` (PEP 393 ASCII / cached UTF-8) and 1D C-contiguous byte buffers,
//! plus GIL release.
//!
//! Immutable inputs (`str`, `bytes`, and a `memoryview` of `bytes`) are read in place. Any other
//! exporter, such as a `bytearray`, can be rewritten by another thread while it is being read, so
//! its bytes are copied into private memory first and only the copy is validated.

use core::mem::{align_of, size_of};
use core::ptr::NonNull;
use std::borrow::Cow;

use pyo3::buffer::PyUntypedBuffer;
use pyo3::exceptions::{PyBufferError, PyValueError};
use pyo3::ffi;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBytes, PyBytesMethods, PyMemoryView, PyString, PyStringData, PyStringMethods};
use strfence::stream::{Utf8StreamValidator, clamp_prefix_end};

use crate::error::{ReadError, sanitize_unicode_encode_error, utf8_error_to_py};
use crate::results::RetainedText;
use crate::scratch::{AddrRange, is_lent};

/// Reading this many bytes takes about as long as releasing the GIL and taking it back.
/// `hashlib` draws the line at the same size.
const DETACH_FROM: usize = 2048;

/// Runs `f`, which reads `len` bytes, with the GIL released if that is worth it.
pub(crate) fn detach_for<T: Send>(py: Python<'_>, len: usize, f: impl FnOnce() -> T + Send) -> T {
    if len < DETACH_FROM { f() } else { py.detach(f) }
}

/// `Send`-safe view of a pinned immutable byte slice held across `py.detach`.
///
/// Only for memory no Python code can write: a `str`, a `bytes`, or an export of a `bytes`. See
/// [`SharedBytes`] for everything else.
#[derive(Clone, Copy)]
pub(crate) struct SendBytes {
    ptr: *const u8,
    len: usize,
}

// SAFETY: Callers keep the backing `Py<PyString>`, `Py<PyBytes>`, or pinned `PyUntypedBuffer`
// alive on the stack across `py.detach`, and nothing writes the immutable bytes.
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

    pub(crate) const fn len(&self) -> usize {
        self.len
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

/// Bytes of a pinned export that another thread may be writing, such as a `bytearray`.
///
/// The pin fixes the address and the length, not the content: while the GIL is released, and at
/// any time on a free-threaded build, another thread can store new bytes. A `&[u8]`, and above
/// all a `&str` validated from it, could then change under the borrow, so this type lends out
/// neither. Its bytes can only be copied into private memory, where validation stays true.
#[derive(Clone, Copy)]
pub(crate) struct SharedBytes {
    ptr: *const u8,
    len: usize,
}

// SAFETY: Callers keep the export pinned across `py.detach`; the bytes are only read through
// `copy_racy`, which tolerates concurrent writers.
unsafe impl Send for SharedBytes {}

impl SharedBytes {
    /// # Safety
    ///
    /// `ptr` must stay valid for reads of `len` bytes for as long as the value is used.
    pub(crate) const unsafe fn new(ptr: *const u8, len: usize) -> Self {
        Self { ptr, len }
    }

    /// Replaces the contents of `out` with a copy of the `len` bytes at `start`.
    fn copy_into(self, start: usize, len: usize, out: &mut Vec<u8>) -> Result<(), ReadError> {
        assert!(start <= self.len && len <= self.len - start);
        out.clear();
        out.try_reserve_exact(len)
            .map_err(|_| ReadError::OutOfMemory)?;
        // SAFETY: The source range was just checked against the pinned export, `out` has room
        // for `len` bytes, and its fresh allocation overlaps nothing.
        unsafe {
            copy_racy(self.ptr.wrapping_add(start), out.as_mut_ptr(), len);
            out.set_len(len);
        }
        Ok(())
    }

    /// Copies every byte.
    pub(crate) fn to_vec(self) -> Result<Vec<u8>, ReadError> {
        let mut out = Vec::new();
        self.copy_into(0, self.len, &mut out)?;
        Ok(out)
    }

    /// Copies the leading bytes that an operation looking at no more than `keep` of them needs,
    /// without copying the whole of a large input at once.
    ///
    /// Either every byte is returned, still to be validated, or the input was longer than `keep`
    /// plus [`LOOKAHEAD`]. In that case all of it has been validated block by block, and the
    /// returned prefix ends on a scalar boundary after more than `keep` bytes.
    fn to_prefix(self, keep: usize) -> Result<Vec<u8>, ReadError> {
        let first = keep.saturating_add(LOOKAHEAD).max(VALIDATE_BLOCK);
        if self.len <= first {
            return self.to_vec();
        }
        let mut prefix = Vec::new();
        self.copy_into(0, first, &mut prefix)?;
        let mut validator = Utf8StreamValidator::new();
        validator.push(&prefix)?;

        let mut next_byte = None;
        let mut block = Vec::new();
        let mut at = first;
        while at < self.len {
            let len = (self.len - at).min(VALIDATE_BLOCK);
            self.copy_into(at, len, &mut block)?;
            validator.push(&block)?;
            next_byte = next_byte.or(block.first().copied());
            at += len;
        }
        validator.finish()?;
        prefix.truncate(clamp_prefix_end(&prefix, first, next_byte));
        Ok(prefix)
    }
}

/// Bytes kept past an operation's own cap, so that its last scalar and the one after it, which
/// decide whether and where the input was cut, are still complete.
const LOOKAHEAD: usize = 8;
/// Block size for validating the part of a shared input that an operation does not keep.
const VALIDATE_BLOCK: usize = 16 * 1024;

/// Copies `len` bytes that another thread may be writing, reading every source byte once.
///
/// Volatile reads keep the compiler from assuming that the source holds still or from going back
/// to it later, so everything after the copy depends on the private bytes alone. Reading whole
/// 64-byte blocks keeps the speed of a plain `memcpy`.
///
/// # Safety
///
/// `src` must be valid for reads and `dst` for writes of `len` bytes, and they must not overlap.
#[inline(never)]
unsafe fn copy_racy(src: *const u8, dst: *mut u8, len: usize) {
    type Block = [u64; 8];
    let mut at = src.align_offset(align_of::<Block>()).min(len);
    // SAFETY: Every access below stays within `len` bytes of both pointers. `src` is aligned for
    // `Block` once `at` has skipped the alignment offset; `dst` is written unaligned.
    unsafe {
        for i in 0..at {
            dst.add(i).write(src.add(i).read_volatile());
        }
        while len - at >= size_of::<Block>() {
            let block = src.add(at).cast::<Block>().read_volatile();
            dst.add(at).cast::<Block>().write_unaligned(block);
            at += size_of::<Block>();
        }
        for i in at..len {
            dst.add(i).write(src.add(i).read_volatile());
        }
    }
}

/// The bytes of a pinned export, classified by whether anything can write them.
#[derive(Clone, Copy)]
enum ExportedBytes {
    Immutable(SendBytes),
    Shared(SharedBytes),
}

impl ExportedBytes {
    /// Classifies what `buf`, acquired from `data`, exports.
    ///
    /// A read-only export proves nothing, because `memoryview(bytearray).toreadonly()` is one
    /// too. Only a `memoryview` whose memory lies inside a `bytes` object counts as immutable.
    fn classify(data: &Bound<'_, PyAny>, buf: &PyUntypedBuffer) -> Self {
        let ptr = buf.buf_ptr().cast::<u8>().cast_const();
        let len = buf.len_bytes();
        if let Ok(view) = data.cast_exact::<PyMemoryView>() {
            if let Ok(owner) = view.getattr(intern!(data.py(), "obj")) {
                if let Ok(bytes) = owner.cast::<PyBytes>() {
                    let range = bytes.as_bytes().as_ptr_range();
                    if range.start <= ptr && ptr.wrapping_add(len) <= range.end {
                        return Self::Immutable(SendBytes::from_raw(ptr, len));
                    }
                }
            }
        }
        // SAFETY: Callers keep `buf` pinned for as long as they use the value.
        Self::Shared(unsafe { SharedBytes::new(ptr, len) })
    }

    /// Returns bytes that stay as they are: the export itself when it is immutable, otherwise
    /// what [`SharedBytes::to_prefix`] copies for an operation that looks at `keep` bytes.
    ///
    /// # Safety
    ///
    /// The export must stay pinned while the result is used.
    unsafe fn stable_prefix(&self, keep: usize) -> Result<Cow<'_, [u8]>, ReadError> {
        match self {
            // SAFETY: The caller keeps the export pinned.
            Self::Immutable(view) => Ok(Cow::Borrowed(unsafe { view.as_bytes() })),
            Self::Shared(shared) => shared.to_prefix(keep).map(Cow::Owned),
        }
    }
}

/// Copies `text` into an exactly sized `String`, reporting a failed allocation.
pub(crate) fn copy_str(text: &str) -> Result<String, ReadError> {
    let mut out = String::new();
    out.try_reserve_exact(text.len())
        .map_err(|_| ReadError::OutOfMemory)?;
    out.push_str(text);
    Ok(out)
}

/// Copies `bytes` into an exactly sized `Vec`, reporting a failed allocation.
fn copy_bytes(bytes: &[u8]) -> Result<Vec<u8>, ReadError> {
    let mut out = Vec::new();
    out.try_reserve_exact(bytes.len())
        .map_err(|_| ReadError::OutOfMemory)?;
    out.extend_from_slice(bytes);
    Ok(out)
}

/// Keeps the first `end` of the bytes that [`with_export`] lent out, as an owned `String`.
///
/// Those bytes are immutable or private, so a check made on them still holds here.
///
/// # Safety
///
/// `bytes` must have been validated as UTF-8, and `end` must be a scalar boundary in it.
pub(crate) unsafe fn keep_validated(bytes: Cow<'_, [u8]>, end: usize) -> Result<String, ReadError> {
    let mut kept = match bytes {
        Cow::Borrowed(bytes) => copy_bytes(&bytes[..end])?,
        Cow::Owned(bytes) => bytes,
    };
    kept.truncate(end);
    // SAFETY: The caller guarantees that these bytes are valid UTF-8.
    Ok(unsafe { String::from_utf8_unchecked(kept) })
}

/// `Send`-safe view of a pinned writable byte slice held across `py.detach`.
#[derive(Clone, Copy)]
struct SendMutBytes {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: Callers hold a pinned writable export of `dst` across `py.detach`, and never write it
// while borrowing `src` from the same memory.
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

/// Extracts a `(SendBytes, is_ascii)` view of the UTF-8 that CPython keeps for `py_str`,
/// sanitizing surrogate errors to avoid leaking payload text.
///
/// An ASCII `str` is its own UTF-8 (PEP 393), so this takes the same time at any length. CPython
/// encodes any other `str` on first use and keeps the result in the object.
pub(crate) fn extract_py_str_view(
    py: Python<'_>,
    py_str: &Bound<'_, PyString>,
) -> PyResult<(Py<PyString>, SendBytes, bool)> {
    let keep = py_str.clone().unbind();
    let utf8 = keep
        .to_str(py)
        .map_err(|err| sanitize_unicode_encode_error(py, err))?;
    let is_ascii = utf8.len() == characters(py_str); // one byte each
    let view = SendBytes::from_slice(utf8.as_bytes());
    Ok((keep, view, is_ascii))
}

/// A `str` that is longer than an operation can use and would first have to be encoded.
///
/// CPython encodes all of a `str` and keeps the result in the object, which then takes up to
/// three times the memory. This encodes only the start, and counts and checks the rest.
struct LongStr<'a, 'py> {
    py_str: &'a Bound<'py, PyString>,
    data: PyStringData<'a>,
    characters: usize,
    keep: usize,
}

impl<'a, 'py> LongStr<'a, 'py> {
    /// Returns `None` if `py_str` is ASCII, which is its own UTF-8, or could fit in `keep` bytes.
    fn new(py_str: &'a Bound<'py, PyString>, keep: usize) -> PyResult<Option<Self>> {
        let characters = characters(py_str);
        if characters <= keep {
            return Ok(None);
        }
        // SAFETY: The data is only read, and only while `py_str` is borrowed.
        let data = unsafe { py_str.data() }?;
        if matches!(data, PyStringData::Ucs1(_)) && is_ascii(py_str)? {
            return Ok(None);
        }
        Ok(Some(Self {
            py_str,
            data,
            characters,
            keep,
        }))
    }

    /// Runs `f` with the GIL released on the start of the string, which is all of it or takes
    /// [`LOOKAHEAD`] bytes more than `keep`, and on the UTF-8 length of the whole string.
    fn detach<T: Send>(self, f: impl FnOnce(String, usize) -> T + Send) -> PyResult<T> {
        let py = self.py_str.py();
        let (data, wanted) = (self.data, self.keep.saturating_add(LOOKAHEAD));
        let out = detach_for(py, self.characters, move || {
            let start = match data {
                PyStringData::Ucs1(units) => encode_start(units, wanted),
                PyStringData::Ucs2(units) => encode_start(units, wanted),
                PyStringData::Ucs4(units) => encode_start(units, wanted),
            };
            start.map(|start| start.map(|(text, len)| f(text, len)))
        });
        out.map_err(|err| err.into_py(py))?.ok_or_else(|| {
            // CPython's own encoder reports the surrogate.
            let err = self.py_str.to_str().expect_err("a surrogate has no UTF-8");
            sanitize_unicode_encode_error(py, err)
        })
    }
}

/// Returns the length of `py_str`. A subclass can override `len()`, but not this.
fn characters(py_str: &Bound<'_, PyString>) -> usize {
    // SAFETY: `py_str` is a `str`, for which this cannot fail.
    unsafe { ffi::PyUnicode_GetLength(py_str.as_ptr()) }.unsigned_abs()
}

/// Returns `str.isascii(py_str)`, which reads a flag. A subclass cannot override it here.
fn is_ascii(py_str: &Bound<'_, PyString>) -> PyResult<bool> {
    static ISASCII: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let py = py_str.py();
    ISASCII
        .get_or_try_init(py, || {
            let method = py.get_type::<PyString>().getattr("isascii")?;
            Ok::<_, PyErr>(method.unbind())
        })?
        .bind(py)
        .call1((py_str,))?
        .extract()
}

/// Encodes characters until they take `wanted` bytes, and measures the rest.
///
/// Returns that text and the UTF-8 length of all `units`, or `None` if one is a surrogate.
fn encode_start<U: Copy + Into<u32>>(
    units: &[U],
    wanted: usize,
) -> Result<Option<(String, usize)>, ReadError> {
    let mut text = String::new();
    text.try_reserve_exact(wanted + char::MAX.len_utf8())
        .map_err(|_| ReadError::OutOfMemory)?;
    let mut encoded = 0;
    for &unit in units {
        if text.len() >= wanted {
            break;
        }
        let Some(character) = char::from_u32(unit.into()) else {
            return Ok(None);
        };
        text.push(character);
        encoded += 1;
    }
    let rest = utf8_len(&units[encoded..]);
    Ok(rest.map(|rest| {
        let len = text.len() + rest;
        (text, len)
    }))
}

/// Returns the UTF-8 length of `units`, or `None` if one of them is a surrogate.
fn utf8_len<U: Copy + Into<u32>>(units: &[U]) -> Option<usize> {
    let mut len = units.len();
    // A character adds at most three bytes to its first, so the sum of a block fits in 16 bits.
    // With sums that narrow, vector instructions count eight characters at a time.
    for block in units.chunks(1 << 14) {
        let (mut more, mut surrogate) = (0_u16, false);
        for &unit in block {
            let unit = unit.into();
            more += u16::from(unit > 0x7F) + u16::from(unit > 0x7FF) + u16::from(unit > 0xFFFF);
            surrogate |= unit & 0xFFFF_F800 == 0xD800;
        }
        if surrogate {
            return None;
        }
        len += usize::from(more);
    }
    Some(len)
}

/// Copies a `suffix=` argument. Like every other text input, it must not be quoted by the error
/// for an unpaired surrogate.
pub(crate) fn extract_suffix(suffix: &Bound<'_, PyAny>) -> PyResult<Box<str>> {
    let py = suffix.py();
    let (_keep, view, _is_ascii) = extract_py_str_view(py, suffix.cast::<PyString>()?)?;
    // SAFETY: `_keep` stays alive for the rest of this function.
    let text = unsafe { view.as_str() };
    Ok(copy_str(text)
        .map_err(|err| err.into_py(py))?
        .into_boxed_str())
}

/// Runs `f` with the GIL released over the bytes that `data`, an exporter other than `bytes`,
/// holds, and over its full length.
///
/// `f` sees the export itself when it is immutable. Otherwise it sees a private copy, which may
/// stop early if the input is longer than an operation looking at `keep` bytes needs; that
/// has then been validated in full. A buffer overlapping `exclude` is refused with
/// `BufferError` before anything is read.
pub(crate) fn with_export<T, F>(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    exclude: Option<AddrRange>,
    keep: usize,
    f: F,
) -> PyResult<T>
where
    T: Send,
    F: FnOnce(Cow<'_, [u8]>, usize) -> Result<T, ReadError> + Send,
{
    let buf = acquire_1d_u8_buffer(py, data)?;
    let len = buf.len_bytes();
    let range = AddrRange::new(buf.buf_ptr().cast::<u8>(), len);
    if exclude.is_some_and(|exclude| exclude.overlaps(range)) {
        buf.release(py);
        return Err(PyBufferError::new_err(
            "input buffer overlaps the chunker's borrowed scratch buffer",
        ));
    }
    let exported = ExportedBytes::classify(data, &buf);
    let out = detach_for(py, len, move || {
        // SAFETY: `buf` pins the exporter until `buf.release(py)` below.
        let bytes = unsafe { exported.stable_prefix(keep) }?;
        f(bytes, len)
    });
    buf.release(py);
    out.map_err(|err| err.into_py(py))
}

/// Runs a clamping operation over `str` or a 1D byte buffer (`bytes`/`bytearray`/`memoryview`),
/// releasing the GIL during UTF-8 validation and single-pass clamping.
///
/// `raw_cap` is the most input bytes the operation can retain. It bounds the private copy made
/// of a mutable buffer, and what is encoded of a long `str`.
pub fn run_clamp<M, FStr, FBytes, R, FBuild>(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    raw_cap: usize,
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
        if let Some(long) = LongStr::new(py_str, raw_cap)? {
            let (text, end, original_len, meta) = long.detach(|text, original_len| {
                let (end, _, meta) = on_str(&text, false);
                (text, end, original_len, meta)
            })?;
            let retained = RetainedText::copy(py, &text[..end])?;
            return Ok(build(retained, end, original_len, meta));
        }
        let (keep, view, is_ascii) = extract_py_str_view(py, py_str)?;
        let (end, original_len, meta) = detach_for(py, view.len(), move || {
            // SAFETY: `keep` stays alive until after `py.detach` returns.
            let s = unsafe { view.as_str() };
            on_str(s, is_ascii)
        });
        // SAFETY: `keep` is still alive and its UTF-8 buffer is immutable.
        let s = unsafe { view.as_str() };
        let retained = RetainedText::from_py_str_slice(py, keep, s, end)?;
        return Ok(build(retained, end, original_len, meta));
    }

    if let Ok(py_bytes) = data.cast::<PyBytes>() {
        let keep = py_bytes.clone().unbind();
        let raw = keep.as_bytes(py);
        let view = SendBytes::from_slice(raw);
        let result = detach_for(py, view.len(), move || {
            // SAFETY: `keep` stays alive until after `py.detach` returns.
            let bytes = unsafe { view.as_bytes() };
            on_bytes(bytes)
        });
        let (end, original_len, meta) = result.map_err(|err| utf8_error_to_py(py, err))?;
        let retained = RetainedText::from_py_bytes_slice(py, keep, end)?;
        return Ok(build(retained, end, original_len, meta));
    }

    // Keep an owned copy of the retained prefix, so that later mutations or
    // `memoryview.release()` cannot affect `result.text`.
    let (text, end, original_len, meta) =
        with_export(py, data, None, raw_cap, |bytes, original_len| {
            // `bytes` can be a prefix of the input, so the length comes from the export.
            let (end, _, meta) = on_bytes(&bytes)?;
            // SAFETY: `on_bytes` validated `bytes` and returned a scalar boundary in it.
            let text = unsafe { keep_validated(bytes, end) }?;
            Ok((text, end, original_len, meta))
        })?;
    Ok(build(
        RetainedText::copy(py, &text)?,
        end,
        original_len,
        meta,
    ))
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
        let out = detach_for(py, view.len(), move || {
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
        let out = detach_for(py, view.len(), move || {
            // SAFETY: `keep` stays alive until after `py.detach` returns.
            let bytes = unsafe { view.as_bytes() };
            on_bytes(bytes)
        });
        drop(keep);
        return out.map_err(|err| utf8_error_to_py(py, err));
    }

    with_export(py, data, None, usize::MAX, |bytes, _| Ok(on_bytes(&bytes)?))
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
/// `exclude` with `BufferError` before `f` runs: a chunker holds its borrowed scratch as a live
/// `&'static mut [u8]` and overwrites it while consuming input. The test runs on the same export
/// `f` reads through, so nothing can move the input between the check and the read.
pub fn with_read_bytes_disjoint<T, F>(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    exclude: Option<AddrRange>,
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
        let out = detach_for(py, view.len(), move || {
            // SAFETY: `keep` stays alive until after `py.detach` returns.
            let bytes = unsafe { view.as_bytes() };
            f(bytes)
        });
        drop(keep);
        return Ok(out);
    }

    with_export(py, data, exclude, usize::MAX, |bytes, _| Ok(f(&bytes)))
}

/// Copies any bytes-like object into private memory.
pub(crate) fn copy_bytes_like(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<Vec<u8>> {
    if let Ok(py_bytes) = data.cast::<PyBytes>() {
        return copy_bytes(py_bytes.as_bytes()).map_err(|err| err.into_py(py));
    }
    with_export(py, data, None, usize::MAX, |bytes, _| match bytes {
        Cow::Borrowed(bytes) => copy_bytes(bytes),
        Cow::Owned(bytes) => Ok(bytes),
    })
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
        let out = detach_for(py, view.len(), move || {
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

/// Validates `src` as strict UTF-8 and runs `writer(dst_mut, src_str, original_src_len)`
/// into a writable 1D C-contiguous destination buffer while releasing the GIL.
///
/// A mutable `src` is validated in full, and only the prefix a `dst.len()`-byte output can use is
/// copied. The writer then reads private memory, so `src` may overlap `dst` and may change.
/// A `dst` overlapping the scratch lent to a live chunker is refused with `BufferError`.
///
/// Writers only ever store into `dst` and take everything they report from `src`. Python code
/// that writes `dst` at the same time can therefore spoil those bytes, but nothing else.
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
    let out = write_pinned(py, &dst_buf, src, writer);
    dst_buf.release(py);
    out
}

/// [`run_write_into`] for a destination that the caller keeps pinned.
fn write_pinned<R, F>(
    py: Python<'_>,
    dst_buf: &PyUntypedBuffer,
    src: &Bound<'_, PyAny>,
    writer: F,
) -> PyResult<R>
where
    R: Send,
    F: FnOnce(&mut [u8], &str, usize) -> R + Send,
{
    if dst_buf.readonly() {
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
    let refuse_lent_destination = || {
        if is_lent(AddrRange::new(dst_ptr, dst_len)) {
            return Err(PyBufferError::new_err(
                "destination buffer overlaps scratch lent to a live chunker",
            ));
        }
        Ok(())
    };

    if let Ok(py_str) = src.cast::<PyString>() {
        if let Some(long) = LongStr::new(py_str, dst_len)? {
            refuse_lent_destination()?;
            return long.detach(move |text, len| {
                // SAFETY: `dst_buf` stays pinned across the call and cannot overlap `text`.
                writer(unsafe { dst_view.as_mut_slice() }, &text, len)
            });
        }
        let (keep, src_view, _is_ascii) = extract_py_str_view(py, py_str)?;
        refuse_lent_destination()?;
        let out = detach_for(py, src_view.len(), move || {
            // SAFETY: `keep` and `dst_buf` stay pinned across `py.detach`; immutable `str`
            // cannot alias mutable `dst_buf`.
            let s = unsafe { src_view.as_str() };
            let dst_mut = unsafe { dst_view.as_mut_slice() };
            writer(dst_mut, s, s.len())
        });
        drop(keep);
        return Ok(out);
    }

    if let Ok(py_bytes) = src.cast::<PyBytes>() {
        refuse_lent_destination()?;
        let keep = py_bytes.clone().unbind();
        let src_view = SendBytes::from_slice(keep.as_bytes(py));
        let out = detach_for(py, src_view.len(), move || {
            // SAFETY: `keep` and `dst_buf` stay pinned across `py.detach`; immutable `bytes`
            // cannot alias mutable `dst_buf`.
            let raw = unsafe { src_view.as_bytes() };
            let text = core::str::from_utf8(raw)?;
            let dst_mut = unsafe { dst_view.as_mut_slice() };
            Ok(writer(dst_mut, text, text.len()))
        });
        drop(keep);
        return out.map_err(|err| utf8_error_to_py(py, err));
    }

    let src_buf = acquire_1d_u8_buffer(py, src)?;
    let src_len = src_buf.len_bytes();
    let exported = ExportedBytes::classify(src, &src_buf);
    // Exporting `src` can run Python code (`__buffer__`) that lends `dst` to a chunker, so this
    // has to come after it.
    refuse_lent_destination()?;
    let out = detach_for(py, src_len, move || -> Result<R, ReadError> {
        // SAFETY: `src_buf` stays pinned until after `py.detach` returns.
        let bytes = unsafe { exported.stable_prefix(dst_len) }?;
        let text = core::str::from_utf8(&bytes)?;
        // SAFETY: `dst_buf` is pinned, and `text` lies in immutable or private memory, which
        // `dst` cannot overlap.
        let dst_mut = unsafe { dst_view.as_mut_slice() };
        Ok(writer(dst_mut, text, src_len))
    });
    src_buf.release(py);
    out.map_err(|err| err.into_py(py))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(bytes: &[u8]) -> SharedBytes {
        // SAFETY: Every test keeps `bytes` alive while it uses the view.
        unsafe { SharedBytes::new(bytes.as_ptr(), bytes.len()) }
    }

    #[test]
    fn racy_copy_is_exact_at_every_alignment_and_length() {
        let source: Vec<u8> = (0..=255).cycle().take(400).collect();
        for start in 0..17 {
            for len in (0..140).chain([255, 256, 257, 383]) {
                let view = shared(&source[start..start + len]);
                assert_eq!(view.to_vec().ok().unwrap(), source[start..start + len]);
            }
        }
    }

    #[test]
    fn prefix_is_validated_in_full_and_ends_past_the_cap_on_a_boundary() {
        for unit in ["a", "é", "€", "🦀"] {
            for pad in 0..4 {
                let mut text = "x".repeat(pad);
                while text.len() < 3 * VALIDATE_BLOCK {
                    text.push_str(unit);
                }
                for keep in [0, 5, VALIDATE_BLOCK - 9, VALIDATE_BLOCK, VALIDATE_BLOCK + 3] {
                    let prefix = shared(text.as_bytes()).to_prefix(keep).ok().unwrap();
                    assert!(prefix.len() > keep && prefix.len() < text.len());
                    assert!(text.is_char_boundary(prefix.len()));
                    assert_eq!(prefix, text.as_bytes()[..prefix.len()]);
                }
                assert_eq!(
                    shared(text.as_bytes()).to_prefix(usize::MAX).ok().unwrap(),
                    text.as_bytes()
                );
            }
        }
    }

    #[test]
    fn prefix_reports_the_error_of_the_whole_input() {
        let len = 3 * VALIDATE_BLOCK;
        for at in [
            0,
            VALIDATE_BLOCK - 1,
            VALIDATE_BLOCK,
            2 * VALIDATE_BLOCK,
            len - 1,
        ] {
            for bad in [&b"\xff"[..], b"\xf0\x9f", b"\xc3"] {
                let mut bytes = vec![b'a'; len];
                let end = (at + bad.len()).min(len);
                bytes[at..end].copy_from_slice(&bad[..end - at]);
                let expected = core::str::from_utf8(&bytes).unwrap_err();
                match shared(&bytes).to_prefix(4) {
                    Err(ReadError::Utf8 {
                        valid_up_to,
                        error_len,
                    }) => {
                        assert_eq!(valid_up_to, expected.valid_up_to() as u64);
                        assert_eq!(error_len.map(usize::from), expected.error_len());
                    }
                    _ => panic!("expected a UTF-8 error at {at}"),
                }
            }
        }
    }
}

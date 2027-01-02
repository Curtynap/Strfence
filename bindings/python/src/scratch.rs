//! Working storage that core chunkers and writers borrow for `'static`, and the process-wide
//! record of the `bytearray` ranges lent to chunkers.

use core::alloc::Layout;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::alloc::alloc_zeroed;
use std::sync::{Mutex, MutexGuard, PoisonError};

use pyo3::buffer::PyUntypedBuffer;
use pyo3::exceptions::{PyBufferError, PyMemoryError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::PyByteArray;
use pyo3::{PyTraverseError, PyVisit};

use crate::error::BufferTooSmallError;
use crate::input::acquire_1d_u8_buffer;

/// A heap allocation at a fixed address that a core adapter borrows as `'static`.
///
/// It holds a raw pointer, so the owning struct can move while the borrow is live. Declare it
/// after the borrower: struct fields drop in declaration order, which ends the borrow first.
pub(crate) struct Stable<T: ?Sized>(NonNull<T>);

// SAFETY: `Stable` owns its allocation exclusively, like the `Box` it is made from.
unsafe impl<T: ?Sized + Send> Send for Stable<T> {}
// SAFETY: As above; shared access only ever reads.
unsafe impl<T: ?Sized + Sync> Sync for Stable<T> {}

impl<T: ?Sized + 'static> Stable<T> {
    pub(crate) fn new(value: Box<T>) -> Self {
        Self(NonNull::from(Box::leak(value)))
    }

    /// Borrows the allocation for reading.
    ///
    /// # Safety
    ///
    /// The borrow must end before `self` is dropped.
    pub(crate) unsafe fn borrow(&self) -> &'static T {
        // SAFETY: The allocation is live until `self` drops, which the caller outlives.
        unsafe { self.0.as_ref() }
    }

    /// Borrows the allocation for writing.
    ///
    /// # Safety
    ///
    /// The borrow must end before `self` is dropped and must be the only one.
    pub(crate) unsafe fn borrow_mut(&mut self) -> &'static mut T {
        // SAFETY: As for `borrow`, and the caller guarantees exclusivity.
        unsafe { self.0.as_mut() }
    }
}

impl<T: ?Sized> Drop for Stable<T> {
    fn drop(&mut self) {
        // SAFETY: The pointer came from a `Box` or from the same allocation layout, and every
        // borrow has ended.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

/// Allocates exactly `capacity` zeroed bytes, raising `MemoryError` when that fails.
///
/// The pages come zeroed from the allocator and are not touched here, so a generous capacity
/// costs memory only as it is used.
pub(crate) fn zeroed_buffer(capacity: usize, what: &str) -> PyResult<Stable<[u8]>> {
    if capacity == 0 {
        return Ok(Stable::new(Box::default()));
    }
    let out_of_memory = || PyMemoryError::new_err(format!("failed to allocate {what} buffer"));
    let layout = Layout::array::<u8>(capacity).map_err(|_| out_of_memory())?;
    // SAFETY: `capacity` is non-zero, so `layout` is too.
    let start = NonNull::new(unsafe { alloc_zeroed(layout) }).ok_or_else(out_of_memory)?;
    // This is the layout `Box<[u8]>` frees with in `Drop`.
    Ok(Stable(NonNull::slice_from_raw_parts(start, capacity)))
}

/// The addresses of some pinned bytes: compared, never dereferenced.
#[derive(Clone, Copy)]
pub(crate) struct AddrRange {
    start: usize,
    len: usize,
}

impl AddrRange {
    pub(crate) fn new(start: *const u8, len: usize) -> Self {
        Self {
            start: start as usize,
            len,
        }
    }

    const fn end(self) -> usize {
        self.start.saturating_add(self.len)
    }

    /// Whether the ranges share a byte; an empty range shares none.
    pub(crate) const fn overlaps(self, other: Self) -> bool {
        self.len != 0 && other.len != 0 && self.start < other.end() && other.start < self.end()
    }
}

/// Every range currently lent to a chunker, disjoint and sorted by address.
///
/// Lock it only for the few instructions that read or edit the `Vec`, always attached to the
/// interpreter and never while calling into Python. A thread holding it then always makes
/// progress, so the lock cannot deadlock with the GIL, with a free-threaded stop-the-world pause
/// or with `os.fork`.
static LENT: Mutex<Vec<AddrRange>> = Mutex::new(Vec::new());
/// Length of `LENT`, so that writers skip the lock while nothing is lent.
static LENT_COUNT: AtomicUsize = AtomicUsize::new(0);

fn lent_ranges() -> MutexGuard<'static, Vec<AddrRange>> {
    // No edit can be interrupted halfway, so a poisoned list is still consistent.
    LENT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Index of the first lent range that ends after `range` starts: the only one that can overlap
/// it first, and the position `range` would be inserted at.
fn position(lent: &[AddrRange], range: AddrRange) -> usize {
    lent.partition_point(|other| other.end() <= range.start)
}

/// Whether `range` overlaps scratch that a live chunker borrowed.
pub(crate) fn is_lent(range: AddrRange) -> bool {
    if LENT_COUNT.load(Ordering::Acquire) == 0 {
        return false;
    }
    let lent = lent_ranges();
    lent.get(position(&lent, range))
        .is_some_and(|other| other.overlaps(range))
}

/// Exclusive registration of one lent range, withdrawn on drop.
struct Lease(AddrRange);

impl Lease {
    fn claim(range: AddrRange) -> PyResult<Self> {
        let mut lent = lent_ranges();
        let at = position(&lent, range);
        if lent.get(at).is_some_and(|other| other.overlaps(range)) {
            drop(lent);
            return Err(PyBufferError::new_err(
                "buffer is already lent to another chunker",
            ));
        }
        if lent.try_reserve(1).is_err() {
            drop(lent);
            return Err(PyMemoryError::new_err("failed to record the lent buffer"));
        }
        lent.insert(at, range);
        LENT_COUNT.store(lent.len(), Ordering::Release);
        Ok(Self(range))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut lent = lent_ranges();
        let at = position(&lent, self.0);
        if lent
            .get(at)
            .is_some_and(|other| other.start == self.0.start)
        {
            lent.remove(at);
        }
        LENT_COUNT.store(lent.len(), Ordering::Release);
    }
}

/// Working storage for a streaming chunker: an owned zeroed allocation, or the leading bytes of
/// a caller-supplied `bytearray`.
pub(crate) enum ChunkStorage {
    #[allow(dead_code)] // Never read, only held: dropping it frees the allocation.
    Owned(Stable<[u8]>),
    Lent(LentScratch),
}

/// A caller's `bytearray` on loan.
///
/// The export keeps the memory alive and makes every attempt to resize the `bytearray` raise
/// `BufferError`, so the scratch can neither move nor shrink. It does not stop Python code from
/// writing to the bytes; `ChunkerCore` copes with that.
pub(crate) struct LentScratch {
    // Declared first: the range must leave the registry before its memory can be reused.
    lease: Lease,
    export: PyUntypedBuffer,
}

impl ChunkStorage {
    /// Acquires `max_bytes` zeroed bytes of scratch for a core chunker.
    ///
    /// `buffer` must be `None` (fresh allocation) or a `bytearray` of at least `max_bytes` bytes
    /// whose first `max_bytes` bytes no other chunker holds; only those are used.
    ///
    /// # Safety
    ///
    /// The returned slice borrows from the returned storage, so it must be dropped first.
    pub(crate) unsafe fn acquire(
        py: Python<'_>,
        max_bytes: usize,
        buffer: Option<&Bound<'_, PyAny>>,
        what: &str,
    ) -> PyResult<(&'static mut [u8], Self)> {
        let Some(buffer) = buffer else {
            let mut owned = zeroed_buffer(max_bytes, what)?;
            // SAFETY: This is the only borrow, and the caller drops it before the storage.
            let scratch = unsafe { owned.borrow_mut() };
            return Ok((scratch, Self::Owned(owned)));
        };
        if !buffer.is_instance_of::<PyByteArray>() {
            return Err(PyTypeError::new_err(format!(
                "{what} buffer must be a bytearray"
            )));
        }
        // Use only what the export describes. A subclass can export other memory through
        // `__buffer__`, and then nothing pins the storage of the `bytearray` itself.
        let export = acquire_1d_u8_buffer(py, buffer)?;
        if export.readonly() {
            return Err(PyBufferError::new_err(format!(
                "{what} buffer is read-only"
            )));
        }
        let available = export.len_bytes();
        if available < max_bytes {
            let msg =
                format!("{what} needs at least {max_bytes} bytes of buffer space, got {available}");
            let err = BufferTooSmallError::new_err((msg,));
            let _ = err.value(py).setattr("provided", available);
            return Err(err);
        }
        let start = export.buf_ptr().cast::<u8>();
        let lease = Lease::claim(AddrRange::new(start, max_bytes))?;
        // SAFETY: `export` pins at least `max_bytes` writable bytes at `start` for as long as
        // the storage lives, and the lease makes this the crate's only borrow of them.
        let scratch: &'static mut [u8] =
            unsafe { core::slice::from_raw_parts_mut(start, max_bytes) };
        scratch.fill(0);
        Ok((scratch, Self::Lent(LentScratch { lease, export })))
    }

    /// The lent address range, or `None` for an owned allocation, which nothing else can reach.
    pub(crate) const fn lent_range(&self) -> Option<AddrRange> {
        match self {
            Self::Owned(_) => None,
            Self::Lent(scratch) => Some(scratch.lease.0),
        }
    }

    /// Visits the exporter for the garbage collector: a `bytearray` subclass instance can hold
    /// the chunker that borrows it.
    pub(crate) fn traverse(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        let Self::Lent(scratch) = self else {
            return Ok(());
        };
        // SAFETY: The collector runs attached to the interpreter. The token only lets `obj` read
        // the owner pointer; no Python API is called.
        let py = unsafe { Python::assume_attached() };
        match scratch.export.obj(py) {
            Some(owner) => visit.call(owner.as_unbound()),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leases_are_exclusive_and_withdrawn_on_drop() {
        let memory = [0_u8; 32];
        let range = |start: usize, len| AddrRange::new(memory[start..].as_ptr(), len);

        let middle = Lease::claim(range(8, 8)).unwrap();
        for (start, len) in [(0, 9), (8, 8), (9, 1), (15, 4), (0, 32)] {
            assert!(Lease::claim(range(start, len)).is_err(), "{start}+{len}");
            assert!(is_lent(range(start, len)), "{start}+{len}");
        }
        let before = Lease::claim(range(0, 8)).unwrap();
        let after = Lease::claim(range(16, 8)).unwrap();
        assert!(!is_lent(range(24, 8)));
        assert!(!is_lent(range(8, 0)));

        drop(middle);
        assert!(!is_lent(range(8, 8)));
        assert!(is_lent(range(7, 2)) && is_lent(range(15, 2)));
        drop((before, after));
        assert!(!is_lent(range(0, 32)));
    }
}

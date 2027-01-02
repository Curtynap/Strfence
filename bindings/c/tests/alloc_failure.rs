//! The validator constructor reports an exhausted allocator instead of aborting the process.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use strfence_ffi::*;

thread_local! {
    /// Whether allocation requests made by this thread fail.
    static EXHAUSTED: Cell<bool> = const { Cell::new(false) };
}

struct Exhaustible;

// SAFETY: Every operation forwards the caller's pointer and layout to `System` or returns null.
unsafe impl GlobalAlloc for Exhaustible {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if EXHAUSTED.try_with(Cell::get).unwrap_or(false) {
            return core::ptr::null_mut();
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Exhaustible = Exhaustible;

#[test]
fn validator_new_returns_null_when_the_allocator_fails() {
    EXHAUSTED.set(true);
    let failed = strfence_utf8_validator_new();
    EXHAUSTED.set(false);
    assert!(failed.is_null());

    let handle = strfence_utf8_validator_new();
    assert!(!handle.is_null());
    unsafe { strfence_utf8_validator_free(handle) };
}

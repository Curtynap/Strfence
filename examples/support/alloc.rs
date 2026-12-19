//! Count allocations on the current benchmark thread.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static ALLOC_CALLS: Cell<u64> = const { Cell::new(0) };
    static ALLOC_BYTES: Cell<u64> = const { Cell::new(0) };
}

struct CountingSystem;

fn record_allocation(bytes: usize) {
    // Const-initialized Cells require no allocation and register no destructor.
    let _ = ALLOC_CALLS.try_with(|calls| calls.set(calls.get().saturating_add(1)));
    let _ = ALLOC_BYTES.try_with(|total| total.set(total.get().saturating_add(bytes as u64)));
}

// SAFETY: Every allocator operation delegates the caller's original pointer,
// layout, and size directly to `std::alloc::System`. The observer only updates
// thread-local integer counters.
unsafe impl GlobalAlloc for CountingSystem {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record_allocation(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record_allocation(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record_allocation(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingSystem = CountingSystem;

pub fn observe_allocs<T>(operation: impl FnOnce() -> T) -> (T, u64, u64) {
    ALLOC_CALLS.with(|calls| calls.set(0));
    ALLOC_BYTES.with(|total| total.set(0));
    let value = operation();
    let calls = ALLOC_CALLS.with(Cell::get);
    let bytes = ALLOC_BYTES.with(Cell::get);
    (value, calls, bytes)
}

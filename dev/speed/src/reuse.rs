//! Gives freed memory to the next allocation of its size. On macOS, chance decides how many
//! instructions the system needs to free and allocate, and that would hide small changes.
//! Only `dev/speed.py` builds with this, because times have to include the system's work.

use std::alloc::{GlobalAlloc, Layout, System};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, Ordering::Relaxed};

struct Reuse;

#[global_allocator]
static ALLOCATOR: Reuse = Reuse;

/// The freed blocks of each power of two. Each block starts with the address of the next.
static FREED: [AtomicPtr<u8>; 64] = [const { AtomicPtr::new(null_mut()) }; 64];

/// Rounds up to a power of two, and finds the freed blocks of that size. They are aligned to
/// their size, so that copies cost the same in every run.
fn rounded(layout: Layout) -> (Layout, &'static AtomicPtr<u8>) {
    let size = layout.pad_to_align().size().next_power_of_two().max(16);
    let layout = Layout::from_size_align(size, size).unwrap();
    (layout, &FREED[size.trailing_zeros() as usize])
}

// SAFETY: A block is in use or in one list, never both, and the program has one thread.
unsafe impl GlobalAlloc for Reuse {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let (layout, freed) = rounded(layout);
        let block = freed.load(Relaxed);
        if block.is_null() {
            return unsafe { System.alloc(layout) };
        }
        let next = unsafe { block.cast::<*mut u8>().read_unaligned() };
        freed.store(next, Relaxed);
        block
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        let next = rounded(layout).1.swap(block, Relaxed);
        unsafe { block.cast::<*mut u8>().write_unaligned(next) };
    }
}

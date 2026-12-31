//! `malloc` keeps freed frames of a screen for reuse, tens of megabytes, and
//! `malloc_zone_pressure_relief` does not return them. Large blocks come from the kernel instead.

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::{c_int, c_void};
use std::ptr::null_mut;

struct Allocator;

#[global_allocator]
static ALLOCATOR: Allocator = Allocator;

const LARGE: usize = 1 << 20;

const PROT_READ_WRITE: c_int = 0x1 | 0x2;
const MAP_PRIVATE_ANON: c_int = 0x2 | 0x1000;

unsafe extern "C" {
    fn mmap(
        at: *mut c_void,
        size: usize,
        access: c_int,
        kind: c_int,
        file: c_int,
        from: i64,
    ) -> *mut c_void;
    fn munmap(at: *mut c_void, size: usize) -> c_int;
}

/// Pages are aligned for every type that asks for no more than a page.
fn is_large(layout: Layout) -> bool {
    layout.size() >= LARGE && layout.align() <= 4096
}

unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !is_large(layout) {
            return unsafe { System.alloc(layout) };
        }
        let access = PROT_READ_WRITE;
        let block = unsafe { mmap(null_mut(), layout.size(), access, MAP_PRIVATE_ANON, -1, 0) };
        // `MAP_FAILED` is -1.
        if block.addr() == usize::MAX {
            return null_mut();
        }
        block.cast()
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if is_large(layout) {
            // New pages are zero.
            unsafe { self.alloc(layout) }
        } else {
            unsafe { System.alloc_zeroed(layout) }
        }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if is_large(layout) {
            unsafe { munmap(block.cast(), layout.size()) };
        } else {
            unsafe { System.dealloc(block, layout) }
        }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let new = unsafe { Layout::from_size_align_unchecked(size, layout.align()) };
        if !is_large(layout) && !is_large(new) {
            return unsafe { System.realloc(block, layout, size) };
        }
        let moved = unsafe { self.alloc(new) };
        if !moved.is_null() {
            unsafe {
                block.copy_to_nonoverlapping(moved, layout.size().min(size));
                self.dealloc(block, layout);
            }
        }
        moved
    }
}

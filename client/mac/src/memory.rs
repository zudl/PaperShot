//! `malloc` keeps freed frames of a screen and small pictures of the Library for reuse, tens of
//! megabytes, and `malloc_zone_pressure_relief` does not return them. Large blocks come from the
//! kernel instead.

use std::alloc::{GlobalAlloc, Layout, System, alloc, dealloc, realloc};
use std::ffi::{c_int, c_void};
use std::ptr::null_mut;

use objc2_core_foundation::{CFAllocator, CFAllocatorContext, CFIndex, CFMutableData, CFRetained};

struct Allocator;

#[global_allocator]
static ALLOCATOR: Allocator = Allocator;

const LARGE: usize = 128 << 10;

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

/// Holds the size of a block, in front of it.
const HEAD: usize = 16;

/// ImageIO writes a file into it. In one of the system every step of its growth would stay behind.
pub fn growing_data() -> Option<CFRetained<CFMutableData>> {
    fn layout(size: usize) -> Layout {
        Layout::from_size_align(HEAD + size, HEAD).expect("a size of CoreFoundation")
    }
    unsafe fn with_size(block: *mut u8, size: usize) -> *mut c_void {
        if block.is_null() {
            return null_mut();
        }
        unsafe {
            block.cast::<usize>().write(size);
            block.add(HEAD).cast()
        }
    }
    unsafe fn block_of(data: *mut c_void) -> (*mut u8, Layout) {
        unsafe {
            let block = data.cast::<u8>().sub(HEAD);
            (block, layout(block.cast::<usize>().read()))
        }
    }
    unsafe extern "C-unwind" fn allocate(size: CFIndex, _: usize, _: *mut c_void) -> *mut c_void {
        let size = size as usize;
        unsafe { with_size(alloc(layout(size)), size) }
    }
    unsafe extern "C-unwind" fn reallocate(
        data: *mut c_void,
        size: CFIndex,
        _: usize,
        _: *mut c_void,
    ) -> *mut c_void {
        let size = size as usize;
        unsafe {
            let (block, old) = block_of(data);
            with_size(realloc(block, old, layout(size).size()), size)
        }
    }
    unsafe extern "C-unwind" fn deallocate(data: *mut c_void, _: *mut c_void) {
        unsafe {
            let (block, layout) = block_of(data);
            dealloc(block, layout);
        }
    }
    let mut context = CFAllocatorContext {
        version: 0,
        info: null_mut(),
        retain: None,
        release: None,
        copyDescription: None,
        allocate: Some(allocate),
        reallocate: Some(reallocate),
        deallocate: Some(deallocate),
        preferredSize: None,
    };
    let allocator = unsafe { CFAllocator::new(None, &mut context) }?;
    CFMutableData::new(Some(&allocator), 0)
}

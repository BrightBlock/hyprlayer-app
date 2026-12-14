//! macOS's malloc keeps every freed page charged to the process until memory pressure, so a
//! burst of large transfers stays as its high-water. Blocks from `THRESHOLD` up map straight
//! from the VM and unmap on free, which glibc does for itself once its threshold is pinned.

use std::alloc::{GlobalAlloc, Layout, System};

const THRESHOLD: usize = 128 * 1024;

pub struct LargeBlocks;

fn mapped(layout: Layout) -> bool {
    // mmap aligns to a page, at least 4 KiB everywhere.
    layout.size() >= THRESHOLD && layout.align() <= 4096
}

/// Fresh anonymous pages for `size` bytes, or null. They are zero.
fn map(size: usize) -> *mut u8 {
    // SAFETY: a null hint with MAP_PRIVATE | MAP_ANON asks for new pages and touches no
    // existing memory; failure comes back as MAP_FAILED.
    let block = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        )
    };
    if block == libc::MAP_FAILED {
        std::ptr::null_mut()
    } else {
        block.cast()
    }
}

// SAFETY: a block goes back to whichever of `System` and the VM it came from, decided by the
// same `Layout` on both sides.
unsafe impl GlobalAlloc for LargeBlocks {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if mapped(layout) {
            return map(layout.size());
        }
        // SAFETY: `layout` has a non-zero size, as `alloc`'s caller guarantees.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if mapped(layout) {
            return map(layout.size());
        }
        // SAFETY: `layout` has a non-zero size, as `alloc_zeroed`'s caller guarantees.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if mapped(layout) {
            // SAFETY: a mapped layout's `block` is a live `map` of `layout.size()` bytes, and
            // `dealloc`'s caller gives it up.
            unsafe { libc::munmap(block.cast(), layout.size()) };
        } else {
            // SAFETY: an unmapped layout's `block` came from `System` with this same layout.
            unsafe { System.dealloc(block, layout) };
        }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else {
            return std::ptr::null_mut();
        };
        if !mapped(layout) && !mapped(new_layout) {
            // SAFETY: `block` came from `System` with `layout`, and `new_size` is non-zero, as
            // `realloc`'s caller guarantees.
            return unsafe { System.realloc(block, layout, new_size) };
        }
        // SAFETY: `new_layout`'s size is `new_size`, non-zero as `realloc`'s caller guarantees.
        let moved = unsafe { self.alloc(new_layout) };
        if moved.is_null() {
            return moved;
        }
        // SAFETY: `block` holds `layout.size()` bytes and `moved` holds `new_size`, and a fresh
        // allocation cannot overlap a live one.
        unsafe { std::ptr::copy_nonoverlapping(block, moved, layout.size().min(new_size)) };
        // SAFETY: `block` came from this allocator with `layout`, and the caller gives it up.
        unsafe { self.dealloc(block, layout) };
        moved
    }
}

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

// SAFETY: a block goes back to whichever of `System` and the VM it came from, decided by the
// same `Layout` on both sides.
unsafe impl GlobalAlloc for LargeBlocks {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !mapped(layout) {
            // SAFETY: the caller's contract for `alloc` is `System`'s.
            return unsafe { System.alloc(layout) };
        }
        // SAFETY: an anonymous private mapping of `layout.size()` bytes names no existing memory.
        let block = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                layout.size(),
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

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if mapped(layout) {
            // Fresh anonymous pages are zero.
            // SAFETY: the caller's contract for `alloc_zeroed` is `alloc`'s.
            unsafe { self.alloc(layout) }
        } else {
            // SAFETY: the caller's contract for `alloc_zeroed` is `System`'s.
            unsafe { System.alloc_zeroed(layout) }
        }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if mapped(layout) {
            // SAFETY: a mapped layout's block came from `alloc`'s mmap of the same size.
            unsafe { libc::munmap(block.cast(), layout.size()) };
        } else {
            // SAFETY: an unmapped layout's block came from `System` with this layout.
            unsafe { System.dealloc(block, layout) };
        }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: `realloc`'s caller guarantees `new_size` rounded to `layout.align()` fits an isize.
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        if !mapped(layout) && !mapped(new_layout) {
            // SAFETY: both layouts are `System`'s, and the caller's contract is its `realloc`'s.
            return unsafe { System.realloc(block, layout, new_size) };
        }
        // SAFETY: `new_layout` has a non-zero size, as `realloc`'s caller guarantees `new_size` does.
        let moved = unsafe { self.alloc(new_layout) };
        if !moved.is_null() {
            // SAFETY: `block` holds `layout.size()` bytes, `moved` holds `new_size`, and they are
            // distinct allocations; `block` is then freed with the layout it was allocated with.
            unsafe {
                std::ptr::copy_nonoverlapping(block, moved, layout.size().min(new_size));
                self.dealloc(block, layout);
            }
        }
        moved
    }
}

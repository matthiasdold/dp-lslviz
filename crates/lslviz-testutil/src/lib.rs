//! # lslviz-testutil
//!
//! Test helpers shared by the library crates. **Only ever a
//! `[dev-dependencies]` entry**: nothing here may end up in the application.
//!
//! ## Counting allocator
//!
//! `AGENTS.md` requires every hot-path function to be tested for heap
//! allocations. A test binary installs [`CountingAlloc`] as its global
//! allocator; [`assert_no_alloc`] then fails if a closure allocates.
//!
//! ```ignore
//! #[cfg(test)]
//! #[global_allocator]
//! static ALLOC: lslviz_testutil::CountingAlloc = lslviz_testutil::CountingAlloc;
//!
//! lslviz_testutil::assert_no_alloc(|| writer.push_interleaved(&chunk));
//! ```
//!
//! The counter is **per thread**, so tests running in parallel (cargo runs
//! them on several threads) don't see each other's allocations.

// Why `unsafe` is allowed here: implementing `GlobalAlloc` is `unsafe` by
// definition (the compiler can't check that an allocator returns valid
// memory). We only forward to the system allocator and count. This crate is
// a dev-dependency, so this code never runs in the application.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    // `const { … }` initialisation: no lazy setup, so reading the counter
    // never allocates (which would recurse into the allocator).
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn count_one() {
    // `try_with` instead of `with`: never panic inside the allocator, even
    // while a thread is shutting down.
    let _ = ALLOCATIONS.try_with(|c| c.set(c.get() + 1));
}

/// A global allocator that forwards to the system allocator and counts
/// allocations per thread.
pub struct CountingAlloc;

// SAFETY: every method forwards its arguments unchanged to `System`, which
// upholds the `GlobalAlloc` contract; the only addition is incrementing a
// `const`-initialised thread-local `Cell`, which never allocates.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count_one();
        // SAFETY: the caller upholds `alloc`'s contract (non-zero size);
        // we pass the layout through unchanged.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count_one();
        // SAFETY: as in `alloc`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count_one();
        // SAFETY: the caller guarantees `ptr` came from this allocator with
        // `layout`, and all our allocations come from `System`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller guarantees `ptr` came from this allocator with
        // `layout`, and all our allocations come from `System`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// Runs `f` and returns its result plus the number of allocations (and
/// reallocations) it made on this thread. Only meaningful in a binary that
/// installed [`CountingAlloc`].
pub fn count_allocations<R>(f: impl FnOnce() -> R) -> (R, u64) {
    let before = ALLOCATIONS.with(Cell::get);
    let r = f();
    let after = ALLOCATIONS.with(Cell::get);
    (r, after - before)
}

/// Panics if `f` allocates on this thread.
#[track_caller]
pub fn assert_no_alloc<R>(f: impl FnOnce() -> R) -> R {
    let (r, n) = count_allocations(f);
    assert_eq!(n, 0, "expected no heap allocations, got {n}");
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[global_allocator]
    static ALLOC: CountingAlloc = CountingAlloc;

    #[test]
    fn counts_allocations_and_passes_allocation_free_code() {
        let (_, n) = count_allocations(|| std::hint::black_box(vec![1u8; 10]));
        assert!(n >= 1);
        let mut buf = Vec::with_capacity(16);
        assert_no_alloc(|| {
            buf.clear();
            buf.extend_from_slice(&[1, 2, 3]);
        });
    }

    #[test]
    #[should_panic(expected = "expected no heap allocations")]
    fn detects_an_allocation() {
        assert_no_alloc(|| std::hint::black_box(Box::new(5)));
    }
}

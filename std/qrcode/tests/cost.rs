//! What drawing a `<qr-code>` costs a frame.
//!
//! Every frame that repaints the window builds each element's path again,
//! so a page of many codes pays it many times over while anything on the
//! page animates or scrolls. The path is built in one allocation and the
//! walk over the symbol's runs allocates nothing; these cases count the
//! allocations on the calling thread to keep it that way.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use lumen_qrcode::paint::{fit, modules_path};
use lumen_qrcode::{Level, encode};

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

/// The system allocator, counting the allocations each thread makes.
struct Counting;

// SAFETY: every call is passed straight to the system allocator; the count
// is a thread-local `Cell` with a const initializer, which allocates nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|n| n.set(n.get() + 1));
        // SAFETY: the caller's contract for `alloc`, passed on unchanged.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract for `dealloc`, passed on unchanged.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.with(|n| n.set(n.get() + 1));
        // SAFETY: the caller's contract for `realloc`, passed on unchanged.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// The allocations `f` makes on this thread.
fn allocations<T>(f: impl FnOnce() -> T) -> (T, u64) {
    let before = ALLOCATIONS.with(Cell::get);
    let out = f();
    (out, ALLOCATIONS.with(Cell::get) - before)
}

#[test]
fn walking_the_runs_allocates_nothing() {
    let symbol = encode("https://lumenfx.dev/docs/guides", Level::High).expect("encodes");
    let (runs, made) = allocations(|| symbol.runs().count());
    assert!(runs > symbol.size, "a symbol has runs on every row");
    assert_eq!(made, 0);
}

#[test]
fn the_path_is_built_in_one_allocation_whatever_the_symbol() {
    for value in ["hi", &"https://lumenfx.dev/".repeat(20)] {
        let symbol = encode(value, Level::Medium).expect("encodes");
        let layout = fit((0.0, 0.0, 300.0, 300.0), symbol.size, 4, true).expect("fits");
        let (path, made) = allocations(|| modules_path(&symbol, layout));
        assert!(!path.elements().is_empty());
        assert_eq!(made, 1, "{} modules per side", symbol.size);
    }
}

//! Per-thread allocation counter for tests; the lib test binary has one global allocator.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};
thread_local! { static BYTES: Cell<Option<usize>> = const { Cell::new(None) }; }
struct Counter;
fn charge(size: usize) {
    let _ = BYTES.try_with(|b| {
        if let Some(n) = b.get() {
            b.set(Some(n.saturating_add(size)));
        }
    });
}
unsafe impl GlobalAlloc for Counter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        charge(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        charge(size);
        unsafe { System.realloc(ptr, layout, size) }
    }
}
#[global_allocator]
static ALLOCATOR: Counter = Counter;
pub fn measure<T>(f: impl FnOnce() -> T) -> (T, usize) {
    BYTES.with(|b| b.set(Some(0)));
    let result = f();
    let bytes = BYTES.with(|b| b.replace(None).unwrap());
    (result, bytes)
}

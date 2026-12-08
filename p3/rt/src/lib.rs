//! What wohl's component glue (`crates/wohl-*/src/wasm_component.rs`) takes from `std`, for a
//! `no_std` build without WASI imports:
//!
//! * [`Mutex`] and [`OnceLock`] with the subset of the `std::sync` API the glue uses. A component
//!   instance is single-threaded, so plain cells are enough.
//! * A heap: the async export runtime of wit-bindgen and the `Vec` results allocate *and free*,
//!   so the refusing allocator of the scalar components (`components/rt`) doesn't do here. The
//!   heap is the rest of the linear memory after `__heap_base`, so it costs no data segment.
//! * A panic handler that traps.
#![no_std]

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr::{self, NonNull};

/// `std::sync::Mutex` for a single-threaded instance: `lock` never blocks and never fails.
pub struct Mutex<T>(UnsafeCell<T>);

// SAFETY: a component instance runs on one thread, and wit-bindgen's export runtime doesn't
// re-enter an export while another one holds the guard (wohl's exports never await).
unsafe impl<T> Sync for Mutex<T> {}

pub struct Guard<'a, T>(&'a mut T);

impl<T> Mutex<T> {
    pub const fn new(t: T) -> Self {
        Mutex(UnsafeCell::new(t))
    }

    pub fn lock(&self) -> Result<Guard<'_, T>, ()> {
        // SAFETY: see `Sync` above; there is at most one guard at a time.
        Ok(Guard(unsafe { &mut *self.0.get() }))
    }
}

impl<T> core::ops::Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0
    }
}

impl<T> core::ops::DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.0
    }
}

/// `std::sync::OnceLock`, single-threaded.
pub struct OnceLock<T>(UnsafeCell<Option<T>>);

// SAFETY: single-threaded, see `Mutex`.
unsafe impl<T> Sync for OnceLock<T> {}

impl<T> OnceLock<T> {
    pub const fn new() -> Self {
        OnceLock(UnsafeCell::new(None))
    }

    pub fn get_or_init(&self, f: impl FnOnce() -> T) -> &T {
        // SAFETY: single-threaded; the value is written once and never moved afterwards.
        let slot = unsafe { &mut *self.0.get() };
        slot.get_or_insert_with(f)
    }
}

unsafe extern "C" {
    /// First byte after the data and the shadow stack, defined by wasm-ld.
    static __heap_base: u8;
}

struct Heap(UnsafeCell<Option<linked_list_allocator::Heap>>);

// SAFETY: single-threaded.
unsafe impl Sync for Heap {}

impl Heap {
    /// The heap, initialised on first use with the rest of linear memory 0.
    fn get(&self) -> &mut linked_list_allocator::Heap {
        // SAFETY: single-threaded, and no reference returned here outlives one alloc/dealloc call.
        let heap = unsafe { &mut *self.0.get() };
        heap.get_or_insert_with(|| {
            let start = ptr::addr_of!(__heap_base) as usize;
            let end = core::arch::wasm32::memory_size::<0>() * 65536;
            // SAFETY: [__heap_base, end of memory) is unused by anything else in this module.
            unsafe { linked_list_allocator::Heap::new(start as *mut u8, end - start) }
        })
    }
}

static HEAP: Heap = Heap(UnsafeCell::new(None));

struct Alloc;

// SAFETY: forwards to one linked-list heap; pointers are freed with the layout they got.
unsafe impl GlobalAlloc for Alloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        HEAP.get().allocate_first_fit(layout).map_or(ptr::null_mut(), NonNull::as_ptr)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `alloc` with this `layout`.
        unsafe { HEAP.get().deallocate(NonNull::new_unchecked(ptr), layout) }
    }
}

#[global_allocator]
static ALLOC: Alloc = Alloc;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    core::arch::wasm32::unreachable()
}

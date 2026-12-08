//! Two heaps behind one global allocator.
//!
//! * Internal SRAM (136 KiB) for wasmi: compiled module plus its instance.
//! * External SDRAM (1 MiB) for Wasmtime: the composed component has four linear memories of one
//!   64 KiB page each, which don't fit into the F429's 192 KiB of internal SRAM.
//!
//! Allocations go to SRAM unless they happen inside [`in_sdram`]. Deallocations are routed by
//! address, so it doesn't matter where memory is freed.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::Cell;
use core::mem::MaybeUninit;
use core::ptr::addr_of_mut;

use critical_section::Mutex;
use embedded_alloc::LlffHeap as Heap;

pub const SRAM_SIZE: usize = if cfg!(all(feature = "multi", feature = "wamr-aot")) {
    // WAMR with its AoT code in SRAM needs 98 KiB plus load-time buffers. More would push the
    // 32 KiB-aligned multi memories past the end of SRAM.
    108 * 1024
} else if cfg!(feature = "multi") {
    100 * 1024
} else {
    136 * 1024
};
pub const SDRAM_SIZE: usize = 1024 * 1024;

static mut SRAM_MEM: [MaybeUninit<u8>; SRAM_SIZE] = [MaybeUninit::uninit(); SRAM_SIZE];
#[unsafe(link_section = ".sdram")]
static mut SDRAM_MEM: [MaybeUninit<u8>; SDRAM_SIZE] = [MaybeUninit::uninit(); SDRAM_SIZE];

pub struct Heaps {
    pub sram: Heap,
    pub sdram: Heap,
    use_sdram: Mutex<Cell<bool>>,
}

#[global_allocator]
pub static HEAPS: Heaps = Heaps { sram: Heap::empty(), sdram: Heap::empty(), use_sdram: Mutex::new(Cell::new(false)) };

/// Initialise the SRAM heap.
///
/// # Safety
/// Call once, before any allocation.
pub unsafe fn init_sram() {
    unsafe { HEAPS.sram.init(addr_of_mut!(SRAM_MEM) as usize, SRAM_SIZE) };
}

/// Initialise the SDRAM heap.
///
/// # Safety
/// Call once, after the SDRAM controller is up and before [`in_sdram`].
pub unsafe fn init_sdram() {
    unsafe { HEAPS.sdram.init(addr_of_mut!(SDRAM_MEM) as usize, SDRAM_SIZE) };
}

/// Runs `f` with every allocation it makes placed in SDRAM.
pub fn in_sdram<R>(f: impl FnOnce() -> R) -> R {
    let prev = critical_section::with(|cs| HEAPS.use_sdram.borrow(cs).replace(true));
    let r = f();
    critical_section::with(|cs| HEAPS.use_sdram.borrow(cs).set(prev));
    r
}

fn in_sdram_range(ptr: *mut u8) -> bool {
    let base = addr_of_mut!(SDRAM_MEM) as usize;
    (base..base + SDRAM_SIZE).contains(&(ptr as usize))
}

// SAFETY: forwards to two independent LLFF heaps; every pointer is freed by the heap it came from.
unsafe impl GlobalAlloc for Heaps {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let sdram = critical_section::with(|cs| self.use_sdram.borrow(cs).get());
        unsafe { if sdram { self.sdram.alloc(layout) } else { self.sram.alloc(layout) } }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe {
            if in_sdram_range(ptr) {
                self.sdram.dealloc(ptr, layout)
            } else {
                self.sram.dealloc(ptr, layout)
            }
        }
    }
}

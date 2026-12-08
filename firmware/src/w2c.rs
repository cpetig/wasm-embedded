//! The fused module as C: wabt's wasm2c output compiled by clang (see build_w2c.rs and
//! wasm2c/rt.c). Bounds checks are explicit compares against the memory's byte size, the
//! software-check configuration comparable to synth's `--safety-bounds software`.

use core::mem::MaybeUninit;
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::synth_abi::LINMEM_BYTES;

#[repr(C, align(8))]
struct LinMem([u8; LINMEM_BYTES]);

/// The module's linear memory, in CCM RAM next to synth's (see memory.x).
#[unsafe(link_section = ".w2c_linmem")]
static mut LINMEM: MaybeUninit<LinMem> = MaybeUninit::uninit();

unsafe extern "C" {
    fn w2c_rt_instantiate(mem: *mut u8);
    fn w2c_rt_configure(a: u32, b: u32, c: u32) -> u32;
    fn w2c_rt_temp(a: u32, b: u32) -> u32;
    fn w2c_rt_door(a: u32, b: u32) -> u32;
    fn w2c_rt_tick(a: u32) -> u32;
}

/// Called by the C runtime's `wasm_rt_trap`; a trap ends the demo like a HardFault does for synth.
#[unsafe(no_mangle)]
extern "C" fn w2c_trap(reason: u32) -> ! {
    defmt::panic!("wasm2c trap (wasm_rt_trap_t {})", reason)
}

static TAKEN: AtomicBool = AtomicBool::new(false);

/// The single instance of the wasm2c-compiled module.
pub struct W2c(());

impl W2c {
    pub fn instantiate() -> Option<Self> {
        if TAKEN.swap(true, Ordering::AcqRel) {
            return None;
        }
        let mut this = W2c(());
        this.reset();
        Some(this)
    }

    /// Re-instantiate in place: zeroed memory, globals and data segments from the generated code.
    pub fn reset(&mut self) {
        // SAFETY: `&mut self` proves exclusive access; the buffer is LINMEM_BYTES long and 8-aligned.
        unsafe { w2c_rt_instantiate(addr_of_mut!(LINMEM).cast()) }
    }

    // SAFETY (all four): the C side's instance is initialised by `reset` and `&mut self`
    // serialises calls.
    pub fn configure(&mut self, freeze_cc: i32, overheat_cc: i32, rate_cc: i32) -> u32 {
        unsafe { w2c_rt_configure(freeze_cc as u32, overheat_cc as u32, rate_cc as u32) }
    }
    pub fn temp_reading(&mut self, value_cc: i32, time_s: u32) -> u32 {
        unsafe { w2c_rt_temp(value_cc as u32, time_s) }
    }
    pub fn door_event(&mut self, open: bool, time_s: u32) -> u32 {
        unsafe { w2c_rt_door(open as u32, time_s) }
    }
    pub fn tick(&mut self, time_s: u32) -> u32 {
        unsafe { w2c_rt_tick(time_s) }
    }
}

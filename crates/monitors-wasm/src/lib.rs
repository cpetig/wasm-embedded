//! wasm32 core module exporting `monitors-core` through a scalar C ABI.
//!
//! Exports (all i32): `mon_init`, `mon_configure`, `mon_temp`, `mon_door`, `mon_tick`.
//! No imports: the module is a pure, sandboxed computation. synth turns it into a
//! relocatable Thumb-2 object that the firmware calls through its R9/R10/R11 trampoline.
#![no_std]

use core::mem::MaybeUninit;
use core::ptr::addr_of_mut;
use monitors_core::Monitors;

static mut MON: MaybeUninit<Monitors> = MaybeUninit::uninit();

fn mon() -> &'static mut Monitors {
    // SAFETY: wasm is single-threaded and the embedder calls `mon_init` before anything else.
    unsafe { (*addr_of_mut!(MON)).assume_init_mut() }
}

/// Must be called once before any other export.
#[unsafe(no_mangle)]
pub extern "C" fn mon_init() {
    // SAFETY: see `mon`.
    unsafe { (*addr_of_mut!(MON)).write(Monitors::new()) };
}

/// Thresholds in centidegrees; returns 0 or `E_CONFIG`.
#[unsafe(no_mangle)]
pub extern "C" fn mon_configure(freeze_cc: i32, overheat_cc: i32, rate_cc: i32) -> u32 {
    mon().configure(freeze_cc, overheat_cc, rate_cc, DOOR_MAX_OPEN_S)
}

/// The door may stay open this long before `A_DOOR_OPEN_TOO_LONG`. Kept out of the
/// export signature so every export fits the firmware's three-argument trampoline.
const DOOR_MAX_OPEN_S: u32 = 10;

#[unsafe(no_mangle)]
pub extern "C" fn mon_temp(value_cc: i32, time_s: u32) -> u32 {
    mon().temp_reading(value_cc, time_s)
}

#[unsafe(no_mangle)]
pub extern "C" fn mon_door(open: u32, time_s: u32) -> u32 {
    mon().door_event(open != 0, time_s)
}

#[unsafe(no_mangle)]
pub extern "C" fn mon_tick(time_s: u32) -> u32 {
    mon().tick(time_s)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    core::arch::wasm32::unreachable()
}

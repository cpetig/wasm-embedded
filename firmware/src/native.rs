//! Wasmtime running the composed component as *native Thumb-2 machine code* (Cranelift arm32
//! backend, compiled ahead of time on the host by `thumb-precompile`) executed in place from
//! flash (feature `wasmtime-native`). Same component and exports as `pulley.rs`; only the code
//! format differs. Linear memories and everything else Wasmtime allocates are in the SDRAM heap.

use alloc::sync::Arc;
use core::ptr::NonNull;

use wasmtime_arm32::component::{Component, Linker, TypedFunc};
use wasmtime_arm32::{CustomCodeMemory, Engine, Store};

use crate::heap::in_sdram;
use crate::native_config::config;

/// Returned by an export call that trapped.
pub const TRAP: u32 = u32::MAX;

const INTERFACE: &str = "wasm-embedded:monitors/monitors@0.1.0";

#[repr(C, align(4096))]
struct Aligned<T: ?Sized>(T);

static CWASM: &Aligned<[u8]> =
    &Aligned(*include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../build/monitors.thumb.cwasm")));

/// Size of the precompiled component in flash.
pub const CWASM_BYTES: usize = CWASM.0.len();

struct Exports {
    configure: TypedFunc<(i32, i32, i32), (u32,)>,
    temp: TypedFunc<(i32, u32), (u32,)>,
    door: TypedFunc<(bool, u32), (u32,)>,
    tick: TypedFunc<(u32,), (u32,)>,
}

pub struct Native {
    engine: Engine,
    component: Component,
    store: Store<()>,
    exports: Exports,
}

/// The code runs where the `.cwasm` already is: flash, which is executable and never written, so
/// there is nothing to protect or unprotect. The Cortex-M4 has no instruction cache, but a
/// barrier pair is cheap insurance against prefetched stale instructions.
pub(crate) struct FlashCode;

impl CustomCodeMemory for FlashCode {
    fn required_alignment(&self) -> usize {
        4096
    }
    fn publish_executable(&self, _ptr: *const u8, _len: usize) -> wasmtime_arm32::Result<()> {
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
        Ok(())
    }
    fn unpublish_executable(&self, _ptr: *const u8, _len: usize) -> wasmtime_arm32::Result<()> {
        Ok(())
    }
}

#[cfg(not(feature = "wasmtime"))]
mod tls {
    // The TLS hooks are defined once, by `pulley.rs` when it is built, otherwise here.
    /// Wasmtime keeps one pointer of per-thread state for each slot. The firmware is single-threaded.
    static mut TLS: [*mut u8; 2] = [core::ptr::null_mut(); 2];

    #[unsafe(no_mangle)]
    extern "C" fn wasmtime_tls_get(slot: usize) -> *mut u8 {
        // SAFETY: single-threaded; Wasmtime is only used from the main task.
        unsafe { TLS[slot] }
    }

    #[unsafe(no_mangle)]
    extern "C" fn wasmtime_tls_set(slot: usize, ptr: *mut u8) {
        // SAFETY: see `wasmtime_tls_get`.
        unsafe { TLS[slot] = ptr }
    }

}

impl Native {
    pub fn new() -> wasmtime_arm32::Result<Self> {
        in_sdram(|| {
            let engine = Engine::new(&{
                let mut c = config(None);
                c.with_custom_code_memory(Some(Arc::new(FlashCode)));
                c
            })?;
            // SAFETY: the bytes were produced by pulley-precompile from the same Wasmtime source
            // and configuration, live in flash for the whole program and are never modified.
            let component = unsafe { Component::deserialize_raw(&engine, NonNull::from(&CWASM.0))? };
            let mut store = Store::new(&engine, ());
            let exports = Self::instantiate(&engine, &component, &mut store)?;
            Ok(Native { engine, component, store, exports })
        })
    }

    fn instantiate(engine: &Engine, component: &Component, store: &mut Store<()>) -> wasmtime_arm32::Result<Exports> {
        let instance = Linker::<()>::new(engine).instantiate(&mut *store, component)?;
        let iface = component
            .get_export_index(None, INTERFACE)
            .ok_or_else(|| wasmtime_arm32::format_err!("no export {INTERFACE}"))?;
        let func = |name: &str| {
            component
                .get_export_index(Some(&iface), name)
                .ok_or_else(|| wasmtime_arm32::format_err!("no export {INTERFACE}#{name}"))
        };
        Ok(Exports {
            configure: instance.get_typed_func(&mut *store, &func("configure")?)?,
            temp: instance.get_typed_func(&mut *store, &func("temp")?)?,
            door: instance.get_typed_func(&mut *store, &func("door")?)?,
            tick: instance.get_typed_func(&mut *store, &func("tick")?)?,
        })
    }

    /// Fresh instance (new store, new linear memories); the component is kept.
    pub fn reset(&mut self) -> wasmtime_arm32::Result<()> {
        in_sdram(|| {
            self.store = Store::new(&self.engine, ());
            self.exports = Self::instantiate(&self.engine, &self.component, &mut self.store)?;
            Ok(())
        })
    }

    fn done(r: wasmtime_arm32::Result<(u32,)>) -> u32 {
        r.map(|(v,)| v).unwrap_or_else(|e| {
            defmt::error!("wasmtime trap: {}", defmt::Display2Format(&e));
            TRAP
        })
    }

    pub fn configure(&mut self, freeze_cc: i32, overheat_cc: i32, rate_cc: i32) -> u32 {
        in_sdram(|| Self::done(self.exports.configure.call(&mut self.store, (freeze_cc, overheat_cc, rate_cc))))
    }
    pub fn temp_reading(&mut self, value_cc: i32, time_s: u32) -> u32 {
        in_sdram(|| Self::done(self.exports.temp.call(&mut self.store, (value_cc, time_s))))
    }
    pub fn door_event(&mut self, open: bool, time_s: u32) -> u32 {
        in_sdram(|| Self::done(self.exports.door.call(&mut self.store, (open, time_s))))
    }
    pub fn tick(&mut self, time_s: u32) -> u32 {
        in_sdram(|| Self::done(self.exports.tick.call(&mut self.store, (time_s,))))
    }
}

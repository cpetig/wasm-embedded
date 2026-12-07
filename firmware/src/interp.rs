//! The interpreter baseline: the *same* `build/monitors.wasm` that synth compiled, run by wasmi.
//!
//! Its linear memory and compiled code live on the heap in internal SRAM (see `main.rs`), so the
//! comparison against the AoT build is not skewed by slower external SDRAM.

use crate::synth_abi::{EXPORT_NAMES, INIT_EXPORT};
use wasmi::{CompilationMode, Config, Engine, Linker, Module, Store, TypedFunc};

static WASM: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../build/monitors.wasm"));

/// Returned by an export call that trapped.
pub const TRAP: u32 = u32::MAX;

struct Exports {
    configure: TypedFunc<(i32, i32, i32), i32>,
    temp: TypedFunc<(i32, i32), i32>,
    door: TypedFunc<(i32, i32), i32>,
    tick: TypedFunc<i32, i32>,
}

pub struct Interp {
    engine: Engine,
    module: Module,
    store: Store<()>,
    exports: Exports,
}

impl Interp {
    pub fn new() -> Result<Self, wasmi::Error> {
        if cfg!(feature = "wasmi-in-sdram") {
            return crate::heap::in_sdram(Self::new_here);
        }
        Self::new_here()
    }

    fn new_here() -> Result<Self, wasmi::Error> {
        let mut config = Config::default();
        // Translate everything up front so no call pays for lazy compilation.
        config.compilation_mode(CompilationMode::Eager);
        // The fused components declare a byte-granular memory (`--memory-page-size 1`).
        config.wasm_custom_page_sizes(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, WASM)?;
        let mut store = Store::new(&engine, ());
        let exports = Self::instantiate(&engine, &module, &mut store)?;
        Ok(Interp { engine, module, store, exports })
    }

    fn instantiate(engine: &Engine, module: &Module, store: &mut Store<()>) -> Result<Exports, wasmi::Error> {
        let instance = Linker::<()>::new(engine).instantiate_and_start(&mut *store, module)?;
        if let Some(init) = INIT_EXPORT {
            instance.get_typed_func::<(), ()>(&*store, init)?.call(&mut *store, ())?;
        }
        let [configure, temp, door, tick] = EXPORT_NAMES;
        Ok(Exports {
            configure: instance.get_typed_func(&*store, configure)?,
            temp: instance.get_typed_func(&*store, temp)?,
            door: instance.get_typed_func(&*store, door)?,
            tick: instance.get_typed_func(&*store, tick)?,
        })
    }

    /// Fresh instance (new store, new linear memory); the compiled module is kept.
    pub fn reset(&mut self) -> Result<(), wasmi::Error> {
        if cfg!(feature = "wasmi-in-sdram") {
            return crate::heap::in_sdram(|| self.reset_here());
        }
        self.reset_here()
    }

    fn reset_here(&mut self) -> Result<(), wasmi::Error> {
        // Replacing the store drops the old instance and its 64 KiB memory first.
        self.store = Store::new(&self.engine, ());
        self.exports = Self::instantiate(&self.engine, &self.module, &mut self.store)?;
        Ok(())
    }

    fn done(r: Result<i32, wasmi::Error>) -> u32 {
        r.map(|v| v as u32).unwrap_or_else(|e| {
            defmt::error!("wasmi trap: {}", defmt::Display2Format(&e));
            TRAP
        })
    }

    pub fn configure(&mut self, freeze_cc: i32, overheat_cc: i32, rate_cc: i32) -> u32 {
        Self::done(self.exports.configure.call(&mut self.store, (freeze_cc, overheat_cc, rate_cc)))
    }
    pub fn temp_reading(&mut self, value_cc: i32, time_s: u32) -> u32 {
        Self::done(self.exports.temp.call(&mut self.store, (value_cc, time_s as i32)))
    }
    pub fn door_event(&mut self, open: bool, time_s: u32) -> u32 {
        Self::done(self.exports.door.call(&mut self.store, (open as i32, time_s as i32)))
    }
    pub fn tick(&mut self, time_s: u32) -> u32 {
        Self::done(self.exports.tick.call(&mut self.store, time_s as i32))
    }
}

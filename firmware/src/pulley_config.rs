//! Wasmtime configuration shared by the host precompiler (`pulley-precompile/`) and the firmware.
//! A precompiled `.cwasm` only loads into an engine built from the same Wasmtime source with the
//! same settings, so both sides compile this file as a module.
//!
//! The firmware has no virtual memory and no signal handlers: linear memories are plain heap
//! allocations (`MallocMemory`), which requires no reservation, no guard pages and no
//! copy-on-write images. Traps are explicit checks in the Pulley bytecode.
pub fn config() -> wasmtime::Config {
    let mut c = wasmtime::Config::new();
    c.target("pulley32").expect("pulley32 target");
    c.signals_based_traps(false);
    c.memory_reservation(0);
    c.memory_guard_size(0);
    c.memory_reservation_for_growth(0);
    c.guard_before_linear_memory(false);
    c.memory_init_cow(false);
    // Size of the Pulley interpreter's own stack (heap-allocated). The components' shadow stacks
    // live in their linear memories, so this only holds Pulley frames.
    c.max_wasm_stack(32 * 1024);
    // The components are MVP code. Without SIMD the firmware can drop the interpreter's SIMD
    // opcodes (`--cfg pulley_disable_interp_simd` in firmware/.cargo/config.toml).
    c.wasm_relaxed_simd(false);
    c.wasm_simd(false);
    c
}

//! Wasmtime configuration for the *native* (Cranelift arm32, Thumb-2) engine, shared by the host
//! precompiler (`native-precompile`) and the firmware. Same settings
//! as `pulley_config.rs` except that the code is machine code, not Pulley bytecode.
//!
//! `target` is `Some("thumbv7em-none-eabihf")` on the host (cross-compilation); the firmware
//! itself is that target, so it passes `None`.
pub fn config(target: Option<&str>) -> wasmtime_arm32::Config {
    let mut c = wasmtime_arm32::Config::new();
    if let Some(t) = target {
        c.target(t).expect("native arm target");
    }
    c.signals_based_traps(false);
    c.memory_reservation(0);
    c.memory_guard_size(0);
    c.memory_reservation_for_growth(0);
    c.guard_before_linear_memory(false);
    c.memory_init_cow(false);
    // Wasm frames live on the real (MSP) stack here; see native.rs for how this was sized.
    c.max_wasm_stack(16 * 1024);
    c.wasm_relaxed_simd(false);
    // SIMD test branch: v128 integer operations on the arm32 backend.
    c.wasm_simd(true);
    c
}

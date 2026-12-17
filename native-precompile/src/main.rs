//! `native-precompile <component.wasm> <out.cwasm> [target]`: compile a component to native
//! Thumb-2 code with the firmware's native Wasmtime configuration. `target` defaults to
//! `thumbv7em-none-eabihf`; stage A uses `armv7-unknown-linux-gnueabihf` (Thumb forced by the `thumb_mode` flag).
use std::{env, fs, process::ExitCode};

#[path = "../../firmware/src/native_config.rs"]
mod native_config;
use native_config::config;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    if args.len() < 3 || args.len() > 4 {
        eprintln!("usage: native-precompile <component.wasm> <out.cwasm> [target]");
        return ExitCode::FAILURE;
    }
    let target = args.get(3).map(String::as_str).unwrap_or("thumbv7em-none-eabihf");
    let mut cfg = config(Some(target));
    // Linux has no thumbv7 triple: compile for the armv7 triple and force Thumb-2 with the flag.
    if !target.starts_with("thumb") {
        // SAFETY: `thumb_mode` is a plain ISA mode flag of the arm32 backend.
        unsafe { cfg.cranelift_flag_enable("thumb_mode") };
    }
    // Cortex-M4F: FPv4-SP-D16 has no double-precision instructions; Wasmtime lowers f64 to builtins.
    // SAFETY: `has_fp64` is a plain ISA flag of the arm32 backend.
    // `NATIVE_FP64=1` keeps double-precision VFP code, for the negative control on the M4F only.
    if env::var_os("NATIVE_FP64").is_none() {
        unsafe { cfg.cranelift_flag_set("has_fp64", "false") };
    }
    let engine = wasmtime_arm32::Engine::new(&cfg).expect("engine");
    let wasm = fs::read(&args[1]).expect("read component");
    // A core module (the float self-test) or a component (the monitors), by the binary header.
    let cwasm = if wasm.get(4..8) == Some(&[1, 0, 0, 0]) {
        engine.precompile_module(&wasm).expect("precompile module")
    } else {
        engine.precompile_component(&wasm).expect("precompile")
    };
    fs::write(&args[2], &cwasm).expect("write cwasm");
    println!("  {target}: {} B component -> {} B .cwasm", wasm.len(), cwasm.len());
    ExitCode::SUCCESS
}

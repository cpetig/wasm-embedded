//! `pulley-precompile <component.wasm> <out.cwasm>`: compile a component to pulley32 bytecode with
//! the firmware's Wasmtime configuration.
use std::{env, fs, process::ExitCode};

#[path = "../../firmware/src/pulley_config.rs"]
mod pulley_config;
use pulley_config::config;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    let [_, input, output] = args.as_slice() else {
        eprintln!("usage: pulley-precompile <component.wasm> <out.cwasm>");
        return ExitCode::FAILURE;
    };
    let engine = wasmtime::Engine::new(&config()).expect("engine");
    let wasm = fs::read(input).expect("read component");
    let cwasm = engine.precompile_component(&wasm).expect("precompile");
    fs::write(output, &cwasm).expect("write cwasm");
    println!("  pulley32: {} B component -> {} B .cwasm", wasm.len(), cwasm.len());
    ExitCode::SUCCESS
}

> Filed as https://github.com/pulseengine/wohl/issues/140 on 2026-12-08.

**Title:** Component WIT lacks `async`, so current wasm-tools rejects the P3 components; the std glue pulls in 14 WASI interfaces

## Summary

The component crates (`crates/wohl-{temp,door,alert,leak,air,power}`) implement their WIT exports as
`async fn` and are built with `wasi_version = "p3"`, and the WIT comments say "P3 async: all
functions are async fn". But the functions in `crates/*/wit/*.wit` are plain `func`, so the async
bindings come from wit-bindgen's `async: true` option. That combination no longer works:

1. **Current tooling rejects the components.** With wit-bindgen 0.51 (the version in
   `MODULE.bazel.lock`) and `async: true`, the component builds, but wasm-tools 1.263 refuses it:
   ```
   $ wasm-tools validate --features all temp.wasm
   error: the `async` canonical option requires an async function type (at offset 0x149e1)
   ```
   The same happens for the `wasm32-wasip3` build. wit-bindgen 0.63 removed the option instead:
   ```
   error: the `async` option has been removed: functions that are `async` in WIT get async bindings
   by default, and `sync` opts them out
   ```
2. **The glue is std.** `wasm_component.rs` keeps the engine in `OnceLock<Mutex<_>>` and returns
   `Vec`s. Only that glue uses std, the verified engines are `no_std`. A `wasm32-wasip2` build then
   imports 14 WASI 0.2 interfaces (`wasi:io/*`, `wasi:cli/*`, `wasi:clocks/monotonic-clock`) and runs
   wasi-libc start-up code, none of which wohl calls; the wasip3 build imports the WASI 0.3
   equivalents. A host without WASI, such as a microcontroller, can't instantiate them. Each
   component is 85–110 KB.

## What works (verified with wit-bindgen 0.63, wasm-tools 1.263, rustc nightly 1.102)

- **WIT:** `s/: func(/: async func(/` on the three WIT files. The **unchanged** `wasm_component.rs`
  then builds with wit-bindgen's defaults, and the components validate.
- **no_std:** a crate that is `#![no_std]` with `extern crate alloc`, maps `std::sync::{Mutex, OnceLock}`
  to single-threaded `UnsafeCell` versions, provides a small `#[global_allocator]` (8 KiB
  `linked_list_allocator`) and a panic handler, and then `include!`s the unchanged
  `wasm_component.rs`. temp, door and alert then build as P3 components with **no WASI imports**,
  only the canonical built-ins (`context.get/set`, `task.return`, `task.cancel`, `waitable-set.*`).
  Sizes: 58 KB, 51 KB and 46 KB.

## Suggestion

1. Mark the WIT functions `async func` and drop `async: true` from the bindings. This also needs
   newer wit-bindgen and wasm-tools in `rules_wasm_component`.
2. Make the glue `no_std` + `alloc`: a single-threaded cell instead of `OnceLock<Mutex<_>>`
   (components are single-threaded), and a feature-gated allocator. Then the same components run on
   hosts without WASI, which fits the "STM32H7/Gale" hub target in CLAUDE.md.

## Context

I'm running wohl's temp, door and alert engines as components on an STM32F429 (Cortex-M4F) with
meld and synth: https://github.com/cpetig/wasm-embedded. So far that uses scalar WIT facades of my
own; these two points are what keeps wohl's own components out of that pipeline. Related: #99 (the
alert WIT lags the engine).

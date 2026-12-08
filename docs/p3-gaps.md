# What is missing for wohl's real P3 components on the MCU

State of 2026-12-08: meld 0.76.0, synth 0.91.0 and synth `main` (`c840aef4`), wit-bindgen 0.63,
wasm-tools 1.263. The detailed findings with commands and error texts are below. The scratch artifacts
they mention were in a temporary directory and are not kept.

## Short version

wohl's real components (`crates/wohl-{temp,door,alert}/src/wasm_component.rs`) use async lifts and
return `list<record>` and `result<_, string>`. They don't import each other, so there is nothing to
compose; meld fuses them side by side.

What already works:
- With `async func` in the WIT copies and a 60-line `no_std` shim (Mutex/OnceLock, allocator, panic
  handler), wohl's **unmodified** glue builds into valid P3 components with **no WASI imports**. Only
  ten canonical built-ins remain (`context.get/set`, `task.return`, `task.cancel`, `waitable-set.*`).
- `meld fuse --memory multi` fuses all three (3 memories). `--memory shared` works for one at a time.
- synth `main` compiles the fused 3-memory module to a relocatable Thumb-2 object (157 KB `.text`).

What is missing, in the order I would tackle it:

| # | Gap | Owner | Issue |
|---|-----|-------|-------|
| 1 | synth 0.91.0 can't compile the async state machines (#929 → #1102); `main` can | synth | [synth#1785](https://github.com/pulseengine/synth/issues/1785), fix planned for v0.92 |
| 2 | wohl's WIT functions lack `async`, so current tooling rejects the components; the glue is `std` and pulls in 14 WASI interfaces | wohl | none (not filed) |
| 3 | `--memory shared` is refused for two or more P3 components, because their built-ins are per instance; only `--memory multi` works | meld | [meld#665](https://github.com/pulseengine/meld/issues/665) (closed as a deliberate refusal) |
| 4 | `task.return` for `list<record>` and `waitable-set.poll` are only reached through wit-component's shim table; synth emits no symbol for them, silently | meld or synth | [synth#1786](https://github.com/pulseengine/synth/issues/1786) plan item; meld-side devirtualisation not filed |
| 5 | The fused import map names task-return built-ins `[task-return]N` and drops which export and result type they belong to | meld | not filed (`resolver.rs:2123`) |
| 6 | No runtime for the async built-ins on the MCU; kiln-builtins are stubs, kiln-async isn't linked | firmware / kiln | [kiln#317](https://github.com/pulseengine/kiln/issues/317) |
| 7 | synth `main` refuses six functions of the inlined 3-memory module (SC-5 branch-target gate) | synth | not filed (new) |
| 8 | meld's address rebasing rejects inlined builds (`MisalignedReloc`) | meld | related to [meld#351](https://github.com/pulseengine/meld/issues/351) |

Gaps 7 and 8 only show up with the `-inline-threshold=5000` workaround for synth#929; with synth
`main` that workaround can go.

```mermaid
flowchart TD
    S[synth main / v0.92] --> F[fused 3-memory module compiles]
    W[wohl: async WIT + no_std glue] --> F
    M[meld --memory multi] --> F
    F --> T{table-reached built-ins linkable?}
    D[meld: devirtualise shim table] --> T
    I[synth#1786: symbols for table slots] --> T
    T --> R[firmware shim: context, task-return, trap on waitables]
    N[meld: export name for task-return in import map] --> R
    R --> P[wohl P3 on the board, no awaits]
    P --> K[kiln-async / gust executor for components that really await]
```

### A minimal runtime is enough for wohl

wohl's async exports never await. A call `rc = [async-lift]fn(args)` calls `task.return` before it
returns and then returns 0 (exit). So the firmware only needs, per component instance:
- `[context-get-0]`/`[context-set-0]`: one `u32` slot;
- `[task-return]N`: copy the flat result out (for `list<alert>` a pointer and length into that
  component's memory);
- `[waitable-set-*]`, `[task-cancel]`: trap; and assert `rc == 0` after the call.

These are ordinary symbols with the import field names, which Rust can define with `#[export_name]`.
A component that really suspends needs the callback loop and waitable sets, i.e. kiln-async (kiln#317)
or Gale's executor.

### Co-development steps

Status (2026-12-08): steps 1–3 and 5 are done. wohl's components run on the board (firmware
feature `p3`, 105 753 cycles per temperature reading, 7.6x native, 0 mismatches against the native
reference) and on the host (`crates/difftest/tests/p3.rs`, against Wasmtime).

Step 4 turned out not to be needed for the firmware: on synth's relocatable path the embedder fills
the funcref tables at `R11 + 0` anyway (synth emits no table contents), so `build_p3.rs` puts the
firmware's own function for `[task-return]11` etc. into those slots. Resolving the table in meld
(meld#757) would still remove the tables and their overlap with memory 0.

What the firmware learned along the way:
- The table region (60 code pointers + 60 type ids = 480 bytes) sits at the bottom of memory 0,
  i.e. at the far end of that component's shadow stack (stack-first). The firmware checks after
  the benchmark that it is intact.
- `task.return` has to copy the result out during the call: the guest frees its list right after.
  The caller tells the runtime which WIT type to expect, since the import map doesn't (meld#756).
- Memories 1..n come as 64 KiB PROGBITS sections; they are renamed into `.sdram.*` so they don't
  cost flash. Custom page sizes per memory would let them fit into internal RAM.
Issues filed: meld#756 (task-return names), meld#757 (resolve the fixup table), wohl#140 (WIT and
std glue).

1. Switch `tools/bin/synth` to `main` (or v0.92 when released) and drop `-inline-threshold=5000`.
2. Vendor a `no_std` copy of wohl's glue with `async func` WIT under `components/p3-*`, and report the
   WIT/std findings to wohl.
3. Pipeline variant `MODULE=p3`: `meld fuse --memory multi`; the firmware places synth's extra
   memory sections and sets R11 for memory 0.
4. Verify gap 4 by hand (replace the constant-index `call_indirect` in the shim functions with direct
   calls), then propose the devirtualisation to meld, or wait for synth#1786.
5. Firmware shim for the built-ins, generated from `meld --emit-import-map`; difftest against
   Wasmtime, which runs the same P3 components natively.
6. Upstream repros: synth SC-5 (inlined multi-memory), meld task-return names in the import map.

## Raw findings: running wohl's real P3 components through meld + synth on an MCU

Date of experiments: 2026-12-08 (host tools: meld 0.76.0 and synth 0.91.0 release binaries from `tools/bin`,
wasm-tools 1.263, rustc nightly 1.102, wit-bindgen 0.63 / 0.51). Everything below was run for this report unless
marked **(not verified)**. Scratch dir with all artifacts: `/tmp/claude-1000/s/132405821898/scratchpad/p3`
(`ws/` std builds, `ws2/` no_std glue, `comp*/` components, `fused*/`, `f3*/` fused modules, `synth_out/` objects,
`synth_target/` synth built from `~/extsrc/synth` main `c840aef4` = v0.91.0 + 41 commits). No checkout under
`~/extsrc` or `~/src` was modified.

### 0. Summary (what blocks what)

| # | Gap | Where | Blocks | Existing issue |
|---|-----|-------|--------|----------------|
| 1 | wohl WIT functions are not `async func`, but the glue is `async fn` (needs a wit-bindgen `async: true` option that wit-bindgen 0.63 removed; built with 0.51 the component is **invalid** under wasm-tools 1.263) | wohl `crates/*/wit/*.wit`, `crates/*/src/wasm_component.rs` | building with current tooling at all | wohl #99 is related (WIT lags engine); no issue for the async keyword **(not found)** |
| 2 | wohl glue is `std` (Mutex/OnceLock/Vec/String): pulls 14 WASI 0.2 (or 14 WASI 0.3) imports + start/`_initialize`, ~90-150 KB per component | wohl `wasm_component.rs`; wohl CLAUDE.md says "no_std, no alloc" but that is only the engine crate | any MCU use | none |
| 3 | meld refuses `--memory shared` for >= 2 P3 components (built-ins are per instance); only `--memory multi` works, giving N linear memories | meld `meld-core/src/lib.rs:1661` | single-memory R11 model of the current firmware | meld #665 (closed by making it a refusal) |
| 4 | meld `--memory shared --address-rebase/--share-stack` rejects an otherwise normal component built with larger inlining (`MisalignedReloc`, "stale reloc") | meld `address_strategy.rs:142`, `reloc.rs:570` | pipeline flags + `-inline-threshold=5000` workaround for synth #929 | meld #351 (open, related), wasm-tools#3 referenced by error text; root cause here **not determined** |
| 5 | Fused module still imports P3 built-ins (`context-get/set`, `task-return`, `task-cancel`, `waitable-set-*`, `waitable-join`) -> the MCU needs a runtime for them; fused names lose the export they belong to (`[task-return]8`) and the import map does not carry the result type | meld `resolver.rs:2123`, `--emit-import-map` | calling any export | kiln #317, kiln #620/#621, synth #1786, meld #692 |
| 6 | synth (0.91 and main): wit-component's shim module routes `task.return` and `waitable-set.poll` through a funcref table (`call_indirect`); a table-reached built-in import gets no symbol | synth docs `embedder-abi-relocatable-arm.md:511-513` | task-return of any `list<record>` result | synth #1786 "Next in synth" item 3 (planned) |
| 7 | synth 0.91 release: #929 (i64 arg in register pair) declines the async state-machine function -> #1102 refusal -> no object. Fixed on synth main (verified) | synth `--help`/#1785 | release binary use | synth #1785 (open, "fix for v0.92"), #929 closed as decline |
| 8 | synth main: 3 fused memories + inlined build -> `SC-5 branch-target gate` declines 6 functions incl. callbacks -> #952 | synth main, backend arm | multi-memory fused P3 modules from the inlined build | none found (new) |
| 9 | No runtime on the MCU for the async ABI: callback-code loop, task.return capture (incl. `list<record>` via linear memory + `cabi_realloc`), waitable sets. kiln-builtins has stubs; kiln-async has the no_std scheduler but "nothing links it" | kiln `kiln-builtins/src/lib.rs`, `kiln-async/src/intrinsics.rs` | everything beyond a trivial smoke call | kiln #317 (open), #230/#232/#233 (closed, kiln-async), #620, #621 |

Good news: with a no_std build of wohl's unmodified `wasm_component.rs` plus a 60-line shim, all three components
(temp, door, alert) build as valid P3 components with **zero WASI imports** (only 10 canonical built-ins), fuse with
meld (`--memory multi`, any of them; `--memory shared` for each single one), and synth **main** compiles the fused
multi-memory module (non-inlined build) to a Thumb-2 relocatable object with exit 0.

### 1. What wohl actually has

Checkout `~/extsrc/wohl` (also `~/extsrc/relay`, referenced by `../relay/crates/*` path deps in the workspace `Cargo.toml`).

Two families of WIT, only one is implemented:

1. `wit/components/*/component.wit` (temperature-monitor, door-watch, water-leak, air-quality, power-meter, alert-dispatcher)
   and `wit/worlds/wohl.wit`: the **design-level stream pipeline** (`export monitor: func(readings: stream<temperature>, config: stream<table-update>) -> stream<alert>`,
   imports `pulseengine:relay-events/events`, `relay-time` ...). Not buildable: top-level `use pulseengine:wohl-sensors/sensors.{temperature};`
   after the world fails to parse:
   ```
   error: failed to parse package: wit/components/temperature-monitor: expected ';', found '.'
        --> wit/components/temperature-monitor/component.wit:20:37
   ```
   No Rust implementation exists for these. `wit/worlds/wohl.wit` (`wohl-full`, `wohl-minimal`) only imports interfaces; there is no composition
   (no wac file, no hub component, no gateway component). `crates/wohl-hub` is a std **native** binary (serde/toml/stdin), not a component.
2. `crates/wohl-{temp,door,alert,leak,air,power}/wit/*.wit` + `src/wasm_component.rs`: request/response style, built by Bazel only
   (`BUILD.bazel`: `rust_wasm_component_bindgen(... wasi_version = "p3", profiles = ["release"])`, deps `//:wohl-*-engine`). This is the "real" component set.
   `wohl-matter-core` is a separate spike.

WIT of the real ones (all `export <iface>;` worlds, no imports declared):

```
temperature: enum temp-alert-type; record temp-alert{zone-id:u32, alert-type, value:s32, threshold:s32, time:u64};
  init: func() -> result<_, string>; register-zone: func(zone-id:u32, freeze:s32, overheat:s32, rate:s32) -> bool;
  process-reading: func(zone-id:u32, value:s32, time:u64) -> list<temp-alert>;
door-watch: record door-alert{contact-id,zone-id,alert-type,open-duration-sec:u64,time:u64};
  init; register-contact(contact-id, zone-id, max-open-sec:u32, night-start-hour:u8, night-end-hour:u8) -> bool;
  process-event(contact-id:u32, open:bool, time:u64) -> list<door-alert>; check-timeouts(current-time:u64) -> list<door-alert>;
alert: enum dispatch-action; record dispatch-result{action, queue-depth:u32};
  init; process-alert(zone-id:u32, alert-type:u8, time:u64) -> dispatch-result; clear-expired(current-time:u64);
```

So the only canonical-ABI complexity is `list<record>` results (heap via `cabi_realloc`) and `result<_, string>` from `init` (string in the error arm).
No streams/futures/resources/WASI in the WIT. The doc comments say "P3 async: all functions are async fn" but **the WIT has no `async` keyword**
(see gap 1). Alert dispatcher: no `subscribe` (wohl #99, open).

Glue (`crates/wohl-temp/src/wasm_component.rs`): `use wohl_temp::engine;` (the no_std plain crate), `static TABLE: OnceLock<Mutex<engine::TemperatureMonitor>>`
(`std::sync`), `Vec<WitAlert>` results, `#[cfg(target_arch = "wasm32")] async fn ...` implementing `Guest`, `wohl_temp_bindings::export!(Component with_types_in wohl_temp_bindings)`.
Engines: `crates/wohl-*/plain/src/lib.rs` is `#![no_std]`, deps `relay-lc` / `relay-to` (path `../relay`).

Existing wohl statements about targets: CLAUDE.md "Hub (Raspberry Pi/Kiln or STM32H7/Gale)", `docs/releases/v0.8.0-plan.md` bet 4: a renode lane
for a synth-built armv6-m door image (depends on "synth's armv6-m lane plus its dissolve fix"). `crates/wohl-fw-door-bench` is a native-Rust STM32G0 firmware, not wasm.

### 2. Building

Bazel (`bazel`, `bazelisk`, `../rules_wasm_component`) is not installed; `~/extsrc/rules_wasm_component` does not exist -> **Bazel route not tried**.
`MODULE.bazel.lock` pins `wit-bindgen-0.46.0` for the rules **(inferred from the lock file, not verified)**.

Cargo route: scratch workspace whose crates `include!` wohl's unmodified `wasm_component.rs` and generate the bindings module `wohl_<x>_bindings`
with `wit_bindgen::generate!` over the wohl WIT directory. Files: `ws/{temp,door,alert}/src/lib.rs`.

### 2.1 as-is (WIT unmodified)

```
wit_bindgen = 0.63:  error: the `async` option has been removed: functions that are `async` in WIT get async bindings by default, and `sync` opts them out
                     (with `async: true` removed -> trait is sync, wohl's `async fn` impls then mismatch)
wit_bindgen = 0.51, generate!({..., async: true}), cargo +nightly build --release --target wasm32-wasip2   -> builds (84-110 KB per component)
  $ wasm-tools component wit temp.wasm
  error: the `async` canonical option requires an async function type (at offset 0x149e1)
  $ wasm-tools validate --features all temp.wasm  -> same error   (also for the wasm32-wasip3 build, offset 0x195ba)
```
Interpretation: wohl's components are only valid with a wasm-tools older than the check "canon async requires an async func type" (Bazel's pinned
wasm-tools / wit-bindgen 0.46). With current tooling they are invalid. Fix on wohl's side: mark the WIT functions `async func` (which is what the
doc comments claim) and drop the `async: true` option (wit-bindgen >= 0.5x). Verified: copying the WIT to `ws/wit-*` with `s/: func(/: async func(/`
and using wit-bindgen 0.63 default features builds and validates unchanged `wasm_component.rs` (interface then shows `init: async func() -> result<_, string>;`).

### 2.2 std glue (what wohl ships), patched WIT

`cargo +nightly build --release --target wasm32-wasip2` (also `wasm32-wasip3`; `--offline`). Sizes: temp 91574 / door 89697 / alert 84809 B (wasip2);
temp 109913 / door 102824 / alert 98592 B (wasip3). `Mutex`, `OnceLock`, `Vec`, `String` (std), allocator = Rust std dlmalloc on wasi-libc.

Imports of the **component** (wasip2 build): `wasi:io/{poll,error,streams}@0.2.12`, `wasi:clocks/monotonic-clock@0.2.12`,
`wasi:cli/{stdout,stderr,stdin,environment,exit,terminal-*}@0.2.12` (14 interfaces). wasip3 build: `wasi:cli/{environment,exit,types,stdin,stdout,stderr,terminal-*}@0.3.0`,
`wasi:clocks/{types,monotonic-clock,system-clock}@0.3.0`, and the core module even imports `wasi:filesystem/types@0.3.0` stream helpers plus `env::__wasm_{get,set}_tls_base`,
`__wasm_{get,set}_stack_pointer` (wasip3 core module is built with the thread/TLS toolchain). All of this is std pulling in stdio/exit/env code that wohl never calls.

Canonical built-ins in the core module (wasip2, no_std too): `context.get 0`, `context.set 0`, `task.cancel`, `task.return` x3 (`result bool`, `result string-error`,
`result list<alert>`), `waitable-set.new/join/drop/poll`. wasip3 std build additionally: `stream.new/drop-readable/...`, `future.drop-readable`, `subtask.cancel/drop`,
`waitable-set.wait` (from std's wasi stdio streams, not from wohl).
Exports: `[async-lift]<iface>#<fn>` + `[callback][async-lift]<iface>#<fn>` per function (callback-mode async lift), `cabi_realloc`, `memory`.

### 2.3 no_std glue (gap-2 workaround, verified)

`ws2/`: each crate is `#![no_std]`, `extern crate alloc; use alloc::{vec::Vec, string::String};`,
`mod std { pub mod sync { pub use p3_shim::{Mutex, OnceLock}; } }` so wohl's **unmodified** `use std::sync::{Mutex, OnceLock};` resolves, then
`include!(".../wasm_component.rs")`. `p3_shim` (`ws2/shim/src/lib.rs`, ~60 lines): UnsafeCell-based Mutex/OnceLock (single-threaded), `linked_list_allocator`
heap in an 8 KiB static as `#[global_allocator]` (a bump/refusing allocator is not enough: the async runtime and `Vec<alert>` results allocate and free), `panic_handler = unreachable`.
Real fix for wohl: swap `Mutex<OnceLock>` for a no_std cell and use a feature-gated allocator; the verified engines already are no_std.

RUSTFLAGS mirror this repo's `.cargo/config.toml` (`--stack-first --export=__heap_base --emit-relocs -zstack-size=16384 --initial-memory=65536 --max-memory=65536 -C relocation-model=static -C link-self-contained=no`);
for std builds `link-self-contained=no` fails (`rust-lld: error: unable to find library -lc`), so it is omitted there.

Result (`comp*`): temp 58033 / door 51323 / alert 46035 B (non-inlined), valid, `wasm-tools component wit` shows only the world export, **no WASI imports**.
Core imports are exactly: `$root::[context-get-0]`, `[context-set-0]`, `[export]$root::[task-cancel]`, `[export]<iface>::[task-return]<fn>` (x3 or x4), `$root::[waitable-set-new]`, `[waitable-join]`,
`[waitable-set-drop]`, `[waitable-set-poll]`, plus wit-component's `shim` table (`$imports`, 3-4 funcref slots) and `actual::N` fixup imports (resolved at instantiation inside the component).

### 3. meld

Command forms are those from `scripts/pipeline.sh`. No composition is needed: the three components do not import each other. `wac plug` has nothing to plug;
meld accepts several unrelated components as inputs.

| input | command | result |
|-------|---------|--------|
| std wasip2 temp, defaults of this repo's pipeline | `meld fuse --memory shared --share-stack --memory-page-size 1 --exports world` | `WARN memory strategy: shared memory + address rebasing, but these components carry NO relocation metadata`, `WARN --pack-rebase: ... no immutable-const __heap_base marker`, then `Error: Fusion failed / memory strategy not supported: --share-stack: component 0 module 0 cannot be compacted (no immutable-const __heap_base marker ...)` |
| std wasip3 temp, built with the flags of this repo | same | same `--share-stack ... cannot be compacted` error (wasip3 module has no usable `__heap_base`) **(cause not examined)** |
| std wasip2 temp built with `--export=__heap_base --emit-relocs` | same | `Error: component 'temp.wasm' module 0: relocation site at code offset 0 (reloc.CODE) does not land on a rebasable address immediate -- the relocation metadata is stale relative to the emitted code ... (see pulseengine/wasm-tools#3 and meld#351)` |
| any std variant | `--memory multi --exports world` | OK, "Fusion complete", validates. Fused output still imports 28-32 WASI functions (`wasi:io/*`, `wasi:cli/*`, `subscribe-duration`) + P3 built-ins, and exports `_initialize` (std wasip2) |
| no_std temp (non-inlined build) | `--memory shared --share-stack --memory-page-size 1 --exports world --reproducible --explain --stats --emit-import-map` | **OK**: 58033 -> 37292 B, one `(memory 34352 34352 (pagesize 1))`, 60 functions, `Boundary strategies: (no fused cross-component calls)`, validates (`--features all,custom-page-sizes`). Also OK for door and alert alone |
| no_std temp rebuilt with `-C llvm-args=-inline-threshold=5000` (needed for synth 0.91, see 4) | same | `relocation site at code offset 6 (reloc.CODE) does not land on a rebasable address immediate`; also with `-C target-cpu=mvp` (offset 0), `--no-relax`, plain `opt-level=2` (offset 6). meld error source `meld-core/src/address_strategy.rs:142` (check `reloc.rs:570 first_misaligned_code_reloc`). This repo's real pipeline avoids it using `-Zbuild-std ... compiler-builtins-mem` + `target-cpu=mvp` (not replicated here); root cause **not determined**. My throwaway parser of the reloc section was wrong, no conclusion |
| no_std temp+door+alert | `--memory shared --share-stack ...` | `Error: ... memory strategy not supported: 3 components use P3 built-ins, which are per component instance: 'temp.wasm' (ContextGet), 'door.wasm' (ContextGet), 'alert.wasm' (ContextGet). --memory shared would merge same-named built-ins of different components into one import that a host cannot attribute (#665). Use --memory multi` (source `meld-core/src/lib.rs:1661`). Same for any 2 of them |
| no_std temp+door+alert | `--memory multi --exports world --explain --stats --emit-import-map --emit-manifest` | OK: 155391 -> 93423 B, 3 memories (1 page each), 183 functions, validates; warning "--memory multi produces a multi-memory module ... no single-address-space (MCU) lowering" |

Residual imports of the fused no_std module (per component, suffixed `$2`, `$4` for the others under multi): `$root::[context-get-0]`, `[context-set-0]`,
`[export]$root::[task-cancel]`, `[waitable-set-new]`, `[waitable-join]`, `[waitable-set-drop]`, `[waitable-set-poll]`, `[task-return]N` x3-4 (`N` is the core func index of the
`canon task.return` in the source component: `[task-return]8` `(i32)` = bool result, `[task-return]11` `(i32 i32 i32)` = result<_,string>, `[task-return]12` `(i32 i32)` = list<alert> (ptr,len)).
Exports with `--exports world`: `[async-lift]pulseengine:wohl-temperature/temperature@0.1.0#process-reading` etc. (async lifts keep that name by design, `meld-core/src/world_exports.rs:547`),
`[callback][async-lift]...` (all share one function for a component), `memory` / `memory$0` / `memory$2` (one per component under multi). `meld ... --emit-import-map` JSON:
every import `"kind": "p3-builtin"` with `builtin.kind` in {context-get, context-set, task-cancel, task-return, waitable-set-poll...}, `component`, and `memory` (`{export,index}`) for those that read memory.
**Missing in the map: which exported function a `[task-return]N` belongs to** and the result type (only the core signature tells it); the original name
`[export]<iface>::[task-return]init` is dropped by `meld-core/src/resolver.rs:2123` (`format!("[task-return]{}", core_func_idx)`). A runtime must otherwise guess from `(i32)`/`(i32 i32 i32)`/`(i32 i32)`.

Other meld gaps seen on the way (not blocking an MCU demo, FYI for P3 work): `meld ... --exports world` still exports internal-looking `[callback][async-lift]` names; `--component` for P3 input is
meld #549 (open); async cross-component calls: meld #548 / ADR-10 (not exercised, wohl components do not call each other).

Docs: `~/extsrc/meld/safety/adr/ADR-10-p3-async-edges.md` (resolved 2026-11-05): "meld = data (edge table `pulseengine:async-edges` + copy adapters), kiln-async = control (tasks, subtasks, waitables),
gale = time, wake and isolation". It also states the synth consumer: "synth-compiled code calls fixed `__p3_*` symbols" and kiln-builtins "receives a dispatch table at init". Not needed for wohl as written
(no cross-component async calls, no streams), but will be needed for the stream-based `wit/components/*` design.

### 4. synth

Command: `synth compile <fused.wasm> --target cortex-m4f --relocatable --all-exports --embedder-data-init --embedder-global-init --safety-bounds software -o X.o`.

| input | synth 0.91.0 release | synth main (c840aef4, built to `synth_target/`) |
|-------|----------------------|--------------------------------------------------|
| no_std temp, shared, **non-inlined** | `warning: skipping function 'func_34': ... Synthesis failed: #929: call arg 1 is 64-bit and would be passed in a register; AAPCS requires an even-aligned register PAIR and synth marshals only one 32-bit register per argument ...` then `Error: #1102/RQ-62-TABLEDANGLE: 1 funcref-table slot(s) name function(s) this compile DECLINED (slot 11 -> function 34), and a retained function dispatches through the table (call_indirect) ...`, no object | compiles, exit 0, `.text` 49548 B (temp), 46464 (door), 39412 (alert) |
| no_std temp/door/alert, `--memory multi` single comp, **inlined** (`-inline-threshold=5000`) | compiles, no warnings: temp 146513 B object (`.text` 141956), door 163211, alert 123571 | **(not run on main)** |
| no_std 3 comps, `--memory multi`, non-inlined | same #929/#1102 failure (`func_178`) | compiles, exit 0, 183 functions, `.text` 157144 B, two `.synth.wasm_mem_{1,2}` 64 KiB sections, region table (`__synth_mem_count=3`, `__synth_mem_base_k`, `__synth_mem_size_k`) |
| no_std 3 comps, `--memory multi`, **inlined** | **(not run)** | `warning: skipping function 'func_77' ... SC-5 branch-target gate: branch at byte offset 0x2e96 targets 0x2e9a, which is not an instruction boundary (instruction-start set violation ... #740/#930 class). Refusing to emit a miscompiled object.` (6 of 121 functions: func_77/78/119/120 and the `[callback][async-lift]...#register-zone/#register-contact` exports), then `Error: #952: 2 of 13 requested export(s) were skipped`. Single-memory inlined builds (which succeed on 0.91) are not affected; the failing functions use `memory.copy 2 2` / `i64.store 2` on non-default memory (**hypothesis**, not isolated) |
| std wasip2/wasip3 temp, `--memory multi` | `Error: module declares a start function (function index 44), but no synth backend invokes it ... (#1046)`; with `--embedder-runs-start` (main): `register exhaustion: no free callee-saved register to hold a call result while reloading a preserved param` (func_37, func_145 -> #1102 error; wasip3: 5 functions skipped incl. `unsupported operator MemoryInit { data_index: 2, mem: 0 }`) | |

Objects (`--relocatable`) call imports as `bl <bare field name>`: undefined symbols for the no_std 3-comp object (main) are `[context-get-0]`, `[context-get-0]$2`, `[context-get-0]$4`,
`[context-set-0]*`, `[task-cancel]*`, `[waitable-join]*`, `[waitable-set-drop]*`, `[waitable-set-new]*`, `[task-return]8`, `[task-return]10`, `[task-return]8$4`. Notably **absent**: `[task-return]11/12/13/14`,
`[waitable-set-poll]*`: they are only reachable through the wit-component shim's funcref table (`(elem (table 0) func 7 8 9)` where 7..9 are imports) and
synth documents: "A table-reached built-in import (one that sits only in a funcref slot) still gets no symbol" (`~/extsrc/synth/docs/embedder-abi-relocatable-arm.md:511-513`). No error/warning is printed;
the slot would be unpopulated. This is exactly what an async export returning `list<alert>` needs (`task.return (result list<alert>)`), so no real result could be delivered today.
Two ways out: (i) meld devirtualises wit-component's fixup/shim table when fusing (every `call_indirect` through the 3-4-slot `$imports` table has a constant index and the elem segment is static)
-> direct `call $import` -> ordinary symbol (not implemented; meld #558 touched the shim handling for stream/future only), (ii) synth emits symbols/trampolines for table-reached imports (its own planned item).

Code size (non-inlined, per component, synth main): ~40-50 KB `.text` vs 19.9 KB for all four hand-written scalar components in README.md. Likely contributors: wit-bindgen async runtime
(task/waitable bookkeeping), alloc + `linked_list_allocator`, `Vec`/panic paths, i64/byte-loop `memory.copy` (synth #1828 open). **Not analysed.**

synth source for P3: `crates/synth-core/src/async_intrinsics.rs` (gate for the legacy `pulseengine:async` namespace, #80; error text from synth #1786); newer `P3-BUILTINS` work on main:
`pulseengine:async-edges` carried into the object (`__synth_async_edges`, `__synth_async_edge_fns`, `docs/embedder-abi-relocatable-arm.md:437+`, `crates/synth-cli/tests/async_edges_1786.rs`),
`--embedder-runs-start` (`__synth_start`), `--local-export NAME` (#1726/#1823, needed because every wit-bindgen core exports `cabi_realloc` and co-linking objects collide; with the 3-in-1 fused module not needed).
"No synth output runs the async protocol (no scheduler, no subtask or waitable table), and the stream/future built-ins are still ordinary imports bound by field name."

### 5. Issue map (read-only `gh issue` queries)

meld (pulseengine/meld):
- #665 (closed): `--memory shared` merges P3 built-ins of different components -> now a hard refusal. For an MCU single address space this is the open design question. #427 (closed) `--domain` groups fusion domains; requires `--memory shared`.
- #755 (open): `--memory shared --address-rebase/--pack-rebase` leaves each component's `__stack_pointer` unrebased (already documented in this repo's `docs/upstream/meld-stack-pointer-not-rebased.md`). #565 (open): wasip3 inputs bypass `__wasm_task_hook`, context slot 0 stack pointer never set.
- #351 (open) / #339 (open): reloc coverage for rebasing; error text of gap 4.
- #491 (open): async adapters and the task-return shim take a per-component default memory instead of the lift/lower's memory (`list<alert>` result under multi memory: relevant); #489 (open): realloc option resolves to the wrong function; #514 (open): adapter copies call realloc with alignment 1.
- #548 (open, ADR-10 step 3), #692 (open, type-entry layout), #666/#726 (stream/future handle transfer, `--handle-table`), #547 (open parser feature set), #549 (open `--component` for P3), #555 (open sync->async trampoline: outdated waitable-set-poll ABI, writes at address 0).
- #299 (closed), #461 (closed), #463 (closed) earlier shared-memory/wac-composed P3 blockers.

synth (pulseengine/synth):
- #1786 (open): "Fused P3 module with pulseengine:async::* intrinsics is declined; what is the path to run stream-based components on a Cortex-M?" -> maintainer plan (comment 2026-12-04): increments I0/I1 done (dead legacy imports ok, `--embedder-runs-start`), I4 async-edges carried; next: descriptor section for built-ins, "symbols for built-ins that are reached through the function table", per-type copy adapters after meld #692. Runtime = "your no_std runtime provides the built-ins as ordinary linked symbols under their exact import names".
- #1785 (open): #929 i64-arg register pairs; fix targeted for v0.92 (verified working for our module on main). #929 (closed as a decline).
- #80 (closed, "backlog"): original P3 intrinsic lowering tracking. #1102 (closed) / #952: refusal logic seen in our errors.
- #1145 (open): multi-memory phase 2 (MPU isolation); #406/#1622/#1673 (closed): multi-memory lowering; confirmed `--relocatable -t cortex-m*` supports N memories, a self-contained image refuses two memories (maintainer comment on #1786).
- #1441 (open): backends do not read the declared page size, `(pagesize 1)` costs 64 KiB (`__synth_mem_size_0`), refused/ignored in places (#1315/#1339 closed). Relevant to `--memory-page-size 1` use; this repo already pipes it.
- #1726 (open, but `--local-export` landed in #1823): `cabi_realloc` collisions.
- #1828 (open): memory.copy/fill byte loops.
- No issue found for the SC-5 failure with inlined 3-memory modules (gap 8) or for the table-reached built-in beyond the #1786 comment.

kiln (pulseengine/kiln):
- #317 (open): "kiln-async v0.4.0: end-to-end run of a synth-lowered async core module" — exactly this scenario; lists the open work: synth lowering to kiln-async ABI, a `kiln-async-ffi` C-ABI crate (kiln-async is `#![forbid(unsafe_code)]`).
- #230, #232, #233 (closed): P3 async runtime in kiln-async backed by Gale (stream/future/task intrinsics, callback lifting single-stack, waitable sets + backpressure).
- #620 (open): `[thread-*]` built-ins; #621 (open): meld lowers streams/futures to `pulseengine:async` imports kiln does not implement; #625 (open): `subscribe-duration` missing (std wasip2 variant would hit it); #744 (open): `__meld_dispatch_import` returns 0 for every import; #633 (open): kiln-foundation does not build for thumbv7em (AtomicU64).
- kiln-builtins (`kiln-builtins/src/lib.rs`): `__p3_context_get() -> u32`, `__p3_context_set(u32)`, `__p3_task_return(value: u32)` (one scalar only), `__p3_waitable_set_new()`; `waitable-set-poll/drop/join` and `task-cancel` explicitly **refuse** ("not implemented"). Field names `[task-return]N` need alias symbols (synth docs say: "a provider whose functions are not named like the fields ... exports an alias per field").

wohl (pulseengine/wohl): #99 (open) alert WIT lags engine; nothing about async keyword, no_std glue, or an MCU/P3 lane except plan doc (renode door lane, v0.8.0) and #89 (renode lane for composed air path). `wohl-hub`/gateway composition does not exist.

### 6. Distinguishing the gaps

(a) wohl component gaps (fixable by a no_std/embedded variant; all verified by workaround in `ws2/`):
- add `async` to the WIT functions (or keep sync WIT and write sync glue: then there are no task.return/callback exports, no waitable built-ins at all, only `cabi_realloc`; this is the cheapest MCU route and matches the current scalar facade, the "real P3" part is then only `list<record>`/`result<_,string>`);
- no_std glue: no `Mutex`/`OnceLock`/`Vec` from std (or `alloc` + a small allocator), `panic = abort`, no WASI imports;
- the stack-pipeline worlds (`wit/components/*`) are unparseable and have no implementation; no hub/gateway composition exists, so a composed demo must be authored (e.g. a wac `compose` of the three plus a wrapper, or just fuse the three side by side as done here).
- sizes: engine state lives on the stack (this repo's temp component needed 12 KiB stack); `-zstack-size=16384` worked for fusing, run-time stack use **not tested**.

(b) meld gaps:
1. `--memory shared` refused for >= 2 P3 components (#665). To keep this repo's single-memory model (R11 base) with several async components, meld needs either per-instance built-in naming that survives merging (so `$2`/`$4` suffixes work as today under multi, but with shared memory + rebase), or a decision that MCU async uses multi-memory (synth supports N memories relocatably, MPU region per memory #1145).
2. Fused `[task-return]N` / `[async-lift]` association: add the export name (or result type) to `--emit-import-map` / `--emit-manifest` for task-return imports.
3. Devirtualise wit-component's `$imports` shim table after fusion (fixup constant-index `call_indirect` -> direct call) so built-ins are plain imports: removes gap 6 without waiting on synth.
4. `MisalignedReloc` on inlined builds, reproduce and find who drifts (producer = wasm-component-ld/wasm-ld `-O2 --emit-relocs`?). Needed for `--share-stack`.
5. `meld ... --exports world` retains `[callback][async-lift]` names for every function (all map to the same callback function); fine, but a driver must know the protocol.

(c) synth gaps:
1. Release 0.91.0 cannot compile the module (#929 -> #1102); main can. Need v0.92 or a build from main (the user's `tools/bin/synth` should be updated).
2. Table-reached built-in imports have no symbol (documented limitation, planned).
3. SC-5 branch-target failure on inlined multi-memory module (new, needs a minimal reproducer; I have the module: `p3/f3m/all.wasm` built from `p3/compi/{temp,door,alert}.wasm`).
4. Code size/speed (`memory.copy` byte loop #1828) and `list<record>` copies inside the engine (the glue copies results into a `Vec`, then the canonical ABI lowers them).
5. i64 params/results in AAPCS pairs also on call_indirect (`#1785` comment mentions "a call_indirect has no per-type width table") **(only read, not reproduced)**.
6. Self-contained images (`--cortex-m`) refuse >1 memory; this repo uses `--relocatable` already so fine.

(d) missing runtime pieces on the MCU (not provided by synth; "no synth output runs the async protocol"):
- Providers for `[context-get-0]`, `[context-set-0]` (per component instance, with `$2`/`$4` suffix names, i.e. 3 slots; wasip2 std variant uses slot 0), `[task-cancel]`, `[waitable-set-{new,join,drop,poll}]`, `[task-return]N` per export. Candidates: **kiln-builtins** (stubs; `task_return` takes one u32, poll/join/drop refuse) with **kiln-async** (no_std scheduler: waitable set, task, future, stream, error-context in `kiln-async/src/intrinsics.rs:11-41`, per ADR-10 "nothing links it yet"; needs FFI crate, kiln #317) or gale's `gust` executor ("MAX_TASKS = 8", `poll_round`, Gale = meld -> loom -> synth path, per ADR-10). Embassy is not mentioned anywhere in meld/synth/kiln docs for this; but a minimal Embassy-hosted shim is plausible because wohl's exports never await: **(my analysis, not verified)** a call is `rc = [async-lift]fn(args)`; wohl's implementations complete without suspending, so `rc` = EXIT (0) after the guest has already called `task.return`; the embedder only has to (1) set R9/R10/R11 for that component's memory (R11 per memory$k under multi), (2) provide `[task-return]N` that copies the flat result out (for `list<alert>`: `(ptr,len)` into that component's memory, element layout from the WIT: record of u32,u8-enum,s32,s32,u64 -> 32 bytes? alignment 8, **layout not verified**), (3) stubs for context get/set (a single u32 slot per instance, which the wit-bindgen runtime uses for the current task), and refuse poll/join/wait. If `rc != 0` (guest suspended) a callback loop with `waitable-set.poll` is required: not exercised by wohl.
- Heap management of lists returned to the host: the guest's `cabi_realloc` buffer is never freed unless the host calls `cabi_post_*` (not generated for async lifts; leak per call **(not verified)**).
- Time/wake: not needed for wohl (no awaits), needed for any `stream<T>` design (gale/gust).

### 7. Prioritized plan for a minimal real-P3 demo on the F429 (keeping this repo's pipeline shape)

Goal: wohl's WIT (`list<record>` results, async lift) fused and AoT-compiled, called from Embassy, still with no residual WASI.

1. **Use synth main (or v0.92)** instead of 0.91.0 (verified: #929 gone, 3-memory non-inlined fused module compiles). Remove the `-inline-threshold=5000` workaround from the wasm build flags (it is also what triggers the meld reloc error in gap 4 and the SC-5 gap 8 in my experiments).
2. **wohl-side (or a local fork of the glue) no_std build**: copy of `wasm_component.rs` + 60-line shim as in `p3/ws2` (+ `async func` in the WIT copies). Low effort, already working. Upstream follow-up: tell wohl (new issue, not filed): WIT is not async, tooling mismatch, glue is std.
3. **Pick the memory model**: easiest working path today is `meld fuse --memory multi` with the three components (3 memories, 64 KiB each in synth's region model; R11 = base of memory 0 only, memory k>0 through `__synth_wasm_data_k`/`__synth_mem_base_k` symbols, `--safety-bounds software` per memory). The firmware then must place `.synth.wasm_mem_1/2` and set per-call R9/R10/R11 for memory 0 only. To keep the single-memory design instead: (i) fuse **one** P3 component at a time with `--memory shared --share-stack` (works, verified for each) and link three objects each with its own R11 -> needs `synth --local-export cabi_realloc` etc. and per-component built-in symbol namespaces (all three import the same `[context-get-0]`, `[task-return]8` names: **name collision across objects**, so they must resolve to per-instance providers selected by R11/R9?) or (ii) change meld #665 behaviour. Recommend multi for the demo.
4. **Make table-reached built-ins linkable** (either meld devirtualisation of the shim table, or synth I3 of the #1786 plan). Without it `task.return(list<alert>)` and `waitable-set.poll` cannot be reached. Highest-value item for upstream co-development; meld-side seems smaller (post-fusion constant-index `call_indirect` -> `call`). **Verify first** by hand: `wasm-tools print`, replace `call_indirect` in the shim-called functions by direct calls to imports, re-run synth.
5. **Runtime shim in the firmware** (Rust no_std, linked as symbols with the exact field names via `#[export_name = "[task-return]10"]` or a `.S` alias, `$` and `[` are legal in ELF symbol names; synth's own docs warn about the `@`-in-asm hazard but Rust `export_name` avoids asm): `[context-get-0]`/`[context-set-0]` (+`$2`, `$4`) as one static u32 per instance; `[task-return]N` copying the result into a firmware-owned slot; `[waitable-*]`, `[task-cancel]` -> trap. Generate the symbol list from `--emit-import-map` (plus signatures from `wasm-tools`). A thin `call_async()` helper: set R9/R10/R11 for the instance, call `[async-lift]...`, assert `rc == 0` (EXIT).
6. **Then** swap in kiln-builtins/kiln-async (kiln #317) for the real protocol (needed once any component awaits or when stream-based worlds from `wit/components/*` become real). That is the point where Embassy vs gust/kiln-async executor becomes a design decision (kiln-async has fixed-capacity tables, no allocator, `forbid(unsafe_code)`, needs an FFI crate).
7. Upstream hygiene: meld minimal repro for gap 4 (inlined build), synth minimal repro for gap 8 (use `p3/f3m/all.wasm`), meld request to expose export/result-type for `[task-return]N` in the import map.

Not tried: Bazel build, `wac` composition (nothing to compose), `meld --component` output, `--domain`, `--handle-table`, running anything on kiln/wasmtime/the board, simulating the generated code, std builds under synth beyond the first errors.

### 8. Reproduction pointers

- WIT patch: `s/: func(/: async func(/` on `crates/wohl-*/wit/*.wit` copied to `p3/ws/wit-{temp,door,alert}`.
- no_std workspace: `p3/ws2/{Cargo.toml,shim,temp,door,alert}`; build (RUSTFLAGS above) `CARGO_TARGET_DIR=p3/target_ns cargo +nightly build --release --target wasm32-wasip2 --offline`.
- meld: `meld fuse --memory multi --exports world --emit-import-map out.json --emit-manifest -o all.wasm temp.wasm door.wasm alert.wasm`.
- synth main binary: `p3/synth_target/release/synth` (built with `CARGO_TARGET_DIR=... cargo +nightly build --release -p synth-cli` in `~/extsrc/synth`, fetched the kiln git dependency into `~/.cargo`).
- Inspect: `wasm-tools component wit X.wasm`, `wasm-tools print X.wasm | grep canon`, `llvm-nm -u synth_out/all.noinl.main.o`.

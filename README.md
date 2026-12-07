# wasm-embedded: verified wasm components, AoT-compiled onto a Cortex-M4F

This demo runs PulseEngine's **wohl** home monitors (temperature, door and alert dispatch) on an
**STM32F429I-DISC1** under **Embassy**. The monitors are compiled from Rust to WebAssembly, then
AoT-compiled to Thumb-2 by **synth**. No wasm runtime ships in the firmware: the module becomes
ordinary machine code inside the image, but keeps its sandbox (bounds-checked linear memory in its
own RAM region, no imports).

Two references run alongside it:
- the same Rust code compiled natively into the firmware;
- the *same* `monitors.wasm` interpreted by **wasmi**.

Every input goes to all three engines. The results are compared live (an on-target differential
test), and each call is timed with the DWT cycle counter.

```mermaid
flowchart LR
    subgraph wohl["wohl / relay (verified, no_std)"]
        E1[wohl-temp engine]
        E2[wohl-door engine]
        E3[wohl-alert engine]
    end
    E1 & E2 & E3 --> CORE[crates/monitors-core<br/>scalar facade]
    CORE --> WASM[crates/monitors-wasm<br/>wasm32 core module]
    WASM -->|synth compile<br/>--target cortex-m4f --relocatable| OBJ[build/monitors.o<br/>Thumb-2 ET_REL]
    OBJ -->|linked by rust-lld| FW[firmware/<br/>Embassy on STM32F429]
    CORE -->|rustc, native| FW
    WASM -->|include_bytes, wasmi interpreter| FW
    FW -->|synth_call trampoline<br/>R11/R10/R9| OBJ
```

## Layout

| Path | What |
|---|---|
| `crates/monitors-core` | `no_std` facade over wohl's verified engines. Integer-only API that returns alert bit masks. |
| `crates/monitors-wasm` | `monitors-core` as a wasm core module with exports `mon_init`, `mon_configure`, `mon_temp`, `mon_door` and `mon_tick`. |
| `firmware/` | Embassy app (separate workspace). `build.rs` links `build/monitors.o` and turns the module's data segments and globals into Rust constants. `src/synth_abi.rs` is the embedder side of synth's ABI. `src/interp.rs` runs the same module in wasmi. `src/display.rs` drives the LCD (ILI9341 + LTDC, double-buffered 8-bit palette, framebuffers in SDRAM via `src/sdram.rs`); `src/dashboard.rs` draws it. |
| `scripts/setup.sh` | Pinned meld/synth binaries (SHA-256 verified), Rust targets, probe-rs, `third_party/` links. |
| `scripts/pipeline.sh` | Builds the Rust wasm crate, then compiles the module to a Thumb-2 object with synth. `SAFETY=` selects synth's bounds checking, `BULK_MEMORY=1` the module variant (see below). |
| `third_party/{wohl,relay}` | Symlinks to the checkouts in `~/extsrc` (wohl uses `../relay` path dependencies). |

## Quick start

```sh
scripts/setup.sh                 # once
scripts/pipeline.sh              # wasm -> build/monitors.o
cd firmware && cargo run --release   # flash + defmt log via the on-board ST-LINK
```

On the board:

- The internal temperature sensor feeds the temperature monitor. Warm the chip with a finger to
  trigger `overheat` or `rapid-rise`.
- The blue USER button toggles the simulated door.
- The clock starts at 21:59:00, so one minute after reset an opened door triggers
  `door-opened-at-night`. A door left open for more than 10 s triggers `door-open-too-long`.
- The green LED is a heartbeat. The red LED means an alert was dispatched in the last 5 s.
- The LCD shows a live dashboard:
  - the clock, the temperature with a graph of the last ~2 minutes and the overheat threshold;
  - the door state, and the six alert indicators (lit for 10 s after an alert fires);
  - cycles per call for native, AoT-wasm and wasmi, the boot-benchmark ratios, the wasm and
    Thumb-2 code sizes, and the running differential-check count.

At boot the firmware runs 1000 recorded inputs through all three engines and logs the average
cycles per temperature call, plus any mismatches.

### Results (on hardware, 2026-12-07)

Average cycles per temperature reading over the 1000-input boot benchmark, at 168 MHz.
`--safety-bounds software` in all rows. All three engines agreed on every result.

| wasm module variant | native | AoT (synth) | wasmi |
|---|---|---|---|
| MVP, no bulk memory (default) | 14 716 | 48 681 (3.3x) | 174 854 (11.9x) |
| rustc defaults, 12 `memory.copy`/`fill` (`BULK_MEMORY=1`) | 14 716 | 51 175 (3.5x) | 58 793 (4.0x) |

The module variant is what moves the interpreter:

- **The workload is copy-heavy.** wohl's engines return result structs by value, so one
  temperature reading copies about 1.6 KB (96 + 768 + 768 bytes).
- **With bulk memory**, those copies are `memory.copy` instructions:
  - wasmi runs each one as a native `memmove`, so the interpreter barely pays for them;
  - synth 0.91 lowers them to a byte-at-a-time loop of about 7 instructions per byte.
- **The MVP variant** turns the copies into calls to compiler-builtins' word-wise `memcpy`, compiled
  into the module. wasmi then has to interpret that loop, while synth compiles it.
- **AoT stays about 3.3–3.5x native either way.** The cost is mostly synth's direct instruction
  selector, which `--relocatable` forces. It keeps most values on the stack and turns every
  comparison into 0/1 before branching on it. Bounds checks cost only about 2%: `SAFETY=none`
  measured 3.65x in the bulk-memory variant.
- **MVP is the default** because its code is the same work in both engines, with no host-native
  shortcut.

Memory: wasmi compiles the module eagerly at boot (about 6–8 M cycles) and then uses about 100 KB of
heap, including the instance's 64 KiB linear memory. The heap is in internal SRAM; the LCD
framebuffers moved to the board's SDRAM to make room.

### Board bring-up notes

- **SWD attach:** a plain attach fails on this board (`JtagNoDeviceConnected`), so the cargo
  runner always uses `--connect-under-reset`. The first flash over the factory firmware also needed
  `--speed 100`.
- **Clock:** the clock comes from HSI (16 MHz) through the PLL to 168 MHz. With HSE in bypass mode
  `HSERDY` never sets, because the ST-LINK MCO does not reach OSC_IN, and `embassy_stm32::init`
  hangs.
- **CCM section placement:** `memory.x` inserts the CCM section after `.got`, not after `.bss`.
  Inserting it after `.bss` moves `__ebss` into CCM, so the reset handler zeroes the whole address
  space and hits an imprecise BusFault before `main`.

## How the wasm module is embedded

synth's `--relocatable` output addresses everything relative to registers. R11 holds the
linear-memory base, R10 its size in bytes, and R9 the globals table. The embedder must set all
three; see `docs/embedder-abi-relocatable-arm.md` in synth.

- **Linear memory:** exactly one 64 KiB page, placed in the F429's CCM RAM (`memory.x`,
  `.wasm_linmem`). It is fully separate from the firmware's own RAM.
- **Initialisation:** `build.rs` parses `monitors.wasm` and emits its data segments and global
  initialisers. `WasmMonitors::reset()` applies them, which is the `--embedder-data-init` /
  `--embedder-global-init` contract.
- **Calls:** rustc cannot reserve R10/R11, so `synth_call` (in `src/synth_abi.rs`) saves the
  caller's R9–R11, loads the contract values, calls the export, and restores them. synth's ABI
  explicitly allows this per-call re-establishment. It is sound here because:
  - the module has no imports, so it never calls back into Rust;
  - Embassy is cooperative, so no task switch happens inside a call;
  - interrupt handlers preserve callee-saved registers.
- **Safety:** `SAFETY=software` (the default in `pipeline.sh`) emits an inline bounds check on
  every memory access. An out-of-bounds access traps (UDF) and lands in the `HardFault`
  handler, which logs the PC.

## Known gaps, and the workarounds used here

| Issue | Effect | Workaround |
|---|---|---|
| synth 0.91 declines internal calls passing an `i64` in an AAPCS register pair (synth #929). wohl/relay pass `u64` timestamps that way (`WatchpointTable::evaluate`, `AlertDispatcher::process_alert`). | `mon_temp` was skipped. | `-C llvm-args=-inline-threshold=5000` in `.cargo/config.toml` inlines those helpers, so the remaining calls are i32-only. |
| `synth verify-embedder` refuses any code that writes R9–R11. That check is stricter than the runtime contract, and ordinary Rust code saves and restores those registers. | Cannot be used on this firmware. | The soundness argument above. A real fix would need an LLVM `reserve-r10/r11` or a C-only embedder. |
| synth 0.91 lowers `memory.copy`/`memory.fill` to byte loops. | Slow bulk copies; with them, wasmi keeps up with AoT. | Default MVP build (`target-cpu=mvp`, `core` rebuilt with `-Zbuild-std`): copies become word-wise `memcpy` calls inside the module. Worth an upstream issue: lower to word copies or call a native `memmove`. |
| `--emit-stack-depth` declines for `mon_configure` and `mon_temp` (`unknown-sp-move`). | No proven stack bound for those two exports. | They run on the main stack, which has ample headroom. |

## Roadmap

1. **meld.** Split the facade into separate temp, door and alert components with scalar WIT
   interfaces, then fuse them with `meld fuse --memory shared --pack-rebase` before synth.
2. **Real wohl P3 components.** Use wohl's own `wasm_component.rs` worlds (async, `list<record>`
   results), run through meld and synth. Open points:
   - the canonical-ABI/P3 builtins (task return, realloc), which synth expects from
     `kiln-builtins` and which don't exist yet;
   - multi-result and `i64` marshalling (synth #929, #1450);
   - std/`Mutex` in the current component glue.

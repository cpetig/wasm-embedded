# wasm-embedded: verified wasm components, AoT-compiled onto a Cortex-M4F

This demo runs PulseEngine's **wohl** home monitors (temperature, door and alert dispatch) on an
**STM32F429I-DISC1** under **Embassy**. The monitors are four WebAssembly components written in Rust:
- `temp`, `door` and `alert` each wrap one of wohl's verified engines;
- `hub` imports the three and exports what the firmware calls.

**wac** composes them into one component, **meld** fuses that into one core module, and **synth**
AoT-compiles the module to Thumb-2. No wasm runtime ships in the firmware: the components become
ordinary machine code inside the image, but keep their sandbox (bounds-checked linear memory in its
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
    E1 & E2 & E3 --> CORE[crates/monitors-core<br/>scalar facade + hub logic]
    CORE --> CT[temp component]
    CORE --> CD[door component]
    CORE --> CA[alert component]
    CORE --> CH[hub component]
    CT & CD & CA & CH -->|wac plug| COMP[composed component]
    COMP -->|meld fuse<br/>--memory shared --pack-rebase| WASM[build/monitors.wasm<br/>one core module]
    WASM -->|synth compile<br/>--target cortex-m4f --relocatable| OBJ[build/monitors.o<br/>Thumb-2 ET_REL]
    OBJ -->|linked by rust-lld| FW[firmware/<br/>Embassy on STM32F429]
    CORE -->|rustc, native| FW
    WASM -->|include_bytes, wasmi interpreter| FW
    FW -->|synth_call trampoline<br/>R11/R10/R9| OBJ
```

## Layout

| Path | What |
|---|---|
| `crates/monitors-core` | `no_std` facade over wohl's verified engines: one part per engine, plus the stateless `Hub` that wires them. `Hub` is generic over the parts, so the native reference and the hub component share its code. |
| `wit/monitors.wit` | The four scalar interfaces (`temp`, `door`, `alert`, `monitors`) and the component worlds. |
| `components/{temp,door,alert,hub}` | The components (wit-bindgen, `no_std`), built for `wasm32-wasip2`, so rustc emits components directly; they import nothing from WASI. Each `build.rs` sets the shadow-stack size and keeps relocations for meld. `components/rt` holds the shared panic handler and a refusing allocator. |
| `p3/` | wohl's own async (P3) components: their glue `wasm_component.rs` included unchanged, WIT copies with `async func` (`p3/wit`), and `p3/rt` standing in for `std` (no WASI imports). Built by `MODULE=p3 scripts/pipeline.sh`, run on the board with the firmware feature `p3` ([docs/p3-gaps.md](docs/p3-gaps.md)). |
| `crates/monitors-wasm` | The same code as one plain core module (`MODULE=single`), for comparison. |
| `crates/difftest` | Host tests: `diff.rs` compares native code, the composed component (Wasmtime) and the fused module (wasmi); `p3.rs` compares wohl's async components in Wasmtime with their fused module in wasmi, the async built-ins provided by the test. |
| `firmware/` | Embassy app (separate workspace). `build.rs` links `build/monitors.o` and turns the module's data segments and globals into Rust constants. `src/synth_abi.rs` is the embedder side of synth's ABI. `src/interp.rs` runs the same module in wasmi (feature `wasmi`). `src/wamr.rs` runs it in WAMR (features `wamr-interp`, `wamr-aot`; `build_wamr.rs` compiles the runtime, `wamr/` is its platform layer). `src/pulley.rs` runs the composed component in Wasmtime's Pulley interpreter (feature `wasmtime`, configuration in `src/pulley_config.rs`). `src/p3.rs` (feature `p3`) runs wohl's own async components, with `build_p3.rs` generating the built-in providers, the funcref tables and the memory layout. `src/heap.rs` provides an SRAM heap for wasmi and an SDRAM heap for Wasmtime. `src/display.rs` drives the LCD (ILI9341 + LTDC, double-buffered 8-bit palette, framebuffers in SDRAM via `src/sdram.rs`); `src/dashboard.rs` draws it. |
| `pulley-precompile/` | Host tool (own workspace): compiles `build/cm/composed.wasm` to `build/monitors.pulley32.cwasm` with the firmware's Wasmtime configuration. |
| `native-precompile/` | Host tool (own workspace, depends on the arm32 Wasmtime fork instead of the local checkout): compiles `build/cm/composed.wasm` to native Thumb-2 code, `build/monitors.thumb.cwasm`, for the firmware feature `wasmtime-native` (`src/native.rs`, configuration in `src/native_config.rs`). |
| `scripts/setup.sh` | Pinned meld binary (SHA-256 verified), synth built from a pinned `main` commit, WAMR sources and `wamrc` (SHA-256 verified), Rust targets, probe-rs, `third_party/` links. |
| `scripts/pipeline.sh` | Builds the components, composes them (wac), fuses them (meld) and compiles the result to a Thumb-2 object (synth). `MODULE=single` builds the single core module instead, `SAFETY=` selects synth's bounds checking, `BULK_MEMORY=1` the module variant (see below), `WASMTIME_NATIVE=1` also builds `build/monitors.thumb.cwasm`. |
| `third_party/{wohl,relay,wamr}` | Symlinks to the checkouts in `~/extsrc` (wohl uses `../relay` path dependencies). |

## Quick start

The Wasmtime engine builds from a Wasmtime checkout next to this repository (`../wasmtime`,
tested at `a634bd2ce0`, 53.0.0-dev), because the firmware and `pulley-precompile` must use the
same Wasmtime source. Without it, build the firmware with `--no-default-features --features wasmi`.
The optional `wasmtime-native` feature uses a different Wasmtime, a pinned git fork (see
[Wasmtime with native Thumb-2 code](#wasmtime-with-native-thumb-2-code-experimental)). Cargo
resolves optional git dependencies even when the feature is off, so every fresh build, with or
without that feature, clones the fork and its submodules once (about 660 MB, a minute or two,
needs network). If libgit2 struggles with the submodules, set `CARGO_NET_GIT_FETCH_WITH_CLI=true`.

```sh
scripts/setup.sh                 # once
scripts/pipeline.sh              # components -> wac -> meld -> synth -> build/monitors.o
MODULE=p3 scripts/pipeline.sh    # optional: wohl's own async components -> build/p3/,
                                 #   then build the firmware with --features p3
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
  - cycles per call for native, AoT-wasm, wasmi and Wasmtime/Pulley, the boot-benchmark ratios,
    the wasm and Thumb-2 code sizes, and the running differential-check count.

At boot the firmware runs 1000 recorded inputs through all engines and logs the average
cycles per temperature call, plus any mismatches.

### Results (on hardware, 2026-12-17)

Average cycles per temperature reading over the 1000-input boot benchmark, at 168 MHz.
`--safety-bounds software` in all rows. All engines agreed on every result.

| engine | what runs | cycles | x native |
|---|---|---|---|
| native Rust | `monitors-core`, compiled for the firmware | 14 792 | 1 |
| synth AoT (`main` at `c840aef4`) | meld's fused module, as Thumb-2 | 51 344 | 3.5 |
| wasmi 2.0.5 | meld's fused module, heap in internal SRAM | 169 493 | 11.5 |
| Wasmtime 53-dev, Pulley | the composed component (four memories), heap in SDRAM | 677 577 | 45.8 |

With the experimental native Thumb-2 Wasmtime engine added (feature `wasmtime-native`, 2026-12-17,
default features plus `wasmtime-native`, one build, 0 mismatches):

| engine | what runs | cycles | x native |
|---|---|---|---|
| native Rust | `monitors-core` | 14 085 | 1.00 |
| synth AoT | meld's fused module, as Thumb-2 | 43 977 | 3.12 |
| wasmi 2.0.5 | meld's fused module | 169 691 | 12.04 |
| Wasmtime 53-dev, Pulley | the composed component, heap in SDRAM | 678 614 | 48.17 |
| Wasmtime, native Thumb-2 (`wt-native`, fork) | the same composed component, as machine code in flash | 36 077 | 2.56 |

In an image with only native Rust, AoT and `wt-native` (`--no-default-features --features
wasmtime-native`): native 14 881, AoT 51 337, `wt-native` 36 005 (2.41x native). That is the
same code as the Pulley row, 18.8x faster than Pulley (678 614 / 36 077 in the combined build), at about
the speed of synth's AoT code for the fused module, while keeping the component boundaries. See
[below](#wasmtime-with-native-thumb-2-code-experimental).

**All ten engines in one build** (`--features p3,wasm2c,multi,wamr-interp,wamr-aot`, after the
pipeline for each `MODULE`), 0 mismatches:

| engine | what runs | cycles | x native |
|---|---|---|---|
| native Rust | `monitors-core` | 13 948 | 1 |
| WAMR 2.4.6 AoT, code in SRAM (feature `wamr-aot`) | the fused module, compiled by wamrc | 18 992 | 1.4 |
| WAMR 2.4.6 AoT, XIP from flash (feature `wamr-aot`) | the same, `wamrc --xip` | 27 728 | 2.0 |
| wasm2c + clang `-Os` (feature `wasm2c`) | the fused module, translated to C | 30 846 | 2.2 |
| synth AoT, one shared memory | the fused module (default pipeline) | 43 978 | 3.2 |
| synth AoT, one memory per component (feature `multi`) | `MODULE=multi`: same components, isolated | 56 984 | 4.1 |
| synth AoT, wohl's own async components (feature `p3`) | `MODULE=p3`, memories in SDRAM | 105 645 | 7.6 |
| wasmi 2.0.5 | the fused module | 181 552 | 13.0 |
| WAMR 2.4.6 fast interpreter (feature `wamr-interp`) | the fused module | 226 093 | 16.2 |
| Wasmtime 53-dev, Pulley | the composed component, heap in SDRAM | 631 968 | 45.3 |

The WAMR rows are measured in their own boot-benchmark phases of the same image, next to the native
code and synth's (which time exactly as in the main phase), because WAMR's instances and wasmi's do
not fit into internal SRAM together. They run the same inputs against the same native reference, but
are not part of the live loop.

- **WAMR's AoT code is the fastest wasm here**, with software bounds checks on. From flash (XIP) it
  is close to wasm2c; copied to SRAM it is about 1.5x faster still. Part of that is XIP code
  generation (calls go through a table, some intrinsics through the runtime), part is the memory:
  the XIP code run from SRAM took 23 300 cycles (separate build, 1.5x native).
- **wasm2c + clang is 1.4–1.7x faster than synth** on the same module, with bounds checks and
  wasm2c's call-depth check on, but its code is larger (27.8 KB at `-Os` vs 19.4 KB).
- **Isolation costs 14–30%** (multi vs shared memory, two builds) and 3 KB more RAM, because every
  component keeps its own stack. synth addresses memories other than memory 0 through link-time
  constants loaded from a literal pool.

**WAMR settings and caveats:**

- Sources and `wamrc` 2.4.6 are pinned by `scripts/setup.sh`. The runtime is built by clang at `-Os`
  with a minimal configuration (`firmware/build_wamr.rs`): reference types on (the module has four
  tables), no libc/WASI, bulk memory, SIMD or threads, no hardware bounds checks. The platform layer
  is `firmware/wamr/platform.c`.
- `wamrc --target=thumbv7em --target-abi=eabihf --cpu=cortex-m4 --opt-level=3 --size-level=3
  --bounds-checks=1 --stack-bounds-checks=1 --disable-simd`. XIP adds `--xip
  --enable-builtin-intrinsics=i32.const,i32.common,f64.common,i64.common`; without `i64.common` the
  code keeps two calls to `__aeabi_uldivmod` that would have to be patched in flash.
- **Memory size:** WAMR has no custom page sizes, but shrinks a one-page memory that never grows
  to `__heap_base` itself. The build declares `(memory 1 1)` and re-exports `__heap_base` (meld
  drops it), so WAMR allocates and checks exactly 27 232 bytes, like the other engines.
- **Interpreter variants** (separate builds): with the runtime at `-O3` the fast interpreter took
  195 400 cycles (`WAMR_OPT=-O3`); the classic interpreter took 544 800 (`WAMR_INTERP=classic`).
  The default configuration for Thumb does not assume unaligned access.
- All calls go through the generic `wasm_runtime_call_wasm`.
- **Build-to-build:** XIP took 27 700–31 900 cycles, SRAM 18 600–19 000, the fast interpreter
  220 000–226 000.

**wohl's own async components** (firmware feature `p3`, after `MODULE=p3 scripts/pipeline.sh`):
wohl's temp, door and alert components with their glue unchanged, fused by meld with one memory
each and AoT-compiled by synth. The firmware provides the async built-ins (`src/p3.rs`) and runs
the same hub logic on top of them (`Hub<P3Parts>`), so they join the differential check. In a
build with all five engines: native 13 851, AoT 43 967, **p3 105 753 (7.6x)**, 0 mismatches. The
three 64 KiB memories are in SDRAM; the per-call cost also includes the lists and records of
wohl's WIT, which the scalar components avoid.

With synth 0.91.0, which needed the components built with `-inline-threshold=5000` (synth#929),
AoT took 49 507 cycles (3.6x) in an otherwise identical build. With wasmi's heap in SDRAM
(feature `wasmi-in-sdram`, measurement only) wasmi took 262 764 cycles (19.1x), about 2.4 times
faster than Pulley.

**The numbers move by up to about 20% between builds** (native 13.8–14.8 k, AoT 42–51 k), even
for the same wasm: code placement in flash interacts with the F4's flash accelerator. Compare
rows of one build, not across builds.

Earlier measurements, each from a single build:

| wasm module | native | AoT (synth) | wasmi | linear memory |
|---|---|---|---|---|
| four components, fused by meld | 14 699 | 44 716 (3.0x) | 178 040 (12.1x) | 27 232 B |
| the same, temp placed after door and alert (other `--plug` order) | 14 699 | 50 312 (3.4x) | 178 040 (12.1x) | 27 232 B |
| one core module (`MODULE=single`) | 14 650 | 42 976 (2.9x) | 175 307 (12.0x) | 64 KiB |
| one core module, bulk memory (`MODULE=single BULK_MEMORY=1`, before the hub refactor) | 14 716 | 51 175 (3.5x) | 58 793 (4.0x) | 64 KiB |

Notes:

- **Fusion costs little or nothing measurable**: the fused components and the single module are
  within the build-to-build variation. synth's code for the fused module is 19.9 KB instead of
  17.7 KB. The temp-last layout was consistently slower in its build; in its disassembly many
  address constants of the temp component no longer fit into an immediate field.
- **Wasmtime/Pulley vs wasmi**: Wasmtime has to keep its four 64 KiB memories in SDRAM. With
  wasmi in SDRAM as well, Pulley is about 2.4x slower than wasmi on this workload. Pulley runs
  the unfused component, so its numbers include the canonical ABI calls between the components.
- **The bulk-memory variant is what moves wasmi.** wohl's engines return result structs by
  value, so one temperature reading copies about 1.6 KB:
  - with bulk memory, wasmi runs each `memory.copy` as a native `memmove`, while synth 0.91 lowers
    it to a byte loop of about 7 instructions per byte (synth#1828);
  - the MVP build, the default, turns the copies into calls to compiler-builtins' word-wise
    `memcpy`, which the engines have to execute as wasm.
- **AoT is about 3x native.** Most of that is synth's direct instruction selector, which
  `--relocatable` forces: it keeps most values on the stack and turns every comparison into 0/1
  before branching on it. Bounds checks cost only about 2% (`SAFETY=none`).

Footprint (`.text` + `.rodata` of the firmware, opt-level "s"; measured by building with each
engine alone):

| | flash | RAM |
|---|---|---|
| firmware without interpreters (Embassy, LCD, defmt, native reference, AoT components) | 84.8 KB | |
| of which synth's code for the fused components | 19.4 KB, plus 13 KB data segments | 27.2 KB linear memory in CCM |
| wasmi 2.0.5 (`stable`, `validate`, `auto-dispatch`) | +600 KB | 95 KB heap |
| Wasmtime 53-dev (`runtime`, `component-model`, `pulley`, Pulley without SIMD) | +418 KB runtime, +48.6 KB precompiled component | 325 KB heap |
| Wasmtime native Thumb-2 (fork, `runtime`, `component-model`, no Pulley), feature `wasmtime-native` | +about 400 KB runtime, +62.1 KB precompiled component | 292 KB heap |
| the same Wasmtime at opt-level "z" | +359 KB runtime | |
| wasm2c + clang `-Os` | +27 KB code | 27.2 KB linear memory in CCM |
| WAMR fast interpreter (`-Os`) | +92 KB runtime, +25.5 KB wasm | 75 KB heap |
| WAMR AoT runtime (`-Os`, loader with relocations) | +74 KB runtime | |
| of which XIP: 16.8 KB code in a 33.8 KB `.aot` file | +33.8 KB | 41 KB heap |
| of which code in SRAM: 15.2 KB code in a 35.1 KB `.aot` file | +35.1 KB | 94 KB heap (includes a copy of the file) |

Image sizes (`llvm-size`, release, `.text`): default features (wasmi + Pulley) 1 133 056 B;
`--no-default-features --features wasmtime-native` 665 552 B; default features plus
`wasmtime-native` 1 549 132 B (it links: the two Wasmtime copies, the main checkout's and the
fork's, coexist in one image). Earlier single-engine measurements: base without Wasmtime and wasmi
85.9 KB, Pulley only 558.4 KB, native only 561.0 KB.

Start-up: wasmi compiles the module at boot (about 9.5 M cycles); Wasmtime only deserialises the
precompiled component, in place from flash, and instantiates it (about 1.9 M cycles). WAMR needs
about 10.6 M cycles to load and instantiate for the fast interpreter, 0.6 M for XIP and 1.4 M for
AoT code in SRAM. The RAM figures for WAMR include the 27 KB linear memory and 8 KB of wasm stack.
The native Thumb-2 Wasmtime engine loads and instantiates in about 1.9 M cycles (1 882 212 in the
native-only image, 1 918 944 in the combined one), the same as Pulley (1 950 422).

### Wasmtime with native Thumb-2 code (experimental)

`wt-native` (firmware feature `wasmtime-native`, `src/native.rs`) runs the same composed component
as the Pulley engine, but the `.cwasm` holds native Thumb-2 machine code instead of Pulley
bytecode. The code comes from the Cranelift **arm32 backend in Thumb-2 mode**, which exists only
in an experimental fork of Wasmtime and is **not upstream**: branch `arm32-size` of
`https://github.com/cpetig/wasmtime-adapter`, pinned to commit
`f51e2ce322a7cacd979b4e9324d15e78e44de217` (53.0.0-dev). The component is compiled ahead of time on
the host and executed in place from flash (Wasmtime's `CustomCodeMemory`, nothing is copied to
RAM). Linear memories are in the SDRAM heap, with explicit bounds checks and no signal-based
traps (`src/native_config.rs`); the wasm stack is the real stack, limited to 16 KB.

```mermaid
flowchart LR
    C[composed.wasm] --> P[native-precompile<br/>Cranelift arm32 / Thumb-2]
    P --> W[build/monitors.thumb.cwasm]
    W -->|include_bytes, run in place from flash| F[firmware, feature wasmtime-native<br/>Wasmtime runtime from the fork]
    C --> Q[pulley-precompile<br/>main checkout]
    Q --> R[build/monitors.pulley32.cwasm]
    R --> G[firmware, feature wasmtime<br/>Pulley interpreter]
```

Build:

```sh
WASMTIME_NATIVE=1 scripts/pipeline.sh     # also builds build/monitors.thumb.cwasm with native-precompile
cd firmware
cargo build --release --no-default-features --features wasmtime-native   # native Rust + AoT + wt-native
cargo build --release --features wasmtime-native                         # everything, Pulley and wasmi too
probe-rs run --chip STM32F429ZITx target/thumbv7em-none-eabihf/release/wasm-monitor-fw
```

(The `cargo run` runner passes `--connect-under-reset`, which does not attach on every board; the
plain `probe-rs run` above does. Flashing the 1.4 MB combined image takes about a minute.)

The firmware depends on the fork as `wasmtime-arm32 = { package = "wasmtime", git = ... }`, next
to the unchanged `wasmtime` path dependency of the Pulley engine, so the other engines keep using
the Wasmtime checkout next to this repository. For development against a local checkout of the fork,
a `[patch."https://github.com/cpetig/wasmtime-adapter"]` section pointing `wasmtime` at the
checkout (e.g. `../../wasmtime.arm32-qemu/crates/wasmtime`) works with `cargo --config patch.toml`
if it lists every package of the fork's workspace (generated from `cargo metadata`). The published git revision (no patch) builds both images above, including the combined one.

Float self-test (`firmware/fptest/fptest.wat`, generated by `firmware/fptest/gen.py`, compiled
by `WASMTIME_NATIVE=1 scripts/pipeline.sh` to `build/fptest.thumb.cwasm`, 37.1 KB; run at boot by
`src/fptest.rs`): f32 and f64 add/sub/mul/div/sqrt/min/max/copysign/neg/abs, floor/ceil/trunc/
nearest, all compares, f32 <-> f64, i32/i64 <-> f32/f64 (signed, unsigned, saturating), traps for
out-of-range and NaN truncations and an out-of-bounds f64 load, f64 `select`, f64 load/store
(aligned and not), and f64 parameters and results across the host ABI. Every result is compared
bit for bit (any NaN equals any NaN) with the expected one, computed by IEEE arithmetic in
`gen.py` or, for the binary operations, in Rust on the MCU (f64 by compiler-builtins' soft-float).
On the board (2026-12-17): **8 112 checks passed, 0 failed, 125 expected traps taken**. A loop of
1000 Newton-sqrt steps plus a cubic in f64 gives the same bits as the Rust version of it; it takes
6.69 M cycles in wasm (the builtins) against 3.89 M for native Rust, which is also soft-float
(1.72x; combined image 6.78 M against 3.94 M), and for scale 57 k cycles for the f32 version of the loop on the VFP. Monitors with
`has_fp64=false` (native-only image): `wt-native` 36 005 cycles (native 14 881, AoT 51 337), 0 mismatches.

Results are in the tables above: 2.6x native, about 19x faster than Pulley, 62.1 KB `.cwasm` (Pulley:
49.8 KB; native `.text` 20 904 B vs Pulley bytecode 16 874 B), and a runtime of about 400 KB
(Pulley: about 422 KB), because the Pulley interpreter is not linked. SDRAM heap use is 292 KB
(Pulley: 325 KB). As elsewhere, compare rows of one build.

Known limitations:

- **No double-precision FPU on the Cortex-M4F** (FPv4-SP-D16). `native-precompile` therefore sets
  the arm32 setting `has_fp64=false` (`cranelift_flag_set`): f32 stays on the VFP, f64 values are
  lowered to Wasmtime builtins (soft-float calls). This needs the fork's `arm32-size` branch (the
  pinned commit includes the setting). The
  firmware's engine accepts the artifact without further configuration, because Wasmtime checks only
  enabled flags against the host. A `.cwasm` compiled *without* the setting is rejected by a
  firmware engine that cannot probe the FPU, and if the probe is forced to say "yes" it dies with
  a HardFault (UsageFault, undefined instruction) in the first f64 function, as measured on the
  board. The monitors component uses no floating point, so `monitors.thumb.cwasm` is
  62 144 B.
- **Code size is still larger than Pulley bytecode** (20.9 KB against 16.9 KB for the monitors).
  The size reduction (native `.text` 34 832 -> 20 904 B, `.cwasm` 74.8 -> 62.1 KB, speed 43 273 ->
  36 077 cycles) comes from the fork's `arm32-size` branch: 16-bit Thumb encodings, push/pop
  prologues, compare-with-immediate and a shorter stack-limit check.
- Experimental and unreviewed: the fork is not upstream, and a sibling dependency on a second copy
  of Wasmtime costs flash when combined with the Pulley engine (it links, as measured above).

### Host differential test

`cargo test -p difftest --release -- --nocapture` runs 30 000 random operations, crossing several
nights, through three engines and compares every result:
- the composed component (`build/cm/composed.wasm`) in Wasmtime 51;
- the fused core module (`build/monitors.wasm`) in wasmi;
- the native Rust code.

The test asserts that every alert bit fires at least once.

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
| synth 0.91.0 declines internal calls passing an `i64` in an AAPCS register pair (synth #929, fixed on `main` for v0.92: synth#1785). wohl/relay pass `u64` timestamps that way. | With 0.91.0, `mon_temp` was skipped. | `scripts/setup.sh` builds synth `main` at a pinned commit (`SYNTH_REV`). The earlier workaround, `-inline-threshold=5000`, is gone. |
| `synth verify-embedder` refuses any code that writes R9–R11. That check is stricter than the runtime contract, and ordinary Rust code saves and restores those registers. | Cannot be used on this firmware. | The soundness argument above. A real fix would need an LLVM `reserve-r10/r11` or a C-only embedder. |
| synth 0.91 lowers `memory.copy`/`memory.fill` to byte loops. | Slow bulk copies; with them, wasmi keeps up with AoT. | Default MVP build (`target-cpu=mvp`, `core` rebuilt with `-Zbuild-std`): copies become word-wise `memcpy` calls inside the module. Worth an upstream issue: lower to word copies or call a native `memmove`. |
| `--emit-stack-depth` declines for `mon_configure` and `mon_temp` (`unknown-sp-move`). | No proven stack bound for those two exports. | They run on the main stack, which has ample headroom. |
| meld 0.76 `--memory shared` (with `--address-rebase` or `--pack-rebase`) leaves each component's `__stack_pointer` at its unrebased address. Whether that corrupts data depends on the instantiation order of the composed component (the `--plug` order with wac 0.12.0; an older wac 0.7.0-dev build varied it between runs). [meld#755](https://github.com/pulseengine/meld/issues/755). | 2 of 3 compositions computed wrong results (in wasmi and on the board); found by the host differential test. | `--share-stack`, which places one shadow stack for all components at address 0 explicitly. Correct for all three compositions. |
| `--share-stack` needs one stack big enough for the deepest chain of calls between components (hub, then temp). | meld warns, because it sums the declared sizes. | temp declares 12 KiB + the hub's 1 KiB (`components/temp/build.rs`). |
| meld needs `--emit-relocs`, which makes wasm-ld write `.bss` as explicit zero data segments. | Most of the 13 KB of data segments are zeros, in flash and in wasmi's heap. | None yet; `wasm-opt --memory-packing` would strip them. |
| All components share one linear memory. | The module as a whole is sandboxed, but the components are not isolated from each other. | `meld --memory multi` exists; synth's `--relocatable` path compiles multi-memory modules (one region per memory), the firmware side is not done yet. |

## Roadmap

1. **Isolation between components.** One memory per component (`meld --memory multi`), each
   protected by the MPU.
2. **Real wohl P3 components.** Use wohl's own `wasm_component.rs` worlds (async, `list<record>`
   results), run through meld and synth. Done for components that never wait (feature `p3`);
   open: memories in internal RAM, components that really wait (kiln-async), upstream fixes, see
   [docs/p3-gaps.md](docs/p3-gaps.md).

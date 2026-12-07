> Filed as https://github.com/pulseengine/meld/issues/755 on 2026-12-07.

**Title:** `--memory shared --address-rebase`/`--pack-rebase` leaves every component's `__stack_pointer` at its unrebased address; depending on instantiation order one component's shadow stack overwrites another's data

## Summary

meld rebases each component's data under `--memory shared --address-rebase` (and
`--pack-rebase`), but it copies the `__stack_pointer` initialisers unchanged.
- **Effect:** every component's shadow stack stays at its original low addresses, near 0 in
  the fused memory, instead of at its rebased location. The stacks then overlap whatever
  component meld placed there.
- **Order dependent:** whether this corrupts data depends on the instantiation order inside the
  composed component.
- **Silent:** in my case one order works by luck, another computes wrong results. meld exits 0
  without a warning, and the output validates.

`--share-stack` avoids the problem, because it sets the one remaining stack pointer explicitly
(`mcu_dissolve.rs`). The note there says "globals are never reloc-covered, #339". Without
`--share-stack` nothing rebases the stack pointers. #334 already observed that separate stack
pointers in one memory are unsound. It was closed with `--share-stack` (#380), but the default
shared-memory path still produces them silently.

## Reproduction (meld v0.76.0, release binary)

The two compositions of the same four components are in
[`docs/upstream/meld-stack-pointer/`](https://github.com/cpetig/wasm-embedded/tree/62f7ea6/docs/upstream/meld-stack-pointer)
of https://github.com/cpetig/wasm-embedded. They are scalar WIT interfaces, Rust and
wit-bindgen 0.63, every core module built with `--emit-relocs`, `--stack-first` and
`--export=__heap_base`. They differ only in instantiation order:
- `composed-temp-first.wasm`: temp, door, alert, hub;
- `composed-door-first.wasm`: door, alert, temp, hub.

```
meld fuse --memory shared --pack-rebase --exports world --stats --explain \
    -o fused.wasm composed-door-first.wasm
```

Placement, and the `__stack_pointer` initialisers of the fused module:

| composition | component | base | reserved | its `__stack_pointer` init (fused) | stack region in the fused memory |
|---|---|---|---|---|---|
| door-first | door | 0 | 3,120 | 2,048 | 0 – 2,048 (correct by accident: base 0) |
| | alert | 3,120 | 3,136 | (stackless) | |
| | temp | 6,256 | 21,952 | **12,288** | **0 – 12,288**: covers door's data and all of alert |
| | hub | 28,208 | 1,072 | **1,024** | **0 – 1,024**: inside door's stack |
| temp-first | temp | 0 | 21,952 | 12,288 | 0 – 12,288 (correct by accident: base 0) |
| | door | 21,952 | 3,120 | **2,048** | **0 – 2,048**: inside temp's stack |
| | alert | 25,072 | 3,136 | (stackless) | |
| | hub | 28,208 | 1,072 | **1,024** | **0 – 1,024**: inside temp's stack |

Each component's reserved extent already includes its own stack (stack-first: e.g. temp's
21,952 bytes = 12,288 stack + data). Only the stack pointer still points at the unrebased stack
top.

Running the fused module against the composed component:
- `cargo test -p difftest` in that repo runs 30,000 operations through three engines: the
  composed component in Wasmtime 51, the fused module in wasmi 2.0.5, and native Rust.
- **Door-first:** the fused module diverges at op 6. A door timeout is reported as `0x110` by
  native code and Wasmtime, and as `0x0` by the fused module, because temp's 10 KB stack frame
  has overwritten door's and alert's state.
- **Temp-first:** passes, because door's and hub's frames happen to lie below temp's deepest
  frame.
- The same divergence showed up on the hardware (synth 0.91 AoT on a Cortex-M4F): the AoT code
  and wasmi agreed with each other and both disagreed with native code. The AoT build later
  trapped.
- With `--share-stack` instead of `--pack-rebase` both compositions pass.

The commands are in the fixture directory's README.

## Why it matters

- **Silent memory corruption:** the result validates, runs, and is wrong only for some inputs
  and some instantiation orders.
- **No meld-side trigger:** the order comes from the composition tool. With wac 0.12.0 it is
  simply the `--plug` order, so reordering the plugs is enough to switch between a working and a
  broken build. I first hit it with an older wac build that varied the order between runs.
- **Hard to catch:** a component placed at base 0 is always correct. Small test compositions may
  never show it.

## Suggested fix

1. **Rebase the stack pointer like the data.** Under `--address-rebase`/`--pack-rebase`, add the
   component's base to the const initialiser of its `__stack_pointer` global (the same marker
   `--share-stack` already finds through `module_marker_global(module, "__stack_pointer", true)`).
   The stack region is part of the reserved extent for stack-first modules, so the rebased stack
   stays inside the component's own region. A module that is not stack-first would need the same
   check `--share-stack` already makes.
2. **If (1) isn't possible for some input,** refuse the fusion, or at least warn, when more than
   one `__stack_pointer` survives in a shared memory without `--share-stack`. Today the output is
   silent.

## Environment

- meld v0.76.0 (`2571102`, release binary). The global merging in `merger/merge_core.rs`
  ([v0.76.0, lines 430–463](https://github.com/pulseengine/meld/blob/v0.76.0/meld-core/src/merger/merge_core.rs#L430-L463))
  is unchanged on `main` at `c472fb2`.
- Compositions: wac `plug` (an older 0.7.0-dev build; with 0.12.0 the `--plug` order decides).
- Found while building https://github.com/cpetig/wasm-embedded: wohl's monitors as four
  components, fused by meld and compiled by synth for an STM32F429 under Embassy.
- Related: #334, #339, #380, #475.

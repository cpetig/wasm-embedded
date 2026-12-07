> Filed as https://github.com/pulseengine/synth/issues/1829 on 2026-12-07.

**Title:** wcet: `--emit-wcet` declines every function on `cortex-m4f` with a Cortex-M7 reason; track the `CortexMVariant` follow-up named in `sound_core_class`

## Summary

`--emit-wcet` gives no bound for any function when the target is `cortex-m4f`.

- **Wrong reason:** each function declines `unsupported-core`, and the note gives a
  Cortex-M7 reason: "core class not soundly summable with a zero-wait per-op
  table (Cortex-M7 dual-issue + cache wait-states)".
- **Same code as `cortex-m4`:** for integer code the instruction stream is
  byte-identical to `--target cortex-m4`, which does get bounds.

The cause is documented in `sound_core_class` (`crates/synth-backend/src/wcet.rs`,
v0.91.0 line 561): `cortex-m4f`, `cortex-m7` and `cortex-m7dp` all carry the triple
`thumbv7em-none-eabihf`, so the gate cannot tell them apart and declines the
whole `-eabihf` triple. The doc comment calls this "conservative for M4F (which
is soundly summable) but never unsound" and names a follow-up, "thread the
`CortexMVariant` so M4F is bounded too". I couldn't find an issue tracking that
follow-up, so this is one.

## Reproduction (synth v0.91.0, release binary)

```wat
(module
  (func (export "add") (param i32 i32) (result i32)
    local.get 0 local.get 1 i32.add))
```

```
$ synth compile add.wasm --target cortex-m4  --relocatable --all-exports --emit-wcet -o add-m4.o
  WCET: wrote add-m4.o.wcet.json (1 bounded, 0 declined, core cortex-m4)
  -> add: bounded, 14 cycles

$ synth compile add.wasm --target cortex-m4f --relocatable --all-exports --emit-wcet -o add-m4f.o
  WCET: wrote add-m4f.o.wcet.json (0 bounded, 1 declined, core thumbv7em-none-eabihf)
  -> add: declined, unsupported-core,
     "core class not soundly summable with a zero-wait per-op table (Cortex-M7 dual-issue + cache wait-states)"
```

`.text` of the two objects is byte-identical.

The same holds on a real module: [`monitors.wasm`](https://github.com/cpetig/wasm-embedded),
wohl's temperature, door and alert engines, with no float instructions:
- **Code:** byte-identical `.text` (12 614 B) for `cortex-m4` and `cortex-m4f`.
- **WCET:** 3 of 10 functions bounded on `cortex-m4`, 0 of 10 on `cortex-m4f`.

## Why it matters

- **Cortex-M4F is common:** STM32F4, nRF52, most "M4" parts in practice have the
  FPU, and `cortex-m4f` is the natural `--target` for them.
- **The decline is misleading:** it describes M7 behaviour. Nothing in the
  output says the M4F is soundly summable but can't be distinguished here, or
  that `--target cortex-m4` gives the same integer code with bounds.
- **`core_class` is reported as the triple** (`thumbv7em-none-eabihf`), not as a
  core, which hides which core synth thought it was pricing.

## Suggested fix

1. **The real fix:** do the named follow-up. Pass the Cortex-M variant (from the
   `TargetSpec` that `from_triple("cortex-m4f")` already builds) to
   `function_wcet_intermediate` instead of `config.target.triple`. Then
   `cortex-m4f` can map to the `cortex-m4` class.
   - Integer ops would be priced exactly as on the M4.
   - VFP ops would keep declining as `unmodeled-op` until they are priced. The
     M4 FPU's per-instruction cycle counts are documented in the Cortex-M4 TRM,
     so that could be a later step.
2. **Interim, if (1) is not soon:** give the `-eabihf` case its own decline
   reason or note, for example "ambiguous `thumbv7em-none-eabihf` triple
   (M4F / M7 / M7dp); declined conservatively". Integer-only modules could also
   be pointed to `--target cortex-m4`, which emits the same code.

## Environment

- synth v0.91.0 (`5215037e`). `sound_core_class` is unchanged on `main` at
  `c840aef4`.
- Found while building https://github.com/cpetig/wasm-embedded, a demo running
  synth AoT output under Embassy on an STM32F429 (Cortex-M4F). Related: #1828.

> Filed as https://github.com/pulseengine/synth/issues/1830 on 2026-12-08.

**Title:** Multi-memory + `--safety-bounds software`: a literal-pool island placed after a bounds guard's `UDF` trips the SC-5 branch-target gate, so the function is skipped

## Summary

In a module with two memories, a function longer than about 4 KB that accesses a non-default
memory is refused by the SC-5 branch-target gate under `--safety-bounds software`:

```
warning: skipping function 'f': backend 'arm' failed: compilation failed: SC-5 branch-target gate:
branch at byte offset 0xffc targets 0x1000, which is not an instruction boundary (instruction-start
set violation — the target lands mid-instruction, the #740/#930 class). Refusing to emit a
miscompiled object.
```

The refusal is correct for the code as laid out, so nothing wrong ships. But the function is lost,
and with `--all-exports` the whole compile fails (#952).

## Cause (as far as I can tell)

- **The skip branch:** the software bounds guard is `... BHS +0; UDF; CMP; BLS +0; UDF`. Its skip
  branches are numeric `BCondOffset { offset: 0 }`, so their target is "the next instruction" by
  position.
- **The pending literal:** an access to memory 1 loads `__synth_mem_size_1` / `__synth_wasm_data_1`
  through an `LdrSym` literal, so a literal-pool island (#1331/#345) is pending.
- **The island lands in the guard:** when the function crosses the island distance, `island_walk`
  can put the island (with its branch-over) directly after the guard's `UDF`.
- **The rejection:** the skip branch now targets the island's branch-over, which is not in the
  instruction-start set, so `validate_branch_targets` rejects it.

Trace with a debug print in the gate, for the module below:

```
@0xffc  BCondOffset{HS,0}   <- flagged
@0xffe  Udf
        (island 0x1000..0x100c)
@0x100c Cmp R0,R12
```

## Reproduction (synth `main` at c840aef4, also v0.91.0)

```wat
(module
  (memory 1)
  (memory 1)
  ;; the 22 popcnt lines only pad the function past the island distance
  (func (export "f") (param i32 i64)
  (drop (i32.load 1 (local.get 0)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (local.set 1 (i64.popcnt (local.get 1)))
  (i32.store 0 offset=0 (local.get 0) (i32.wrap_i64 (local.get 1)))
)
)
```

```
wasm-tools parse repro.wat -o repro.wasm
synth compile repro.wasm --target cortex-m4f --relocatable --all-exports \
    --embedder-data-init --embedder-global-init --safety-bounds software -o out.o
```

The trigger depends on the exact layout:
- **Filler count:** 21 or 23 `popcnt` lines compile fine; other filler hits at other counts.
- **Memory 0 instead:** changing `i32.load 1` to `i32.load 0` compiles fine, and so does declaring
  only one memory.
- **Other bounds modes:** `--safety-bounds none` and `mpu` compile. `mask` refuses multi-memory ops
  for another reason.

## Where I hit it

I hit it on wohl's async components (wit-bindgen 0.63, `no_std`), fused by meld 0.76 with
`--memory multi` into three memories. Six functions were skipped, including two
`[callback][async-lift]` exports (offsets 0x2e96 and 0xe70). That build used
`-inline-threshold=5000`; without it the functions stay short enough today, so this is a latent
problem for any larger multi-memory module rather than a blocker for me right now.
Context: https://github.com/cpetig/wasm-embedded, `docs/p3-gaps.md`.

## Suggested fix (untested)

In `island_walk` / `validate_branch_targets` (`crates/synth-backend/src/arm_backend.rs`), either:
- never place an island between a numeric skip branch and its target, or
- resolve numeric `offset` branches against the final layout, so the skip jumps over the island's
  branch-over to the next real instruction.

The guards come from `select_with_stack.rs` (about line 4448 for `memory.copy`/`fill`; the plain
load/store guards are built the same way).

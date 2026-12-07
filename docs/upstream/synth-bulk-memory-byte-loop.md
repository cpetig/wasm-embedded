> Filed as https://github.com/pulseengine/synth/issues/1828 on 2026-12-07.

**Title:** perf: ARM `memory.copy`/`memory.fill` lower to a byte loop (7 / 5 instructions per byte), so an interpreter with a native memmove keeps up with AoT on copy-heavy code

## Summary

On the Thumb-2 backend, `memory.copy` and `memory.fill` are lowered to a
one-byte-per-iteration loop (#374, `select_with_stack.rs`, the `MemoryFill` /
`MemoryCopy` arms after the "Bulk memory (#374)" comment; lines 8997–9200 at
v0.91.0). That is correct, but it costs roughly 9–10 cycles per byte on a
Cortex-M4.

Rust emits `memory.copy` for every by-value struct move, so copy-heavy Rust code
pays this on hot paths. In an end-to-end measurement on real hardware this was
enough for wasmi, which runs `memory.copy` as a native `memmove`, to nearly
match synth's AoT output.

## Reproduction (synth v0.91.0, release binary)

```wat
(module
  (memory 1)
  ;; dst, src, len: what rustc emits for a by-value struct copy (here 768 bytes)
  (func (export "copy768") (param i32 i32)
    local.get 0 local.get 1 i32.const 768 memory.copy)
  (func (export "fill768") (param i32)
    local.get 0 i32.const 0 i32.const 768 memory.fill))
```

```
$ synth compile copy.wasm --target cortex-m4f --relocatable --all-exports --safety-bounds none -o copy.o
```

Forward-copy loop of `copy768` (the backward half of the memmove is the same
shape):

```
16:  cmp   r0, r12
18:  bhs   0x42
1a:  ldrb  r2, [r1]
1c:  strb  r2, [r0]
1e:  adds  r1, r1, #0x1
20:  adds  r0, r0, #0x1
22:  b     0x16
```

The fill loop of `fill768` is the same shape without the load
(`cmp` / `bhs` / `strb` / `adds` / `b`):
- **Copy:** 7 instructions per byte, including a taken branch. That is about
  9–10 cycles per byte on a Cortex-M4 with zero wait states. This figure is
  estimated from the ARM timing tables, not measured in isolation.
- **Fill:** 5 instructions per byte.

`--safety-bounds software` only adds the up-front range check, so the inner loop
is unchanged.

## Impact, measured end to end

The setup:
- STM32F429 (Cortex-M4F, 168 MHz), Embassy firmware.
- PulseEngine wohl's verified temperature, door and alert engines
  (`wohl-temp`, `wohl-door`, `wohl-alert`), built as one wasm core module with
  scalar exports.
- The same module is linked as a `--relocatable` synth object and also
  interpreted by wasmi 2.0.5. The same Rust source is compiled natively as a
  reference.
- All three engines agreed on every result over thousands of calls.
- Cycles are measured with DWT CYCCNT, averaged over 1000 temperature readings.

Full setup, with permalinks at commit `28a3f8b` of
https://github.com/cpetig/wasm-embedded:
- [`scripts/pipeline.sh`](https://github.com/cpetig/wasm-embedded/blob/28a3f8b/scripts/pipeline.sh) builds the module and runs synth;
  `BULK_MEMORY=1` gives the first table row, the default gives the second.
- [`firmware/src/main.rs`](https://github.com/cpetig/wasm-embedded/blob/28a3f8b/firmware/src/main.rs) feeds every input to all three engines.
- [`firmware/src/synth_abi.rs`](https://github.com/cpetig/wasm-embedded/blob/28a3f8b/firmware/src/synth_abi.rs) is the R9–R11 embedder side.

One reading copies 1632 bytes (`memory.copy` of 96 + 768 + 768 bytes, from
wohl/relay returning result structs by value).

| wasm module | native Rust | synth AoT | wasmi |
|---|---|---|---|
| rustc defaults (`memory.copy`/`memory.fill`) | 14 716 | 51 175 (3.5x) | 58 793 (4.0x) |
| `-C target-cpu=mvp` (copies become a word-wise wasm `memcpy` from compiler-builtins) | 14 716 | 48 681 (3.3x) | 174 854 (11.9x) |

What the table shows:
- **Bulk-memory module:** the interpreter is within 15% of the AoT code.
- **Estimated share of the copies:** about 15k of the 51k AoT cycles per reading
  (1632 bytes × about 9–10 cycles per byte).
- **Native copies:** the firmware's own `memcpy`/`memmove` copy the same 1632 bytes
  word- or multi-word-wise, at a small fraction of that.
- **Workaround:** building the module as MVP avoids `memory.copy` and helps only
  slightly (51.2k to 48.7k), because the compiled `memcpy` loop goes through the
  same direct selector. That workaround also needs `-Zbuild-std` and
  `target-cpu=mvp`, and it makes interpreters look much worse than they really are.
  It's no substitute for a better lowering.

## Possible fixes

1. **Word loop:** when `dst`, `src` and `len` are all 4-byte aligned, or after
   aligning to 4 bytes, copy with `LDR`/`STR` words and finish the tail with bytes.
   Use `LDM`/`STM` of 4 registers for long runs. This keeps the code inside synth
   and inside the existing translation-validation and verification story. When
   `len` is a constant, as it is for every rustc struct copy, the alignment and
   tail handling can be decided at compile time.
2. **Opt-in call to an external `memmove`/`memset`:** after the inline bounds
   check, call an external symbol with absolute pointers (`R11 + offset`). The
   flag could be named `--bulk-memory-call`.
   - Every libc and compiler-builtins implementation is AAPCS and preserves
     R9–R11, so it already meets the contract in
     `docs/embedder-abi-relocatable-arm.md`, like the `__aeabi_*` helpers.
   - It would be the fastest option on any target with a tuned `memcpy`.
   - It does move that routine outside synth's verification boundary, so it
     should be opt-in and recorded in the safety manifest.
3. **Unrolling:** for small constant lengths of about 64 bytes or less, emit
   unrolled word moves.

Option 1 for constant lengths alone would cover the common rustc case.

## Environment

- synth v0.91.0 (`5215037e`). The same lowering is still on `main` at `c840aef4`.
- Targets: `cortex-m4f` and `cortex-m4`, with `--relocatable`.
- wasm built with rustc nightly (1.102, 2026-11-25) for `wasm32-unknown-unknown`.
  Its default features include bulk-memory.

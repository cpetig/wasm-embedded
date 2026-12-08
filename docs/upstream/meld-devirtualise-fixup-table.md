> Filed as https://github.com/pulseengine/meld/issues/757 on 2026-12-08.

**Title:** Resolve wit-component's fixup table at fusion time: `task.return` with a list or string result is only reachable through `call_indirect`

## Summary

wit-component routes every canonical built-in that needs the `memory` option through its shim and
fixup modules. For async exports this means every `task.return` of a `list`, `string` or record with
one of those: the main module calls a shim function, which does `call_indirect` through the
`$imports` table, and the fixup module's `elem` puts the real built-in into that slot.

meld 0.76.0 keeps this structure in the fused module. The table, the constant-index
`call_indirect` and the static `elem` segment survive, and the built-in import is referenced only
from the `elem` segment:

```wat
(import "$root" "[task-return]3" (func (;1;) (param i32 i32)))
(table (;0;) 1 1 funcref)
(elem (;0;) (table 0) (i32.const 0) func 1)
(func (;2;) (param i32 i32)          ;; the former shim function
  local.get 0
  local.get 1
  i32.const 0
  call_indirect (type 0))
(func (;4;) (result i32)              ;; [async-lift]test:x/api#b
  i32.const 16
  i32.const 3
  call 2
  i32.const 0)
```

After fusion nothing can change that table any more: the index is a constant, the table has a fixed
size, the `elem` segment is active and the table isn't exported. So `call_indirect (i32.const k)`
is equivalent to `call $import_k`.

## Why it matters for AoT consumers

synth emits an undefined symbol for each import that is *called*, and none for an import that only
sits in a table slot (documented in synth's `docs/embedder-abi-relocatable-arm.md`, "A table-reached
built-in import ... still gets no symbol"; planned there as item 3 of synth#1786). For the module
below, synth's object has `U [task-return]0` and no `[task-return]3`, without a warning. On the
`--relocatable` path the embedder also has to place the funcref table at `R11 + 0`, overlapping the
lowest bytes of linear memory, just for this one-slot table.

If meld replaced the call by a direct `call` to the import and dropped the then-unused table and
`elem`, the built-in would be an ordinary imported function for every consumer, with no table and
no special case in synth.

## Reproduction (meld v0.76.0, wasm-tools 1.263.0)

Same input as in #756:

`x.wit`:
```wit
package test:x;
interface api {
  a: async func() -> u32;
  b: async func() -> list<u8>;
}
world w { export api; }
```

`a.wat`:
```wat
(module
  (import "[export]test:x/api" "[task-return]a" (func $ret-a (param i32)))
  (import "[export]test:x/api" "[task-return]b" (func $ret-b (param i32 i32)))
  (memory (export "memory") 1)
  (func (export "[async-lift]test:x/api#a") (result i32)
    (call $ret-a (i32.const 42)) (i32.const 0))
  (func (export "[async-lift]test:x/api#b") (result i32)
    (call $ret-b (i32.const 16) (i32.const 3)) (i32.const 0))
  (func (export "[callback][async-lift]test:x/api#a") (param i32 i32 i32) (result i32) (i32.const 0))
  (func (export "[callback][async-lift]test:x/api#b") (param i32 i32 i32) (result i32) (i32.const 0))
  (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (i32.const 1024))
  (data (i32.const 16) "abc"))
```

```
wasm-tools component embed x.wit a.wat -o a.core.wasm
wasm-tools component new a.core.wasm -o a.wasm
meld fuse --memory multi --exports world -o fused.wasm a.wasm
synth compile fused.wasm --target cortex-m4f --relocatable --all-exports --embedder-data-init -o o.o
llvm-nm o.o      # U [task-return]0, no [task-return]3
```

`task.return` of `a` (`u32`, no memory option) is called directly; only `b` goes through the table.
In wohl's temp, door and alert components every task-return of `init` (`result<_, string>`) and of
the `list<record>` results is table-reached, and so is `waitable-set.poll`.

## Suggested fix

A post-fusion pass: for each `call_indirect` whose index operand is an `i32.const`, on a table that
is neither imported nor exported, has no `table.set`/`table.grow`/`table.fill`/`table.copy`/
`table.init` and only active `elem` segments, replace it with `call` of the function in that slot
(after checking that the types match, else keep the trap). Drop the table and `elem` when nothing
else uses them. This is narrower than general devirtualisation and covers exactly the wit-component
fixup shape. #462 handled the wac trampolines in a similar spirit.

Found while bringing wohl's async components onto a Cortex-M4F with meld and synth
(https://github.com/cpetig/wasm-embedded).

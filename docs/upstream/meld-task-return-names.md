> Filed as https://github.com/pulseengine/meld/issues/756 on 2026-12-08.

**Title:** Fused `[task-return]N` imports lose the export they belong to: name the async export (and result type) in the import and in `--emit-import-map`

## Summary

After fusion every `canon task.return` built-in is imported as `"$root" "[task-return]N"`, where `N`
is the core function index of the `canon task.return` in the source component. The component's own
name for it, e.g. `"[export]test:x/api" "[task-return]b"`, is gone, and neither the import nor the
import map says which `[async-lift]` export it belongs to or which result type it lowers.

A host that serves the built-in (an MCU runtime linked against synth's output, where every import is
a symbol named by its field) has to know:
- which export's result it receives, to hand it to the right caller;
- the result type, to read a `list<T>` or `string` result out of memory.

Today it can only guess from the core signature: `(i32)` could be `u32`, `bool`, an enum or a
`result<_, E>` without payload; `(i32 i32)` could be any list or string.

`resolver.rs` says so itself (v0.76.0 and main `c472fb2`, around line 2112):

```rust
// task.return is emitted under [export]<iface> or
// [export]$root. The exact field name comes from
// the inner module's import; we can't recover it
// here, ...
format!("[task-return]{}", core_func_idx)
```

## Reproduction (meld v0.76.0)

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
wasm-tools component new a.core.wasm -o a.wasm        # wasm-tools 1.263.0
meld fuse --memory multi --exports world --emit-import-map map.json -o fused.wasm a.wasm
```

Fused imports:
```wat
(import "$root" "[task-return]0" (func (param i32)))
(import "$root" "[task-return]3" (func (param i32 i32)))
```

`map.json` (abridged): both entries are `"kind": "p3-builtin"`, `"builtin": {"kind": "task-return", ...}`,
`"name": "[task-return]0"` / `"[task-return]3"`. The second one correctly reports
`"memory": {"export": "memory", "index": 0}`, but nothing links either entry to `#a` or `#b`.

With several components (`--memory multi`) the names additionally get `$2`, `$4` suffixes, and the
`N` values repeat across components (`[task-return]8` and `[task-return]8$4` in wohl's temp and alert
components).

## Request

1. Keep a name that says which export it belongs to, e.g. `"[export]test:x/api" "[task-return]b"` as
   the component itself names it, or `"$root" "[task-return]test:x/api#b"`. The fused name is what a
   host links against, so a stable, meaningful name matters more than the module string.
2. In `--emit-import-map`, add the export (`"export": "test:x/api#b"`) and the result type (WIT text
   or a type index into a manifest) to `task-return` entries.

The `component_wrap.rs` resolution that #684 mentions (`find_task_return_for_import`) already finds
the matching `canon task.return`, so the information seems to be at hand.

## Context

I'm bringing wohl's async components (`list<record>` results) through meld and synth onto a
Cortex-M4F (https://github.com/cpetig/wasm-embedded). wohl's exports never await, so a minimal
firmware runtime only has to serve `task.return` and `context.get/set`. That runtime is generated
from the import map, which is where the mapping is missing. Related: #684, #491, #513, synth#1786.

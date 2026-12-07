# meld: unrebased `__stack_pointer` under `--memory shared`

Two wac compositions of the same four components (`components/`, temp's shadow stack 12 KiB),
differing only in instantiation order. See `../meld-stack-pointer-not-rebased.md`.

```sh
D=docs/upstream/meld-stack-pointer
for c in temp-first door-first; do
  tools/bin/meld fuse --memory shared --pack-rebase --exports world -o /tmp/fused-$c.wasm $D/composed-$c.wasm
  DIFFTEST_COMPONENT=$PWD/$D/composed-$c.wasm DIFFTEST_FUSED=/tmp/fused-$c.wasm \
    cargo test -q -p difftest --release
done
```

`temp-first` passes. `door-first` fails at op 6 (`Tick(78620)`: native and Wasmtime 0x110, the fused
module in wasmi 0x0). With `--share-stack` instead of `--pack-rebase`, both pass.

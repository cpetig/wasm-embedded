#!/usr/bin/env bash
# wasm pipeline: Rust -> wasm components -> (wac, meld) one core module -> (synth AoT) ->
# relocatable Thumb-2 object. Outputs land in build/ where firmware/build.rs picks them up.
#
#   MODULE=components|single    components (default): four components (temp, door, alert, hub),
#                               composed by wac and fused by meld into build/monitors.wasm.
#                               single: monitors-wasm, all engines in one core module, no meld.
#                               multi: the same four components, fused with one memory each
#                               (isolated from each other); each memory declared with its used size.
#                               -> build/multi/, the firmware's `multi` engine.
#                               p3: wohl's own async components (p3/), unmodified glue, fused by
#                               meld side by side, one memory each (docs/p3-gaps.md). The firmware
#                               can't run this one yet.
#   SAFETY=software|mask|none   synth --safety-bounds (default: software = inline bounds checks)
#   WASMTIME_NATIVE=0|1         1: also build build/monitors.thumb.cwasm (native Thumb-2 code from the
#                               arm32 Wasmtime fork, native-precompile/) for firmware feature
#                               `wasmtime-native`. Default 0.
#   BULK_MEMORY=0|1             0 (default): build an MVP wasm module (no bulk-memory), with core
#                               rebuilt for it, so struct copies are word-wise memcpy calls inside
#                               the module. 1: rustc's default features; memory.copy/fill instructions,
#                               which synth 0.91 lowers to byte loops and wasmi runs as native memmove.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SYNTH="$ROOT/tools/bin/synth"
OUT="$ROOT/build"
SAFETY="${SAFETY:-software}"
BULK_MEMORY="${BULK_MEMORY:-0}"
MODULE="${MODULE:-components}"
# p3 doesn't replace the module the firmware links.
[[ "$MODULE" == p3 || "$MODULE" == multi ]] && OUT="$ROOT/build/$MODULE"
MELD="$ROOT/tools/bin/meld"
TARGET_DIR="$ROOT/target"
# Sets WASM_ARGS: extra cargo arguments for the wasm target $1.
wasm_args() {
  WASM_ARGS=()
  if [[ "$BULK_MEMORY" == 0 ]]; then
    # Appended to the rustflags in .cargo/config.toml (cargo merges config arrays). build-std is
    # passed here, not in config, so it cannot leak into the firmware build.
    WASM_ARGS=(--config "target.$1.rustflags=[\"-C\", \"target-cpu=mvp\"]"
               -Zbuild-std=core,alloc,compiler_builtins -Zbuild-std-features=compiler-builtins-mem)
  fi
}
mkdir -p "$OUT"

if [[ "$MODULE" == single ]]; then
  echo "== 1/3 cargo: monitors-wasm -> wasm32 core module (bulk-memory=$BULK_MEMORY)"
  wasm_args wasm32-unknown-unknown
  cargo build --manifest-path "$ROOT/Cargo.toml" --release -p monitors-wasm --target wasm32-unknown-unknown "${WASM_ARGS[@]}"
  cp "$TARGET_DIR/wasm32-unknown-unknown/release/monitors_wasm.wasm" "$OUT/monitors.wasm"
elif [[ "$MODULE" == p3 ]]; then
  P3="$OUT/cm"
  mkdir -p "$P3"
  echo "== 1/3 cargo + meld: wohl's three async components -> one core module, three memories (bulk-memory=$BULK_MEMORY)"
  wasm_args wasm32-wasip2
  cargo build --manifest-path "$ROOT/Cargo.toml" --release --target wasm32-wasip2 "${WASM_ARGS[@]}" \
    -p p3-temp -p p3-door -p p3-alert
  for c in temp door alert; do
    cp "$TARGET_DIR/wasm32-wasip2/release/p3_${c}.wasm" "$P3/$c.wasm"
  done
  # The components don't import each other, so there is nothing to compose. --memory shared is
  # refused for more than one component with async built-ins (meld#665): they are per instance.
  "$MELD" fuse --memory multi --exports world --reproducible \
    --emit-import-map "$P3/imports.json" -o "$OUT/monitors.wasm" "$P3/temp.wasm" "$P3/door.wasm" "$P3/alert.wasm" \
    2>&1 | grep -v -e '^ *Time:' -e '^$'
else
  CM="$OUT/cm"
  mkdir -p "$CM"
  echo "== 1/3 cargo + wac + meld: four components -> one core module (bulk-memory=$BULK_MEMORY)"
  # For wasm32-wasip2 rustc links through wasm-component-ld, so the output already is a component.
  # The components are no_std and import nothing from WASI.
  wasm_args wasm32-wasip2
  cargo build --manifest-path "$ROOT/Cargo.toml" --release --target wasm32-wasip2 "${WASM_ARGS[@]}" \
    -p monitors-temp-cm -p monitors-door-cm -p monitors-alert-cm -p monitors-hub-cm
  for c in temp door alert hub; do
    cp "$TARGET_DIR/wasm32-wasip2/release/monitors_${c}_cm.wasm" "$CM/$c.wasm"
  done
  # Plain components, the composition also runs in any component runtime (e.g. Wasmtime).
  wac plug "$CM/hub.wasm" --plug "$CM/temp.wasm" --plug "$CM/door.wasm" --plug "$CM/alert.wasm" -o "$CM/composed.wasm"
  # One memory for all four (no isolation between them, see README), packed to the used extent
  # and declared byte-granular (custom-page-sizes proposal) instead of one 64 KiB page.
  # --share-stack: one shadow stack for all four (sized in components/temp/build.rs). It is also
  # needed for correctness with meld 0.76: without it, shared memory keeps each component's
  # __stack_pointer at its unrebased address, which is only harmless for some instantiation
  # orders (docs/upstream/meld-stack-pointer-not-rebased.md).
  if [[ "$MODULE" == multi ]]; then
    # One memory per component. meld's --memory-page-size needs the packed single memory, so the
    # memories are shrunk to their used extent afterwards (scripts/shrink-memories.py).
    "$MELD" fuse --memory multi --exports world --reproducible -o "$CM/multi.wasm" "$CM/composed.wasm" 2>&1 | grep -E '^(error|Error)' || true
    python3 "$ROOT/scripts/shrink-memories.py" "$CM/multi.wasm" "$OUT/monitors.wasm"
  else
  "$MELD" fuse --memory shared --share-stack --memory-page-size 1 --exports world --reproducible --explain -o "$OUT/monitors.wasm" "$CM/composed.wasm" \
    2>&1 | sed -n '/Boundary strategies/,/boundaries:/p;/placed,/p'
  fi
  # Wasmtime/Pulley baseline (firmware feature `wasmtime`): the composed component, precompiled to
  # pulley32 bytecode with the Wasmtime checkout next to this repository.
  if [[ "$MODULE" == multi ]]; then
    : # the Pulley engine uses build/cm/composed.wasm of the default MODULE
  elif [[ -d "$ROOT/../wasmtime/crates/wasmtime" ]]; then
    cargo build --manifest-path "$ROOT/pulley-precompile/Cargo.toml" --release -q
    "$ROOT/pulley-precompile/target/release/pulley-precompile" "$CM/composed.wasm" "$OUT/monitors.pulley32.cwasm"
  else
    echo "  no ../wasmtime checkout: skipping Pulley; build the firmware with --no-default-features --features wasmi"
  fi
  # Native Thumb-2 Wasmtime (firmware feature `wasmtime-native`), only when asked for: the arm32
  # fork of Wasmtime is fetched from git and built (native-precompile/).
  if [[ "${WASMTIME_NATIVE:-0}" == 1 && "$MODULE" != multi ]]; then
    cargo build --manifest-path "$ROOT/native-precompile/Cargo.toml" --release -q
    "$ROOT/native-precompile/target/release/native-precompile" "$CM/composed.wasm" "$OUT/monitors.thumb.cwasm"
    # The float self-test (firmware/fptest/fptest.wat), compiled with has_fp64=false as well.
    wasm-tools parse "$ROOT/firmware/fptest/fptest.wat" -o "$OUT/fptest.wasm"
    "$ROOT/native-precompile/target/release/native-precompile" "$OUT/fptest.wasm" "$OUT/fptest.thumb.cwasm"
    # The SIMD self-test (firmware/simdtest/simdtest.wat).
    wasm-tools parse "$ROOT/firmware/simdtest/simdtest.wat" -o "$OUT/simdtest.wasm"
    "$ROOT/native-precompile/target/release/native-precompile" "$OUT/simdtest.wasm" "$OUT/simdtest.thumb.cwasm"
  fi
fi
wasm-tools validate --features wasm3,custom-page-sizes "$OUT/monitors.wasm"
wasm-tools print "$OUT/monitors.wasm" > "$OUT/monitors.wat"

echo "== 2/3 synth: AoT to Cortex-M4F (relocatable object, safety-bounds=$SAFETY)"
"$SYNTH" compile "$OUT/monitors.wasm" \
  --target cortex-m4f --relocatable --all-exports \
  --embedder-data-init --embedder-global-init \
  --safety-bounds "$SAFETY" \
  --emit-stack-depth \
  -o "$OUT/monitors.o" 2>&1 | sed 's/\x1b\[[0-9;]*m//g' | grep -v ' INFO '

echo "== 3/3 summary"
printf '  wasm module : %6d bytes\n' "$(stat -c %s "$OUT/monitors.wasm")"
printf '  native .text: %6d bytes (synth output)\n' "0x$(readelf -SW "$OUT/monitors.o" | awk '{for(i=1;i<NF;i++) if($i==".text") print $(i+4)}')"
echo "  next: (cd firmware && cargo run --release)"

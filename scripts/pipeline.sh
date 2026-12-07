#!/usr/bin/env bash
# wasm pipeline: Rust -> wasm core module -> (synth AoT) -> relocatable Thumb-2 object.
# Outputs land in build/ where firmware/build.rs picks them up.
#
#   SAFETY=software|mask|none   synth --safety-bounds (default: software = inline bounds checks)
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
WASM_ARGS=()
if [[ "$BULK_MEMORY" == 0 ]]; then
  # Appended to the rustflags in .cargo/config.toml (cargo merges config arrays). build-std is
  # passed here, not in config, so it cannot leak into the firmware build.
  WASM_ARGS=(--config 'target.wasm32-unknown-unknown.rustflags=["-C", "target-cpu=mvp"]'
             -Zbuild-std=core,alloc,compiler_builtins -Zbuild-std-features=compiler-builtins-mem)
fi
mkdir -p "$OUT"

echo "== 1/3 cargo: monitors-wasm -> wasm32 core module (bulk-memory=$BULK_MEMORY)"
cargo build --manifest-path "$ROOT/Cargo.toml" --release -p monitors-wasm --target wasm32-unknown-unknown "${WASM_ARGS[@]}"
cp "$ROOT/target/wasm32-unknown-unknown/release/monitors_wasm.wasm" "$OUT/monitors.wasm"
wasm-tools validate "$OUT/monitors.wasm"
wasm-tools print "$OUT/monitors.wasm" > "$OUT/monitors.wat"

echo "== 2/3 synth: AoT to Cortex-M4F (relocatable object, safety-bounds=$SAFETY)"
"$SYNTH" compile "$OUT/monitors.wasm" \
  --target cortex-m4f --relocatable --all-exports \
  --embedder-data-init --embedder-global-init \
  --safety-bounds "$SAFETY" \
  --emit-stack-depth \
  -o "$OUT/monitors.o" 2>&1 | grep -v ' INFO '

echo "== 3/3 summary"
printf '  wasm module : %6d bytes\n' "$(stat -c %s "$OUT/monitors.wasm")"
printf '  native .text: %6d bytes (synth output)\n' "0x$(readelf -SW "$OUT/monitors.o" | awk '{for(i=1;i<NF;i++) if($i==".text") print $(i+4)}')"
echo "  next: (cd firmware && cargo run --release)"

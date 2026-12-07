#!/usr/bin/env bash
# wasm pipeline: Rust -> wasm core module -> (synth AoT) -> relocatable Thumb-2 object.
# Outputs land in build/ where firmware/build.rs picks them up.
#
#   SAFETY=software|mask|none   synth --safety-bounds (default: software = inline bounds checks)
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SYNTH="$ROOT/tools/bin/synth"
OUT="$ROOT/build"
SAFETY="${SAFETY:-software}"
mkdir -p "$OUT"

echo "== 1/3 cargo: monitors-wasm -> wasm32 core module"
cargo build --manifest-path "$ROOT/Cargo.toml" --release -p monitors-wasm --target wasm32-unknown-unknown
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

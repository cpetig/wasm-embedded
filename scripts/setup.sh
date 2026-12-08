#!/usr/bin/env bash
# One-time setup: pinned PulseEngine tool binaries (checksum-verified), Rust targets,
# probe-rs, and the third_party/ links to the wohl and relay checkouts.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
EXTSRC="${EXTSRC:-$HOME/extsrc}"
MELD_VERSION=v0.76.0
SYNTH_VERSION=v0.91.0
# synth main past v0.91.0: marshals i64 arguments in AAPCS register pairs (synth#1785), which wohl's
# async glue needs. Built from source until v0.92 is released; set SYNTH_REV= to use the release.
SYNTH_REV="${SYNTH_REV-c840aef4}"
# WAMR, for the comparison engines (firmware features wamr-interp, wamr-aot): runtime sources and
# the matching prebuilt AoT compiler (x86_64 Linux).
WAMR_VERSION=2.4.6
WAMRC_SHA256=e80b2bae235264dd6f30c03b36b85d308de0433a3e8b5c6e3b646b337af923ff

mkdir -p "$ROOT/tools/dl" "$ROOT/tools/bin" "$ROOT/third_party"
specs=("meld:$MELD_VERSION")
if [[ -z "$SYNTH_REV" ]]; then
  specs+=("synth:$SYNTH_VERSION")
  # a git build reports the same version as the release it is based on
  [[ -e "$ROOT/tools/bin/synth.rev" ]] && rm -f "$ROOT/tools/bin/synth" "$ROOT/tools/bin/synth.rev"
fi
for spec in "${specs[@]}"; do
  tool="${spec%%:*}"; ver="${spec##*:}"; dl="$ROOT/tools/dl/$tool"
  asset="$tool-$ver-x86_64-unknown-linux-musl.tar.gz"
  if [[ -x "$ROOT/tools/bin/$tool" ]] && "$ROOT/tools/bin/$tool" --version | grep -q "${ver#v}"; then
    continue
  fi
  mkdir -p "$dl"
  gh release download "$ver" -R "pulseengine/$tool" -D "$dl" --clobber -p "$asset" -p SHA256SUMS.txt
  (cd "$dl" && grep " \(\./\)\?$asset\$" SHA256SUMS.txt | sha256sum -c -)
  tar -xzf "$dl/$asset" -C "$dl"
  find "$dl" -type f -name "$tool" -perm -u+x -exec cp {} "$ROOT/tools/bin/" \;
done
if [[ -n "$SYNTH_REV" && "$(cat "$ROOT/tools/bin/synth.rev" 2>/dev/null)" != "$SYNTH_REV" ]]; then
  cargo install --git https://github.com/pulseengine/synth --rev "$SYNTH_REV" synth-cli \
    --locked --root "$ROOT/tools/synth-git" --force
  cp "$ROOT/tools/synth-git/bin/synth" "$ROOT/tools/bin/synth"
  echo "$SYNTH_REV" > "$ROOT/tools/bin/synth.rev"
fi

for repo in wohl relay; do
  [[ -d "$EXTSRC/$repo" ]] || git clone https://github.com/pulseengine/$repo "$EXTSRC/$repo"
  ln -sfn "$EXTSRC/$repo" "$ROOT/third_party/$repo"
done

wamr="$EXTSRC/wasm-micro-runtime"
[[ -d "$wamr" ]] || git clone --depth 1 --branch "WAMR-$WAMR_VERSION" \
  https://github.com/bytecodealliance/wasm-micro-runtime "$wamr"
if [[ "$(git -C "$wamr" describe --tags --exact-match 2>/dev/null)" != "WAMR-$WAMR_VERSION" ]]; then
  echo "warning: $wamr is not at WAMR-$WAMR_VERSION; the wamr features expect that version" >&2
fi
ln -sfn "$wamr" "$ROOT/third_party/wamr"
if [[ "$("$ROOT/tools/bin/wamrc" --version 2>/dev/null)" != "wamrc $WAMR_VERSION" ]]; then
  asset="wamrc-$WAMR_VERSION-x86_64-ubuntu-22.04.tar.gz"
  mkdir -p "$ROOT/tools/dl/wamrc"
  gh release download "WAMR-$WAMR_VERSION" -R bytecodealliance/wasm-micro-runtime \
    -D "$ROOT/tools/dl/wamrc" --clobber -p "$asset"
  echo "$WAMRC_SHA256  $ROOT/tools/dl/wamrc/$asset" | sha256sum -c -
  tar -xzf "$ROOT/tools/dl/wamrc/$asset" -C "$ROOT/tools/bin" wamrc
fi

rustup target add wasm32-unknown-unknown wasm32-wasip2 thumbv7em-none-eabihf
command -v wasm-tools >/dev/null || cargo install wasm-tools --locked
# wac 0.12.0: composes in --plug order. Its locked dependencies don't build on nightly, hence stable.
if [[ "$(wac --version 2>/dev/null)" != "wac-cli 0.12.0" ]]; then
  rustup toolchain install stable --profile minimal
  cargo +stable install wac-cli --version 0.12.0 --locked --force
fi
command -v probe-rs  >/dev/null || cargo install probe-rs-tools --locked
echo "setup done: $("$ROOT/tools/bin/meld" --version), $("$ROOT/tools/bin/synth" --version)${SYNTH_REV:+ (git $SYNTH_REV)}"

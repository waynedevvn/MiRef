#!/usr/bin/env bash
# Kyomi pictures for the browser's workers -> web/src/wasm/kyomi/. Built for speed with SIMD; a browser without it
# (Safari before 16.4) decodes in the core and adds PNGs as they are.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
OUT="$PWD/web/src/wasm/kyomi"
RUSTFLAGS="-C target-feature=+simd128" CARGO_PROFILE_RELEASE_OPT_LEVEL=3 CARGO_PROFILE_RELEASE_LTO=true \
  wasm-pack build crates/miref-kyomi --target web --release --no-typescript --no-pack --out-dir "$OUT" --out-name kyomi
if command -v wasm-opt >/dev/null; then
  wasm-opt -O3 --all-features "$OUT/kyomi_bg.wasm" -o "$OUT/kyomi_bg.wasm.opt" && mv "$OUT/kyomi_bg.wasm.opt" "$OUT/kyomi_bg.wasm"
fi
rm -f "$OUT/.gitignore"

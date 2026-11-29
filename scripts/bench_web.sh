#!/usr/bin/env bash
# Core speed in the browser (spec 3.1 of the web edit design): crates/miref-web/tests/bench.rs in headless Chrome, built
# with the flags of build_web.sh (opt-level s, fat LTO). Prints the table. Needs wasm-pack and Chrome.
# Env: CARGO_TARGET_DIR as usual (wasm builds land in <target>/wasm32-unknown-unknown/release).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# shellcheck source=web_env.sh
source scripts/web_env.sh

MIREF_BENCH=1 \
CARGO_PROFILE_RELEASE_OPT_LEVEL=s CARGO_PROFILE_RELEASE_LTO=true CARGO_PROFILE_RELEASE_STRIP=false \
  wasm-pack test --headless --chrome --release crates/miref-web --test bench -- --nocapture 2>&1 | tee "${TMPDIR:-/tmp}/bench_web.$$.log"
grep -q 'test result: ok' "${TMPDIR:-/tmp}/bench_web.$$.log" || { echo "bench_web: the bench did not pass" >&2; rm -f "${TMPDIR:-/tmp}/bench_web.$$.log"; exit 1; }
rm -f "${TMPDIR:-/tmp}/bench_web.$$.log"

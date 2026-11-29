#!/usr/bin/env bash
# Verify the gpui desktop shell compiles for x86_64-pc-windows-msvc from macOS via cargo-xwin.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET="x86_64-pc-windows-msvc"

if ! command -v cargo >/dev/null 2>&1 || ! cargo xwin --version >/dev/null 2>&1; then
  echo "cargo-xwin is not installed. Install with:" >&2
  echo "  cargo install cargo-xwin" >&2
  echo "  rustup target add ${TARGET}" >&2
  exit 1
fi

export CARGO_TARGET_DIR="${ROOT}/target/xwin"
cd "${ROOT}/spikes/gpui-native"
exec cargo xwin check --target "${TARGET}" "$@"

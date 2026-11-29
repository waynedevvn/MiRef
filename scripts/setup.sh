#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
YES=0; WEB=0
for arg in "$@"; do
  case "$arg" in
    --yes) YES=1 ;;
    --web) WEB=1 ;;
    -h|--help) echo "Usage: scripts/setup.sh [--web] [--yes]"; exit 0 ;;
    *) echo "Unknown option: $arg" >&2; exit 2 ;;
  esac
done
step() { printf '\n==> %s\n' "$1"; }
hint() { printf '    %s\n' "$1"; }
step "Checking platform"
case "$(uname -s)" in
  Darwin) OS=macOS ;;
  Linux) OS=Linux ;;
  *) echo "This script supports macOS and Linux (use setup.ps1 on Windows)." >&2; exit 1 ;;
esac
echo "Platform: $OS"
step "Checking rustup"
if ! command -v rustup >/dev/null 2>&1; then
  echo "rustup is not installed."
  if (( YES )); then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
    # shellcheck disable=SC1091
    source "$HOME/.cargo/env"
  else
    read -r -p "Install rustup from the official installer now? [y/N] " answer
    if [[ "$answer" =~ ^[Yy]$ ]]; then
      curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
      # shellcheck disable=SC1091
      source "$HOME/.cargo/env"
    else
      echo "Install rustup from https://rustup.rs, then run this script again." >&2
      exit 1
    fi
  fi
else
  echo "rustup: $(rustup --version)"
fi
TOOLCHAIN=1.98
if [[ -f "$ROOT/spikes/gpui-native/rust-toolchain.toml" ]]; then
  parsed="$(sed -n 's/^channel[[:space:]]*=[[:space:]]*"\([^"]*\)"/\1/p' "$ROOT/spikes/gpui-native/rust-toolchain.toml" | head -n 1)"
  [[ -n "$parsed" ]] && TOOLCHAIN="$parsed"
fi
step "Installing Rust toolchain $TOOLCHAIN"
if rustup toolchain list | awk '{print $1}' | grep -qx "$TOOLCHAIN-aarch64-apple-darwin\|$TOOLCHAIN-x86_64-apple-darwin\|$TOOLCHAIN-x86_64-unknown-linux-gnu\|$TOOLCHAIN"; then
  echo "Rust toolchain $TOOLCHAIN is already installed."
else
  rustup toolchain install "$TOOLCHAIN"
fi
if [[ "$OS" == macOS ]]; then
  step "Checking Xcode Command Line Tools"
  if xcode-select -p >/dev/null 2>&1; then
    echo "Xcode Command Line Tools: $(xcode-select -p)"
  else
    echo "Xcode Command Line Tools are missing. Run: xcode-select --install" >&2
    exit 1
  fi
fi
if (( WEB )); then
  step "Checking web prerequisites"
  rustup target add wasm32-unknown-unknown
  if command -v node >/dev/null 2>&1; then
    node_major="$(node -p 'process.versions.node.split(".")[0]')"
    if (( node_major >= 20 )); then echo "Node.js: $(node --version)"; else hint "Node.js >= 20 is required (found $(node --version)); install from https://nodejs.org/"; fi
  else hint "Install Node.js >= 20 from https://nodejs.org/"; fi
  if command -v pnpm >/dev/null 2>&1; then echo "pnpm: $(pnpm --version)"; else hint "pnpm is missing; run 'corepack enable' (or install it from https://pnpm.io/installation)."; fi
  command -v wasm-pack >/dev/null 2>&1 || hint "Install wasm-pack: https://rustwasm.github.io/wasm-pack/installer/"
  command -v wasm-opt >/dev/null 2>&1 || hint "Install wasm-opt from Binaryen: https://github.com/WebAssembly/binaryen/releases"
fi
printf '\nNext: scripts/build.sh\n'

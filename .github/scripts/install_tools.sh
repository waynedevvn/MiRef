#!/usr/bin/env bash
# Install pinned build tools into $RUNNER_TEMP/tools and put them on PATH: install_tools.sh <tool>...
# Every download is checked against its SHA-256.
set -euo pipefail
DIR="$RUNNER_TEMP/tools"; mkdir -p "$DIR/bin"
echo "$DIR/bin" >> "$GITHUB_PATH"
HOST="$(uname -s)-$(uname -m)"
sha256() { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1; }
get() { # <url> <sha256> <path of the binary in the archive>...
  local url="$1" want="$2" tmp; shift 2
  tmp="$(mktemp -d)"
  curl --proto '=https' --tlsv1.2 --retry 5 --retry-all-errors -fsSL "$url" -o "$tmp/a.tar.gz"
  [ "$(sha256 "$tmp/a.tar.gz")" = "$want" ] || { echo "checksum mismatch: $url" >&2; exit 1; }
  tar -xzf "$tmp/a.tar.gz" -C "$tmp"
  local f; for f in "$@"; do install -m 755 "$tmp/$f" "$DIR/bin/"; done
  rm -rf "$tmp"
}
GH=https://github.com
for tool in "$@"; do
  case "$tool:$HOST" in
    wasm-pack:Linux-x86_64)
      get $GH/rustwasm/wasm-pack/releases/download/v0.13.1/wasm-pack-v0.13.1-x86_64-unknown-linux-musl.tar.gz \
        c539d91ccab2591a7e975bcf82c82e1911b03335c80aa83d67ad25ed2ad06539 wasm-pack-v0.13.1-x86_64-unknown-linux-musl/wasm-pack ;;
    wasm-opt:Linux-x86_64)
      get $GH/WebAssembly/binaryen/releases/download/version_124/binaryen-version_124-x86_64-linux.tar.gz \
        0290c3779fedf592b8da0ded3032ff55c41a2b7bfa2d6bf7b7bac6f0e6e28963 binaryen-version_124/bin/wasm-opt ;;
    cargo-xwin:Linux-x86_64)
      get $GH/rust-cross/cargo-xwin/releases/download/v0.23.1/cargo-xwin-v0.23.1.x86_64-unknown-linux-musl.tar.gz \
        c492c6dfb7e5ac0eee586b796e0fc950ba13077e7f0bbb046f445d71790d5360 cargo-xwin ;;
    iroh-relay:Linux-x86_64)
      get $GH/n0-computer/iroh/releases/download/v1.5.0/iroh-relay-v1.5.0-x86_64-unknown-linux-musl.tar.gz \
        935892e4ad570d694f7ad2780f800077b99fd72d9a56ac982792fdd04ef631b4 iroh-relay ;;
    iroh-relay:Darwin-arm64)
      get $GH/n0-computer/iroh/releases/download/v1.5.0/iroh-relay-v1.5.0-aarch64-apple-darwin.tar.gz \
        cd06ef1254000891e6297550aa60b94e0c4af9162bbee36d7284fd31038432df iroh-relay ;;
    iroh-relay:Darwin-x86_64)
      get $GH/n0-computer/iroh/releases/download/v1.5.0/iroh-relay-v1.5.0-x86_64-apple-darwin.tar.gz \
        e02c205d0112bccc29e8776aea792e1ba43bd453e09a430e646a6e8e8e7cb165 iroh-relay ;;
    *) echo "no $tool for $HOST" >&2; exit 1 ;;
  esac
done

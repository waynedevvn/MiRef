#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CRATE_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"
REPO_ROOT="$(cd "$CRATE_DIR/../.." && pwd)"

if [[ -f "$REPO_ROOT/scripts/web_env.sh" ]]; then
    # shellcheck source=/dev/null
    source "$REPO_ROOT/scripts/web_env.sh"
else
    export CC_wasm32_unknown_unknown="${CC_wasm32_unknown_unknown:-/opt/homebrew/opt/llvm/bin/clang}"
    export AR_wasm32_unknown_unknown="${AR_wasm32_unknown_unknown:-/opt/homebrew/opt/llvm/bin/llvm-ar}"
fi

# Locate or install iroh-relay 1.5.0
TOOLS_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}/tools"
find_relay() {
    if [[ -n "${IROH_RELAY:-}" && -x "$IROH_RELAY" ]]; then
        echo "$IROH_RELAY"
    elif command -v iroh-relay >/dev/null 2>&1; then
        command -v iroh-relay
    elif [[ -x "$TOOLS_ROOT/bin/iroh-relay" ]]; then
        echo "$TOOLS_ROOT/bin/iroh-relay"
    elif [[ -x "/tmp/miref-web-arch/relay/bin/iroh-relay" ]]; then
        echo "/tmp/miref-web-arch/relay/bin/iroh-relay"
    else
        return 1
    fi
}

if ! RELAY_BIN="$(find_relay)"; then
    echo "Installing iroh-relay 1.5.0 into $TOOLS_ROOT..." >&2
    cargo install iroh-relay --version 1.5.0 --features server --locked --root "$TOOLS_ROOT"
    RELAY_BIN="$TOOLS_ROOT/bin/iroh-relay"
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/ref-sync-web-test.XXXXXX")"
RELAY_PID=""
HOST_PID=""
cleanup() {
    if [[ -n "$HOST_PID" ]]; then kill "$HOST_PID" 2>/dev/null || true; fi
    if [[ -n "$RELAY_PID" ]]; then kill "$RELAY_PID" 2>/dev/null || true; fi
    rm -rf "$TMP_DIR"
}
trap cleanup EXIT

# Pick a free TCP port for the dev relay so parallel test runs do not collide.
RELAY_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
RELAY_CFG="$TMP_DIR/relay.toml"
cat >"$RELAY_CFG" <<EOF
http_bind_addr = "127.0.0.1:${RELAY_PORT}"
enable_quic_addr_discovery = false
EOF
RELAY_URL="http://127.0.0.1:${RELAY_PORT}"

echo "Starting iroh-relay --dev on $RELAY_URL..."
"$RELAY_BIN" --dev --config-path "$RELAY_CFG" >"$TMP_DIR/relay.log" 2>&1 &
RELAY_PID=$!

for _ in $(seq 1 50); do
    if curl -fsS "$RELAY_URL/ping" >/dev/null 2>&1; then
        break
    fi
    sleep 0.1
done
if ! curl -fsS "$RELAY_URL/ping" >/dev/null 2>&1; then
    echo "iroh-relay failed to start:" >&2
    cat "$TMP_DIR/relay.log" >&2
    exit 1
fi

echo "Building and starting host_peer..."
READY_FILE="$TMP_DIR/ready.env"
cargo build --manifest-path "$REPO_ROOT/Cargo.toml" -p ref-sync --example host_peer
HOST_BIN="${CARGO_TARGET_DIR:-$REPO_ROOT/target}/debug/examples/host_peer"
"$HOST_BIN" "$RELAY_URL" "$READY_FILE" >"$TMP_DIR/host.log" 2>&1 &
HOST_PID=$!

for _ in $(seq 1 150); do
    if [[ -f "$READY_FILE" ]]; then
        break
    fi
    if ! kill -0 "$HOST_PID" 2>/dev/null; then
        echo "host_peer exited early:" >&2
        cat "$TMP_DIR/host.log" >&2
        exit 1
    fi
    sleep 0.1
done
if [[ ! -f "$READY_FILE" ]]; then
    echo "Timed out waiting for host_peer:" >&2
    cat "$TMP_DIR/host.log" >&2
    exit 1
fi

# shellcheck source=/dev/null
source "$READY_FILE"
export MIREF_WEB_TEST_RELAY="$RELAY_URL"
export MIREF_WEB_TEST_TICKET="$TICKET"
export MIREF_WEB_TEST_BOARD="$BOARD"
export MIREF_WEB_TEST_DOC_HASH="$DOC_HASH"
export MIREF_WEB_TEST_BLOB_HASH="$BLOB_HASH"
export MIREF_WEB_TEST_UP_HASH="$UP_HASH"

echo "Running wasm-pack test --headless --chrome on crates/ref-sync..."
# On Apple Silicon macOS, wasm-pack 0.13 downloads an unsigned x86_64 chromedriver,
# which triggers Rosetta + AMFI failures with arm64 Chrome. Fetch matching arm64 chromedriver once.
if [[ "$(uname -s)" == "Darwin" && "$(uname -m)" == "arm64" ]]; then
    CHROME_BIN="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
    if [[ -z "${CHROMEDRIVER:-}" ]] && ! command -v chromedriver >/dev/null 2>&1 && [[ -x "$CHROME_BIN" ]]; then
        CHROME_VER="$("$CHROME_BIN" --version | awk '{print $NF}')"
        DRV_DIR="$TOOLS_ROOT/chromedriver-$CHROME_VER"
        DRV_BIN="$DRV_DIR/chromedriver"
        if [[ ! -x "$DRV_BIN" ]]; then
            echo "Fetching arm64 chromedriver $CHROME_VER into $DRV_DIR..." >&2
            mkdir -p "$DRV_DIR"
            curl -fsSL "https://storage.googleapis.com/chrome-for-testing-public/${CHROME_VER}/mac-arm64/chromedriver-mac-arm64.zip" -o "$TMP_DIR/chromedriver.zip"
            unzip -q -o "$TMP_DIR/chromedriver.zip" -d "$TMP_DIR/chromedriver"
            mv "$TMP_DIR/chromedriver/chromedriver-mac-arm64/chromedriver" "$DRV_BIN"
            chmod +x "$DRV_BIN"
            codesign -f -s - "$DRV_BIN" >/dev/null 2>&1 || true
        fi
        export PATH="$DRV_DIR:$PATH"
        export CHROMEDRIVER="$DRV_BIN"
    fi
fi
if ! wasm-pack test --headless --chrome "$CRATE_DIR"; then
    echo "host_peer log:" >&2
    cat "$TMP_DIR/host.log" >&2
    exit 1
fi
# The native side hashed the blob the browser served.
if ! grep -q "fetched $UP_HASH from the browser, blake3 on disk $UP_HASH" "$TMP_DIR/host.log"; then
    echo "host_peer did not receive the browser's blob intact:" >&2
    cat "$TMP_DIR/host.log" >&2
    exit 1
fi
echo "host_peer received the browser's blob, blake3 $UP_HASH"

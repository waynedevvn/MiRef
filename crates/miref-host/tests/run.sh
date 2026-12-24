#!/usr/bin/env bash
# Run the miref-host tests against a local `iroh-relay --dev` (installed first when missing) and a freshly built `miref-keeper`.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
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

cd "$REPO_ROOT"
# tests/it/keeper.rs starts the keeper binary; cargo does not build another package's binary for this one.
cargo build -p miref-keeper --bin miref-keeper
IROH_RELAY="$RELAY_BIN" cargo test -p miref-host "$@"

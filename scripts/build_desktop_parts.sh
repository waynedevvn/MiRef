#!/usr/bin/env bash
# Build the unsigned desktop binaries of one target into OUT/<target>/, with a build.json that says what they are.
# The release scripts package and sign them (MIREF_PREBUILT), so the heavy compile can run on another machine.
#   scripts/build_desktop_parts.sh <aarch64-apple-darwin|x86_64-apple-darwin|x86_64-pc-windows-msvc> OUT
# Required env: MIREF_VERSION, MIREF_BUILD, MIREF_NOTICE_URL, MIREF_RELEASE_PUBLIC_KEY_HEX, MIREF_OAUTH_CLIENT_ID,
# MIREF_OAUTH_CLIENT_SECRET. Optional: MIREF_WEB_OAUTH_CLIENT_ID, MIREF_OAUTH_LEGACY_CLIENT_IDS, MIREF_DEFAULT_RELAY,
# MIREF_DEFAULT_KEEPER, MIREF_N0_API_KEY. Never prints them. Needs no signing key.
set +x
set -euo pipefail
TARGET="${1:?usage: build_desktop_parts.sh TARGET OUT}"
OUT="${2:?usage: build_desktop_parts.sh TARGET OUT}"
: "${MIREF_VERSION:?Set MIREF_VERSION}" "${MIREF_BUILD:?Set MIREF_BUILD}" "${MIREF_NOTICE_URL:?Set MIREF_NOTICE_URL}"
: "${MIREF_OAUTH_CLIENT_ID:?Set MIREF_OAUTH_CLIENT_ID}" "${MIREF_OAUTH_CLIENT_SECRET:?Set MIREF_OAUTH_CLIENT_SECRET}"
[[ "$MIREF_BUILD" =~ ^[1-9][0-9]*$ ]] || { echo "MIREF_BUILD must be a positive integer" >&2; exit 1; }
[[ "$MIREF_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || { echo "MIREF_VERSION must be semver" >&2; exit 1; }
[[ "${MIREF_RELEASE_PUBLIC_KEY_HEX:-}" =~ ^[0-9a-f]{64}$ ]] || { echo "MIREF_RELEASE_PUBLIC_KEY_HEX must be 64 hex digits" >&2; exit 1; }
[[ "$MIREF_NOTICE_URL" == https://* && "$MIREF_NOTICE_URL" != *\?* && "$MIREF_NOTICE_URL" != *[[:space:]]* ]] \
  || { echo "MIREF_NOTICE_URL must be an https URL without a query string" >&2; exit 1; }
# An empty value is not the same as an unset one for option_env!.
for name in MIREF_WEB_OAUTH_CLIENT_ID MIREF_OAUTH_LEGACY_CLIENT_IDS MIREF_DEFAULT_RELAY MIREF_DEFAULT_KEEPER MIREF_N0_API_KEY; do
  if [[ -z "${!name:-}" ]]; then unset "$name"; fi
done
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
mkdir -p "$OUT/$TARGET"
DEST="$(cd "$OUT/$TARGET" && pwd)"
APP_TARGET="$ROOT/target/parts-app"
HELPER_TARGET="$ROOT/target/parts-helper"
case "$TARGET" in
  *-apple-darwin)
    export MACOSX_DEPLOYMENT_TARGET=12.0
    (cd "$ROOT/spikes/gpui-native" && CARGO_TARGET_DIR="$APP_TARGET" cargo build --locked --release --target "$TARGET")
    (cd "$ROOT" && CARGO_TARGET_DIR="$HELPER_TARGET" cargo build --locked -p miref-updater --release --features studio --target "$TARGET")
    install -m 755 "$APP_TARGET/$TARGET/release/miref-gpui" "$HELPER_TARGET/$TARGET/release/MiRefUpdater" "$DEST/"
    ;;
  x86_64-pc-windows-msvc)
    # The app picks up the static CRT from spikes/gpui-native/.cargo/config.toml; the helper and thumbnail DLL need it too.
    (cd "$ROOT/spikes/gpui-native" && CARGO_TARGET_DIR="$APP_TARGET" cargo xwin build --locked --release --target "$TARGET")
    (cd "$ROOT" && RUSTFLAGS="-C target-feature=+crt-static" CARGO_TARGET_DIR="$HELPER_TARGET" \
      cargo xwin build --locked -p miref-updater -p miref-thumbs-win --release --target "$TARGET")
    install -m 644 "$APP_TARGET/$TARGET/release/miref-gpui.exe" "$HELPER_TARGET/$TARGET/release/MiRefUpdater.exe" \
      "$HELPER_TARGET/$TARGET/release/miref_thumbs_win.dll" "$DEST/"
    ;;
  *) echo "unknown target: $TARGET" >&2; exit 1 ;;
esac
python3 - "$DEST" "$TARGET" "$(git -C "$ROOT" rev-parse HEAD)" <<'PY'
import hashlib, json, os, pathlib, sys
dest, target, commit = pathlib.Path(sys.argv[1]), sys.argv[2], sys.argv[3]
files = {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(dest.iterdir()) if p.name != "build.json"}
info = {"target": target, "commit": commit, "version": os.environ["MIREF_VERSION"], "build": os.environ["MIREF_BUILD"],
        "notice_url": os.environ["MIREF_NOTICE_URL"], "release_public_key": os.environ["MIREF_RELEASE_PUBLIC_KEY_HEX"], "files": files}
(dest / "build.json").write_text(json.dumps(info, indent=2) + "\n")
PY
echo "wrote $TARGET parts"

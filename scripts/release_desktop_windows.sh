#!/usr/bin/env bash
# Cross-build the gpui desktop app for Windows x64 from macOS and zip it as the portable release
# (MiRef.exe + MiRefUpdater.exe + miref_thumbs_win.dll, the layout the updater stages), then wraps the same
# files in an NSIS installer for first installs (needs makensis: `brew install makensis`). The zip stays the
# update payload. Unsigned for now.
# Required env: MIREF_VERSION (semver, e.g. 0.2.0-beta.5), MIREF_BUILD (integer above the live build),
# MIREF_NOTICE_URL (the published signed notice.json URL, baked into the app).
# Reads the release key from ~/.config/miref/release-key.pem and the Google OAuth client from
# MIREF_SECRETS (required; points to the release secrets directory). Never prints them.
# MIREF_PREBUILT=<dir> packages binaries from build_desktop_parts.sh instead of compiling (with MIREF_PARTS_COMMIT, their commit).
# Builds local artifacts only; it never publishes.
set +x
set -euo pipefail
: "${MIREF_VERSION:?Set MIREF_VERSION}" "${MIREF_BUILD:?Set MIREF_BUILD}"
[[ "$MIREF_BUILD" =~ ^[1-9][0-9]*$ ]] || { echo "MIREF_BUILD must be a positive integer" >&2; exit 1; }
[[ "$MIREF_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || { echo "MIREF_VERSION must be semver" >&2; exit 1; }
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
command -v makensis >/dev/null || { echo "makensis not found (brew install makensis)" >&2; exit 1; }
if [[ -z "${MIREF_SECRETS:-}" ]]; then
  echo "MIREF_SECRETS must point to the release secrets directory" >&2
  exit 1
fi
SECRETS="$MIREF_SECRETS"
RELEASE_KEY="$HOME/.config/miref/release-key.pem"
for f in "$RELEASE_KEY" "$SECRETS/google_oauth_client.json"; do
  [[ -r "$f" ]] || { echo "missing a required release or secret file (see packaging/README.md)" >&2; exit 1; }
done
MIREF_RELEASE_PUBLIC_KEY_HEX="$(openssl pkey -in "$RELEASE_KEY" -pubout -outform DER 2>/dev/null | tail -c 32 | xxd -p -c 64)"
[[ "$MIREF_RELEASE_PUBLIC_KEY_HEX" =~ ^[0-9a-f]{64}$ ]] || { echo "could not derive the release public key" >&2; exit 1; }
MIREF_OAUTH_CLIENT_ID="$(python3 -c 'import json,sys;d=json.load(open(sys.argv[1]));d=d.get("installed",d);print(d["client_id"])' "$SECRETS/google_oauth_client.json")"
MIREF_OAUTH_CLIENT_SECRET="$(python3 -c 'import json,sys;d=json.load(open(sys.argv[1]));d=d.get("installed",d);print(d["client_secret"])' "$SECRETS/google_oauth_client.json")"
MIREF_WEB_OAUTH_CLIENT_ID="${MIREF_WEB_OAUTH_CLIENT_ID:-$(tr -d '[:space:]' < "$SECRETS/google_web_client_id.txt" 2>/dev/null || true)}"
export MIREF_VERSION MIREF_BUILD MIREF_RELEASE_PUBLIC_KEY_HEX MIREF_OAUTH_CLIENT_ID MIREF_OAUTH_CLIENT_SECRET MIREF_WEB_OAUTH_CLIENT_ID
LEGACY_OAUTH_JSON="$SECRETS/old-oauth-miref-514910/google_oauth_client.json"
if [[ -r "$LEGACY_OAUTH_JSON" ]]; then
  MIREF_OAUTH_LEGACY_CLIENT_IDS="$(python3 -c 'import json,sys;d=json.load(open(sys.argv[1]));d=d.get("installed",d.get("web",d));print(d["client_id"])' "$LEGACY_OAUTH_JSON")"
  export MIREF_OAUTH_LEGACY_CLIENT_IDS
elif [[ -n "${MIREF_OAUTH_LEGACY_CLIENT_IDS:-}" ]]; then
  export MIREF_OAUTH_LEGACY_CLIENT_IDS
fi
# Notice feed baked into the build (crates/ref-core: option_env!). This script is exported to the public
# repository, so the URL is never hard-coded here: the release environment provides it.
: "${MIREF_NOTICE_URL:?Set MIREF_NOTICE_URL to the published notice.json URL}"
[[ "$MIREF_NOTICE_URL" == https://* && "$MIREF_NOTICE_URL" != *\?* && "$MIREF_NOTICE_URL" != *[[:space:]]* ]] \
  || { echo "MIREF_NOTICE_URL must be an https URL without a query string" >&2; exit 1; }
export MIREF_NOTICE_URL
if [[ -n "${MIREF_N0_API_KEY:-}" ]]; then
  export MIREF_N0_API_KEY
fi

TRIPLE=x86_64-pc-windows-msvc
STAGE="$(mktemp -d "${TMPDIR:-/tmp}/miref-windows-release.XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT
if [[ -n "${MIREF_PREBUILT:-}" ]]; then
  # Binaries from build_desktop_parts.sh, compiled elsewhere: this run only packages them.
  python3 "$ROOT/scripts/check_desktop_parts.py" "$MIREF_PREBUILT" "$TRIPLE"
  APP_BIN="$MIREF_PREBUILT/$TRIPLE"; HELPER_BIN="$APP_BIN"
else
  APP_TARGET="$ROOT/target/xwin"
  HELPER_TARGET="$ROOT/target/xwin-helper"
  # The app picks up the static CRT from spikes/gpui-native/.cargo/config.toml; the helper and thumbnail DLL need it too.
  (cd "$ROOT/spikes/gpui-native" && CARGO_TARGET_DIR="$APP_TARGET" cargo xwin build --release --target "$TRIPLE")
  (cd "$ROOT" && RUSTFLAGS="-C target-feature=+crt-static" CARGO_TARGET_DIR="$HELPER_TARGET" \
    cargo xwin build -p miref-updater -p miref-thumbs-win --release --target "$TRIPLE")
  APP_BIN="$APP_TARGET/$TRIPLE/release"; HELPER_BIN="$HELPER_TARGET/$TRIPLE/release"
fi
install -m 644 "$APP_BIN/miref-gpui.exe" "$STAGE/MiRef.exe"
install -m 644 "$HELPER_BIN/MiRefUpdater.exe" "$STAGE/MiRefUpdater.exe"
install -m 644 "$HELPER_BIN/miref_thumbs_win.dll" "$STAGE/miref_thumbs_win.dll"
OUTPUT="${MIREF_DIST_DIR:-$ROOT/dist/$MIREF_VERSION}"
mkdir -p "$OUTPUT"
ZIP="$OUTPUT/MiRef-${MIREF_VERSION}-windows-x86_64.zip"
rm -f "$ZIP"
(cd "$STAGE" && zip -X -q -9 "$ZIP" MiRef.exe MiRefUpdater.exe miref_thumbs_win.dll)
echo "wrote dist/$MIREF_VERSION/MiRef-${MIREF_VERSION}-windows-x86_64.zip"
SETUP="$OUTPUT/MiRef-${MIREF_VERSION}-windows-x86_64-setup.exe"
rm -f "$SETUP"
# makensis aborts with bad_alloc when no locale is set.
LC_ALL=en_US.UTF-8 makensis -V2 -INPUTCHARSET UTF8 -DVERSION="$MIREF_VERSION" -DSTAGE="$STAGE" -DOUTFILE="$SETUP" \
  "$ROOT/packaging/windows/installer.nsi"
echo "wrote dist/$MIREF_VERSION/MiRef-${MIREF_VERSION}-windows-x86_64-setup.exe"

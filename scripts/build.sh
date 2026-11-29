#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
RUN=0; DEBUG=0
for arg in "$@"; do
  case "$arg" in
    --run) RUN=1 ;;
    --debug) DEBUG=1 ;;
    -h|--help) echo "Usage: scripts/build.sh [--run] [--debug]"; exit 0 ;;
    *) echo "Unknown option: $arg" >&2; exit 2 ;;
  esac
done
cd "$ROOT"
case "$(uname -s)" in
  Darwin)
    command -v cargo >/dev/null 2>&1 || { echo "cargo is missing; run scripts/setup.sh first." >&2; exit 1; }
    if (( DEBUG )); then PROFILE=debug; CARGO_ARGS=(); else PROFILE=release; CARGO_ARGS=(--release); fi
    echo "Building native desktop app${DEBUG:+ (debug)}..."
    env -u MIREF_DEFAULT_RELAY -u MIREF_DEFAULT_KEEPER -u MIREF_KEEPER -u MIREF_N0_API_KEY cargo build "${CARGO_ARGS[@]}" --manifest-path spikes/gpui-native/Cargo.toml
    BIN="$ROOT/spikes/gpui-native/target/$PROFILE/miref-gpui"
    [[ -x "$BIN" ]] || { echo "Built binary not found: $BIN" >&2; exit 1; }
    DIST="$ROOT/dist/local"; APP="$DIST/MiRef.app"
    rm -rf "$APP"; mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
    install -m 755 "$BIN" "$APP/Contents/MacOS/MiRef"
    cp "$ROOT/ico/MR-macOS.icns" "$APP/Contents/Resources/AppIcon.icns"
    cp "$ROOT/LICENSE" "$APP/Contents/Resources/LICENSE"; cp "$ROOT/NOTICE" "$APP/Contents/Resources/NOTICE"; cp "$ROOT/LICENSE-ATTRIBUTION.md" "$APP/Contents/Resources/LICENSE-ATTRIBUTION.md"; cp "$ROOT/LICENSE-INTERNAL-USE" "$APP/Contents/Resources/LICENSE-INTERNAL-USE"
    cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleDisplayName</key><string>MiRef</string><key>CFBundleName</key><string>MiRef</string>
<key>CFBundleExecutable</key><string>MiRef</string><key>CFBundleIdentifier</key><string>app.miref.local</string>
<key>CFBundleIconFile</key><string>AppIcon</string><key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleInfoDictionaryVersion</key><string>6.0</string><key>CFBundleDevelopmentRegion</key><string>en</string>
<key>CFBundleSupportedPlatforms</key><array><string>MacOSX</string></array>
<key>CFBundleShortVersionString</key><string>0.0.0</string><key>CFBundleVersion</key><string>0</string>
<key>LSMinimumSystemVersion</key><string>12.0</string><key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
    plutil -lint "$APP/Contents/Info.plist" >/dev/null
    codesign --force --deep --sign - "$APP" >/dev/null
    echo "Built unsigned local app: $APP"
    echo "Open it with: open $APP"
    echo "Gatekeeper may warn because this local app is ad-hoc signed; use Open from Finder or xattr -dr com.apple.quarantine."
    if (( RUN )); then open "$APP"; fi
    ;;
  Linux)
    echo "Linux supports the core tests and web build; the desktop app targets macOS/Windows only."
    cargo test -p ref-core
    cargo test -p ref-sync
    ;;
  *) echo "Unsupported platform: $(uname -s)" >&2; exit 1 ;;
esac

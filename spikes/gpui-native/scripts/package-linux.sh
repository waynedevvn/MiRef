#!/usr/bin/env bash
# Package a built Linux `miref-gpui` binary into:
#   1. An AppImage-ready AppDir (`<out>/MiRef.AppDir`) with `.desktop`, MIME XML, icon, and `AppRun`
#   2. A portable `.tar.gz` archive (`<out>/MiRef-<version>-linux-<arch>.tar.gz`)
# Optionally invokes `appimagetool` if available and `BUILD_APPIMAGE=1` is set.
#
# Usage:
#   spikes/gpui-native/scripts/package-linux.sh [--binary PATH] [--arch x86_64|aarch64] [--version VER] [--out DIR]
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$APP_DIR/../.." && pwd)"

VERSION="${MIREF_VERSION:-0.2.0}"
ARCH="${MIREF_ARCH:-$(uname -m)}"
BINARY="${MIREF_BINARY:-}"
OUT_DIR="${MIREF_DIST_DIR:-$REPO_ROOT/dist/$VERSION}"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --binary) BINARY="$2"; shift 2 ;;
    --arch) ARCH="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --out) OUT_DIR="$2"; shift 2 ;;
    -h|--help)
      sed -n '2,9p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
done

case "$ARCH" in
  x86_64|amd64) ARCH="x86_64"; TARGET_TRIPLE="x86_64-unknown-linux-gnu" ;;
  aarch64|arm64) ARCH="aarch64"; TARGET_TRIPLE="aarch64-unknown-linux-gnu" ;;
  *)
    echo "Unsupported architecture: $ARCH (expected x86_64 or aarch64)" >&2
    exit 1
    ;;
esac

if [[ -z "$BINARY" ]]; then
  TARGET_DIR="${CARGO_TARGET_DIR:-$APP_DIR/target}"
  BINARY="$TARGET_DIR/$TARGET_TRIPLE/release/miref-gpui"
fi

if [[ ! -f "$BINARY" ]]; then
  echo "Linux binary not found at: $BINARY" >&2
  echo "Build it first with:" >&2
  echo "  (cd spikes/gpui-native && cargo build --release --target $TARGET_TRIPLE)" >&2
  exit 1
fi

ICON_PNG="$REPO_ROOT/packaging/icon.png"
ICON_SVG="$APP_DIR/assets/miref-mark.svg"
if [[ ! -f "$ICON_PNG" ]]; then
  echo "Missing app icon: $ICON_PNG" >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
APPDIR="$OUT_DIR/MiRef.AppDir"
rm -rf "$APPDIR"

mkdir -p \
  "$APPDIR/usr/bin" \
  "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/icons/hicolor/512x512/apps" \
  "$APPDIR/usr/share/icons/hicolor/scalable/apps" \
  "$APPDIR/usr/share/mime/packages"

install -m 755 "$BINARY" "$APPDIR/usr/bin/miref"
install -m 644 "$ICON_PNG" "$APPDIR/usr/share/icons/hicolor/512x512/apps/miref.png"
install -m 644 "$ICON_PNG" "$APPDIR/miref.png"
ln -sf miref.png "$APPDIR/.DirIcon"
if [[ -f "$ICON_SVG" ]]; then
  install -m 644 "$ICON_SVG" "$APPDIR/usr/share/icons/hicolor/scalable/apps/miref.svg"
fi

cat > "$APPDIR/usr/share/applications/miref.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=MiRef
GenericName=Reference Board
Comment=Infinite canvas reference board for artists and designers
Exec=miref %F
Icon=miref
Terminal=false
Categories=Graphics;2DGraphics;Viewer;
MimeType=application/x-miref-board;application/x-pureref-board;
StartupNotify=true
StartupWMClass=miref
EOF
cp "$APPDIR/usr/share/applications/miref.desktop" "$APPDIR/miref.desktop"

cat > "$APPDIR/usr/share/mime/packages/miref.xml" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<mime-info xmlns="http://www.freedesktop.org/standards/shared-mime-info">
  <mime-type type="application/x-miref-board">
    <comment>MiRef reference board</comment>
    <glob pattern="*.mir"/>
    <icon name="miref"/>
  </mime-type>
  <mime-type type="application/x-pureref-board">
    <comment>PureRef reference board</comment>
    <glob pattern="*.pur"/>
    <icon name="miref"/>
  </mime-type>
</mime-info>
EOF

cat > "$APPDIR/AppRun" <<'EOF'
#!/usr/bin/env sh
set -eu
HERE="$(dirname "$(readlink -f "$0")")"
export XDG_DATA_DIRS="${HERE}/usr/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
exec "${HERE}/usr/bin/miref" "$@"
EOF
chmod 755 "$APPDIR/AppRun"

STAGE_NAME="MiRef-${VERSION}-linux-${ARCH}"
STAGE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/miref-linux-pkg.XXXXXX")"
trap 'rm -rf "$STAGE_DIR"' EXIT

mkdir -p "$STAGE_DIR/$STAGE_NAME/share/applications" \
  "$STAGE_DIR/$STAGE_NAME/share/icons/hicolor/512x512/apps" \
  "$STAGE_DIR/$STAGE_NAME/share/icons/hicolor/scalable/apps" \
  "$STAGE_DIR/$STAGE_NAME/share/mime/packages"

install -m 755 "$BINARY" "$STAGE_DIR/$STAGE_NAME/miref"
install -m 644 "$APPDIR/usr/share/applications/miref.desktop" \
  "$STAGE_DIR/$STAGE_NAME/share/applications/miref.desktop"
install -m 644 "$ICON_PNG" \
  "$STAGE_DIR/$STAGE_NAME/share/icons/hicolor/512x512/apps/miref.png"
if [[ -f "$ICON_SVG" ]]; then
  install -m 644 "$ICON_SVG" \
    "$STAGE_DIR/$STAGE_NAME/share/icons/hicolor/scalable/apps/miref.svg"
fi
install -m 644 "$APPDIR/usr/share/mime/packages/miref.xml" \
  "$STAGE_DIR/$STAGE_NAME/share/mime/packages/miref.xml"

TARBALL="$OUT_DIR/${STAGE_NAME}.tar.gz"
rm -f "$TARBALL"
tar -C "$STAGE_DIR" -czf "$TARBALL" "$STAGE_NAME"

echo "Created AppDir:  $APPDIR"
echo "Created tarball: $TARBALL"

if [[ "${BUILD_APPIMAGE:-0}" == "1" ]]; then
  if command -v appimagetool >/dev/null 2>&1; then
    APPIMAGE="$OUT_DIR/${STAGE_NAME}.AppImage"
    ARCH="$ARCH" appimagetool "$APPDIR" "$APPIMAGE"
    echo "Created AppImage: $APPIMAGE"
  else
    echo "appimagetool not found on PATH; skipping .AppImage generation (AppDir is ready)." >&2
  fi
fi

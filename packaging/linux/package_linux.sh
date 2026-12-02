#!/usr/bin/env bash
# Build a .deb and/or .rpm from an already built Linux binary. Local artifacts only; it never
# publishes and never builds the app itself (build spikes/gpui-native first).
#
#   MIREF_VERSION=0.2.0 MIREF_BIN=/path/to/miref-gpui bash packaging/linux/package_linux.sh [deb] [rpm]
#
# With no argument both formats are built when their tool exists (dpkg-deb, rpmbuild).
# Output: dist/<version>/miref_<version>_amd64.deb and miref-<version>-1.x86_64.rpm
set -euo pipefail
: "${MIREF_VERSION:?Set MIREF_VERSION}" "${MIREF_BIN:?Set MIREF_BIN to the built miref-gpui binary}"
[[ "$MIREF_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || { echo "MIREF_VERSION must be semver" >&2; exit 1; }
[[ -x "$MIREF_BIN" ]] || { echo "MIREF_BIN is not an executable file" >&2; exit 1; }
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT="${MIREF_DIST_DIR:-$ROOT/dist/$MIREF_VERSION}"
FORMATS=("$@"); [[ ${#FORMATS[@]} -gt 0 ]] || FORMATS=(deb rpm)
mkdir -p "$OUT"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/miref-linux-pkg.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

TREE="$WORK/tree"
install -Dm755 "$MIREF_BIN" "$TREE/usr/bin/miref"
install -Dm644 "$ROOT/packaging/icon.png" "$TREE/usr/share/icons/hicolor/512x512/apps/miref.png"
install -d "$TREE/usr/share/applications" "$TREE/usr/share/mime/packages"
cat > "$TREE/usr/share/applications/miref.desktop" <<D
[Desktop Entry]
Type=Application
Name=MiRef
Comment=Reference board
Exec=miref %F
Icon=miref
Categories=Graphics;
MimeType=application/x-miref-board;
Terminal=false
D
# Only .mir is associated; .pur stays with whatever the user chose (never claimed).
cat > "$TREE/usr/share/mime/packages/miref.xml" <<D
<?xml version="1.0" encoding="UTF-8"?>
<mime-info xmlns="http://www.freedesktop.org/standards/shared-mime-info">
  <mime-type type="application/x-miref-board">
    <comment>MiRef board</comment>
    <glob pattern="*.mir"/>
  </mime-type>
</mime-info>
D

build_deb() {
  command -v dpkg-deb >/dev/null || { echo "dpkg-deb not found, skipping .deb" >&2; return 0; }
  local d="$WORK/deb"; cp -R "$TREE" "$d"; install -d "$d/DEBIAN"
  cat > "$d/DEBIAN/control" <<D
Package: miref
Version: $MIREF_VERSION
Architecture: amd64
Maintainer: MiRef <noreply@invalid>
Section: graphics
Priority: optional
Description: MiRef reference board
 Infinite canvas for reference images and notes.
D
  dpkg-deb --root-owner-group --build "$d" "$OUT/miref_${MIREF_VERSION}_amd64.deb" >/dev/null
  echo "wrote $OUT/miref_${MIREF_VERSION}_amd64.deb"
}

build_rpm() {
  command -v rpmbuild >/dev/null || { echo "rpmbuild not found, skipping .rpm" >&2; return 0; }
  local top="$WORK/rpm"; mkdir -p "$top"/{BUILD,RPMS,SPECS}
  # rpm versions cannot hold '-': 0.2.0-beta.4 becomes 0.2.0~beta.4
  local rver="${MIREF_VERSION/-/~}"
  cat > "$top/SPECS/miref.spec" <<D
Name: miref
Version: $rver
Release: 1
Summary: MiRef reference board
License: PolyForm-Noncommercial-1.0.0
BuildArch: x86_64
AutoReqProv: no
%description
Infinite canvas for reference images and notes.
%install
cp -a $TREE/. %{buildroot}/
%files
/usr/bin/miref
/usr/share/applications/miref.desktop
/usr/share/icons/hicolor/512x512/apps/miref.png
/usr/share/mime/packages/miref.xml
D
  rpmbuild --quiet --define "_topdir $top" --target x86_64 -bb "$top/SPECS/miref.spec"
  cp "$top"/RPMS/x86_64/*.rpm "$OUT/"
  echo "wrote $OUT/$(basename "$top"/RPMS/x86_64/*.rpm)"
}

for f in "${FORMATS[@]}"; do
  case "$f" in deb) build_deb ;; rpm) build_rpm ;; *) echo "unknown format $f" >&2; exit 1 ;; esac
done

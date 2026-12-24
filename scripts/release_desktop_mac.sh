#!/usr/bin/env bash
# Build, sign and notarize the gpui desktop app as a universal MiRef.dmg.
# It replaces MiRef Studio in place: same bundle id (app.miref.studio), executable name (miref-studio)
# and Studio-mode MiRefUpdater, so Studio users update through update-studio-macos.json.
# Required env: MIREF_VERSION (semver, e.g. 0.2.0-beta.4), MIREF_BUILD (integer above the live build),
# MIREF_NOTICE_URL (the published signed notice.json URL, baked into the app).
# Reads the signing keychain from ~/.config/miref/apple-signing, the release key from ~/.config/miref/release-key.pem,
# notary and Google OAuth values from MIREF_SECRETS (required; points to the release secrets directory). Never prints them.
# MIREF_PREBUILT=<dir> packages binaries from build_desktop_parts.sh instead of compiling (with MIREF_PARTS_COMMIT, their commit).
# Builds local artifacts only; it never publishes. MIREF_LOCAL_TEST_APP=1 stops after signing (no notarization).
set +x
set -euo pipefail
: "${MIREF_VERSION:?Set MIREF_VERSION}" "${MIREF_BUILD:?Set MIREF_BUILD}"
[[ "$MIREF_BUILD" =~ ^[1-9][0-9]*$ ]] || { echo "MIREF_BUILD must be a positive integer" >&2; exit 1; }
[[ "$MIREF_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || { echo "MIREF_VERSION must be semver" >&2; exit 1; }
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ -z "${MIREF_SECRETS:-}" ]]; then
  echo "MIREF_SECRETS must point to the release secrets directory" >&2
  exit 1
fi
SECRETS="$MIREF_SECRETS"
SIGN_DIR="$HOME/.config/miref/apple-signing"
SIGNING_KEYCHAIN="$SIGN_DIR/signing.keychain-db"
RELEASE_KEY="$HOME/.config/miref/release-key.pem"
for f in "$SIGNING_KEYCHAIN" "$SIGN_DIR/keychain-password" "$RELEASE_KEY" "$SECRETS/apple_notarization.env" "$SECRETS/google_oauth_client.json"; do
  [[ -r "$f" ]] || { echo "missing a required signing or secret file (see packaging/README.md)" >&2; exit 1; }
done

set -a
# shellcheck disable=SC1091
source "$SECRETS/apple_notarization.env"
set +a
: "${MIREF_NOTARY_KEY_PATH:?notary env must set MIREF_NOTARY_KEY_PATH}" "${MIREF_NOTARY_KEY_ID:?notary env must set MIREF_NOTARY_KEY_ID}"
NOTARY=(--key "$MIREF_NOTARY_KEY_PATH" --key-id "$MIREF_NOTARY_KEY_ID")
[[ -n "${MIREF_NOTARY_ISSUER:-}" ]] && NOTARY+=(--issuer "$MIREF_NOTARY_ISSUER")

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

security unlock-keychain -p "$(cat "$SIGN_DIR/keychain-password")" "$SIGNING_KEYCHAIN"
SIGNING_IDENTITY="$(security find-identity -v -p codesigning "$SIGNING_KEYCHAIN" | sed -n 's/.*"\(Developer ID Application: [^"]*\)".*/\1/p')"
[[ -n "$SIGNING_IDENTITY" && "$SIGNING_IDENTITY" != *$'\n'* ]] || { echo "expected one Developer ID Application identity" >&2; exit 1; }
xcrun notarytool history "${NOTARY[@]}" --output-format json >/dev/null

STAGE="$(mktemp -d "${TMPDIR:-/tmp}/miref-desktop-release.XXXXXX")"
ORIGINAL_KEYCHAINS=()
while IFS= read -r k; do ORIGINAL_KEYCHAINS+=("$k"); done < <(security list-keychains -d user | sed -n 's/^[[:space:]]*"\(.*\)"$/\1/p')
cleanup() { security list-keychains -d user -s "${ORIGINAL_KEYCHAINS[@]}"; rm -rf "$STAGE"; }
trap cleanup EXIT
security list-keychains -d user -s "${ORIGINAL_KEYCHAINS[@]}" "$SIGNING_KEYCHAIN"

if [[ -n "${MIREF_PREBUILT:-}" ]]; then
  # Binaries from build_desktop_parts.sh, compiled elsewhere: this run only packages, signs and notarizes them.
  python3 "$ROOT/scripts/check_desktop_parts.py" "$MIREF_PREBUILT" aarch64-apple-darwin x86_64-apple-darwin
  for bin in miref-gpui MiRefUpdater; do
    lipo -create -output "$STAGE/$bin" "$MIREF_PREBUILT/aarch64-apple-darwin/$bin" "$MIREF_PREBUILT/x86_64-apple-darwin/$bin"
  done
  mv "$STAGE/miref-gpui" "$STAGE/miref-studio"
else
  APP_TARGET="$ROOT/spikes/gpui-native/target"
  HELPER_TARGET="$ROOT/target/studio-helper"
  for triple in aarch64-apple-darwin x86_64-apple-darwin; do
    (cd "$ROOT/spikes/gpui-native" && MACOSX_DEPLOYMENT_TARGET=12.0 cargo build --release --target "$triple")
    CARGO_TARGET_DIR="$HELPER_TARGET" MACOSX_DEPLOYMENT_TARGET=12.0 cargo build -p miref-updater --release --features studio --target "$triple"
  done
  lipo -create -output "$STAGE/miref-studio" "$APP_TARGET/aarch64-apple-darwin/release/miref-gpui" "$APP_TARGET/x86_64-apple-darwin/release/miref-gpui"
  lipo -create -output "$STAGE/MiRefUpdater" "$HELPER_TARGET/aarch64-apple-darwin/release/MiRefUpdater" "$HELPER_TARGET/x86_64-apple-darwin/release/MiRefUpdater"
fi

THUMB_SRC="$ROOT/spikes/gpui-native/platform-ext/macos/MiRefThumbnail"
MACOS_SDK="$(xcrun --sdk macosx --show-sdk-path)"
for arch in arm64 x86_64; do
  xcrun swiftc -O -parse-as-library -application-extension \
    -module-name MiRefThumbnail \
    -target "${arch}-apple-macos12.0" -sdk "$MACOS_SDK" \
    -Xlinker -e -Xlinker _NSExtensionMain \
    -framework Foundation -framework QuickLookThumbnailing \
    -framework CoreGraphics -framework ImageIO \
    "$THUMB_SRC/ThumbnailProvider.swift" "$THUMB_SRC/ZipReader.swift" \
    -o "$STAGE/MiRefThumbnail-${arch}"
done
lipo -create -output "$STAGE/MiRefThumbnail" "$STAGE/MiRefThumbnail-arm64" "$STAGE/MiRefThumbnail-x86_64"

SHORT="${MIREF_VERSION%%-*}"
APP="$STAGE/payload/MiRef.app"
THUMB_EXT="$APP/Contents/PlugIns/MiRefThumbnail.appex"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$APP/Contents/Helpers" "$THUMB_EXT/Contents/MacOS"
install -m 755 "$STAGE/miref-studio" "$APP/Contents/MacOS/miref-studio"
install -m 755 "$STAGE/MiRefUpdater" "$APP/Contents/Helpers/MiRefUpdater"
install -m 755 "$STAGE/MiRefThumbnail" "$THUMB_EXT/Contents/MacOS/MiRefThumbnail"
cp "$THUMB_SRC/Info.plist" "$THUMB_EXT/Contents/Info.plist"
plutil -replace CFBundleIdentifier -string "app.miref.studio.thumbnail" "$THUMB_EXT/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "${SHORT}" "$THUMB_EXT/Contents/Info.plist"
plutil -replace CFBundleVersion -string "${MIREF_BUILD}" "$THUMB_EXT/Contents/Info.plist"
plutil -lint "$THUMB_EXT/Contents/Info.plist" >/dev/null
cp "$ROOT/ico/MR-macOS.icns" "$APP/Contents/Resources/AppIcon.icns"
cp "$ROOT/LICENSE" "$APP/Contents/Resources/LICENSE"
cp "$ROOT/NOTICE" "$APP/Contents/Resources/NOTICE"
cp "$ROOT/LICENSE-ATTRIBUTION.md" "$APP/Contents/Resources/LICENSE-ATTRIBUTION.md"
cp "$ROOT/LICENSE-INTERNAL-USE" "$APP/Contents/Resources/LICENSE-INTERNAL-USE"
cp "$ROOT/THIRD_PARTY_NOTICES.md" "$APP/Contents/Resources/THIRD_PARTY_NOTICES.md"
cat >"$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key><string>en</string>
	<key>CFBundleDisplayName</key><string>MiRef</string>
	<key>CFBundleName</key><string>MiRef</string>
	<key>CFBundleExecutable</key><string>miref-studio</string>
	<key>CFBundleIconFile</key><string>AppIcon</string>
	<key>CFBundleIdentifier</key><string>app.miref.studio</string>
	<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>${SHORT}</string>
	<key>CFBundleVersion</key><string>${MIREF_BUILD}</string>
	<key>LSMinimumSystemVersion</key><string>12.0</string>
	<key>NSHighResolutionCapable</key><true/>
	<key>LSApplicationCategoryType</key><string>public.app-category.graphics-design</string>
	<key>NSHumanReadableCopyright</key><string>© 2026 Wayne. PolyForm Noncommercial 1.0.0 or Internal Use 1.0.0. https://miref.e18.us</string>
	<key>CFBundleDocumentTypes</key>
	<array>
		<dict>
			<key>CFBundleTypeExtensions</key>
			<array>
				<string>mir</string>
			</array>
			<key>CFBundleTypeName</key><string>MiRef Board</string>
			<key>CFBundleTypeRole</key><string>Editor</string>
			<key>LSHandlerRank</key><string>Owner</string>
			<key>LSItemContentTypes</key>
			<array>
				<string>us.e18.miref.board</string>
			</array>
		</dict>
		<dict>
			<key>CFBundleTypeExtensions</key>
			<array>
				<string>pur</string>
			</array>
			<key>CFBundleTypeName</key><string>Reference Board</string>
			<key>CFBundleTypeRole</key><string>Editor</string>
			<key>LSHandlerRank</key><string>Default</string>
			<key>LSItemContentTypes</key>
			<array>
				<string>us.e18.miref.pur</string>
			</array>
		</dict>
	</array>
	<key>CFBundleURLTypes</key>
	<array>
		<dict>
			<key>CFBundleURLName</key><string>us.e18.miref.link</string>
			<key>CFBundleURLSchemes</key>
			<array>
				<string>miref</string>
			</array>
		</dict>
	</array>
	<key>UTExportedTypeDeclarations</key>
	<array>
		<dict>
			<key>UTTypeConformsTo</key>
			<array>
				<string>public.data</string>
				<string>public.content</string>
			</array>
			<key>UTTypeDescription</key><string>MiRef Board</string>
			<key>UTTypeIdentifier</key><string>us.e18.miref.board</string>
			<key>UTTypeTagSpecification</key>
			<dict>
				<key>public.filename-extension</key>
				<array>
					<string>mir</string>
				</array>
				<key>public.mime-type</key><string>application/x-miref</string>
			</dict>
		</dict>
	</array>
	<key>UTImportedTypeDeclarations</key>
	<array>
		<dict>
			<key>UTTypeConformsTo</key>
			<array>
				<string>public.data</string>
			</array>
			<key>UTTypeDescription</key><string>Reference Board</string>
			<key>UTTypeIdentifier</key><string>us.e18.miref.pur</string>
			<key>UTTypeTagSpecification</key>
			<dict>
				<key>public.filename-extension</key>
				<array>
					<string>pur</string>
				</array>
			</dict>
		</dict>
	</array>
</dict>
</plist>
EOF
plutil -lint "$APP/Contents/Info.plist" >/dev/null

# Sign nested code first; no --deep.
codesign --force --options runtime --timestamp --sign "$SIGNING_IDENTITY" --keychain "$SIGNING_KEYCHAIN" \
  --entitlements "$THUMB_SRC/MiRefThumbnail.entitlements" "$THUMB_EXT" >/dev/null 2>&1
codesign --force --options runtime --timestamp --sign "$SIGNING_IDENTITY" --keychain "$SIGNING_KEYCHAIN" \
  --identifier app.miref.studio.updater "$APP/Contents/Helpers/MiRefUpdater" >/dev/null 2>&1
codesign --force --options runtime --timestamp --sign "$SIGNING_IDENTITY" --keychain "$SIGNING_KEYCHAIN" "$APP" >/dev/null 2>&1
codesign --verify --deep --strict --all-architectures "$APP"
if [[ "${MIREF_LOCAL_TEST_APP:-}" == "1" ]]; then
  # Signed but not notarized: only for local update tests, launched directly (never shipped).
  OUTPUT="${MIREF_DIST_DIR:-$ROOT/dist/$MIREF_VERSION}/local-test"
  rm -rf "$OUTPUT"; mkdir -p "$OUTPUT"; ditto "$APP" "$OUTPUT/MiRef.app"
  echo "wrote local test app $OUTPUT/MiRef.app"; exit 0
fi
notarize() {
  xcrun notarytool submit "$1" "${NOTARY[@]}" --wait --timeout 20m --output-format json >"$STAGE/notary.json" 2>"$STAGE/notary-error.txt"
  [[ "$(plutil -extract status raw -o - "$STAGE/notary.json")" == "Accepted" ]] || { echo "notarization was not accepted" >&2; return 1; }
}
ditto -c -k --keepParent "$APP" "$STAGE/MiRef.zip"
notarize "$STAGE/MiRef.zip"
xcrun stapler staple "$APP" >/dev/null
xcrun stapler validate "$APP" >/dev/null
spctl --assess --type execute "$APP"
ln -s /Applications "$STAGE/payload/Applications"
hdiutil create -volname MiRef -srcfolder "$STAGE/payload" -format UDZO "$STAGE/MiRef.dmg" >/dev/null
codesign --timestamp --sign "$SIGNING_IDENTITY" --keychain "$SIGNING_KEYCHAIN" "$STAGE/MiRef.dmg" >/dev/null 2>&1
notarize "$STAGE/MiRef.dmg"
xcrun stapler staple "$STAGE/MiRef.dmg" >/dev/null
xcrun stapler validate "$STAGE/MiRef.dmg" >/dev/null
spctl --assess --type open --context context:primary-signature "$STAGE/MiRef.dmg"
OUTPUT="${MIREF_DIST_DIR:-$ROOT/dist/$MIREF_VERSION}"
mkdir -p "$OUTPUT"
mv "$STAGE/MiRef.dmg" "$OUTPUT/MiRef-${MIREF_VERSION}-macos.dmg"
echo "wrote dist/$MIREF_VERSION/MiRef-${MIREF_VERSION}-macos.dmg"

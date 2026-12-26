#!/usr/bin/env bash
# Checks for the web viewer and editor: wasm32 cargo check, wire snapshot, document schema freeze, editor panel lists,
# logic-leak search, wasm and JS size budgets, pnpm check.
# WASM_BUDGET_BYTES overrides the brotli budget of the wasm file (default 3.43 MiB, as build_web.sh), JS_BR_LIMIT that of all JS and CSS
# (default 0.455 MB, as build_web.sh); SKIP_BUILD=1 reuses the newest dist/web build.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# shellcheck source=web_env.sh
source scripts/web_env.sh
BUDGET="${WASM_BUDGET_BYTES:-${WASM_BR_LIMIT:-3600000}}" # the same limit as build_web.sh
JS_BUDGET="${JS_BR_LIMIT:-455000}"

step() { printf '\n== %s\n' "$*"; }

step "wasm32 cargo check"
for c in ref-core ref-scene ref-sync ref-keep ref-model miref-web; do
  echo "-- $c"
  cargo check -p "$c" --target wasm32-unknown-unknown
done

step "wire snapshot (no wire change, e18ref/2)"
cargo test -p ref-sync wire_snapshot

step "document schema freeze (spec 6.11)"
cargo test -p ref-editor --test schema_frozen

step "editor panel lists agree (miref-web, ref-core test, web/src/app/edit.ts)"
python3 scripts/check_editor_panels.py

step "logic-leak search over web/src"
# TS draws, maps input and stores bytes. Link parsing, access/role checks, hit tests and camera maths live in the core.
FORBIDDEN='miref://|e18ref|/b/[A-Za-z0-9_-]|[?&]peer=|new URL\(|URLSearchParams|location\.(hash|href)|\bhitTest|\bhit_test|\bisOwner\b|\bisGuest\b|\bcanEdit\b|\bcanView\b|\bpermission|\bscreenToWorld|\bworldToScreen|\bfitToView\b|\bticket\b'
# Allowed matches: Vite's module-worker pattern for the image decoder and media worker (bundler idioms, not link parsing),
# and the one scheme gate of a URL import in media/index.ts (`new URL(url).protocol === 'https:'`: the browser refuses
# to fetch other schemes for the core; the core still decides what the fetched bytes are), and the folder embed.html
# is served from (its own assets, no board link). Anything else is a leak.
WORKER_LINE="^web/src/(canvas/textures\.ts:[0-9]+: *const w = new Worker\(new URL\('\./decode\.worker\.ts'|media/workerPool\.ts:[0-9]+: *const w = new Worker\(new URL\('\./media\.worker\.ts'), import\.meta\.url\), \{ type: 'module' \}\);$|^web/src/media/index\.ts:[0-9]+: *try \{ secure = new URL\(url\)\.protocol === 'https:'; \} catch \{ /\* not a URL \*/ \}$|^web/src/embed\.ts:[0-9]+: *const viewer = await mountViewer\(.*, new URL\('\./', document\.baseURI\)\.href,$"
if grep -rnE --include='*.ts' --include='*.svelte' --include='*.js' --exclude-dir=wasm --exclude-dir=node_modules "$FORBIDDEN" web/src \
  | grep -vE "$WORKER_LINE"; then
  echo "check_web: forbidden feature logic found in web/src (see above)" >&2
  exit 1
fi
# The editor's shell folders hold no feature decisions: no layout, hit-test or snapping words and no file-type
# sniffing (the core decides which file is accepted and what it is). Comment lines are not code. media/heic.ts is
# the one browser-only converter (a phone's HEIC photo to JPEG before it reaches the core), so file types are its job.
STRICT='\b(snap(ping|To)?|guides?|alignment|hit[-_ ]?test|intersects?|overlaps?|collides?|collision|layout)\b|image/(png|jpe?g|webp|gif|avif|tiff)|\.(jpe?g|png|gif|webp|avif|tiff?|mp4|mov|webm)\b|\b(magic ?bytes|file ?type|sniff)'
if grep -rnEi --include='*.ts' --include='*.svelte' --include='*.js' --exclude-dir=node_modules --exclude=heic.ts "$STRICT" \
    web/src/text web/src/media web/src/overlay \
  | grep -vE '^[^:]+:[0-9]+: *(//|/?\*)'; then
  echo "check_web: layout, hit-test, snapping or file-type logic in web/src/text, media or overlay (see above)" >&2
  exit 1
fi
echo "ok"

step "wasm size budget (brotli <= $BUDGET bytes)"
if [ "${SKIP_BUILD:-0}" != 1 ]; then bash scripts/build_web.sh >/dev/null; fi
# The newest real build: dist/web also holds the /b/ page folder (no manifest), which is not a build.
MANIFEST="$(ls -t dist/web/*/manifest.json 2>/dev/null | head -1)"
[ -n "$MANIFEST" ] || { echo "check_web: no dist/web build (no manifest.json)" >&2; exit 1; }
BUILD_DIR="$(dirname "$MANIFEST")"
WASM_BR="$(find "$BUILD_DIR" -name 'miref_web*.wasm.br' | head -1)"
[ -n "$WASM_BR" ] || { echo "check_web: no .wasm.br in $BUILD_DIR" >&2; exit 1; }
SIZE="$(wc -c <"$WASM_BR" | tr -d ' ')"
echo "$WASM_BR: $SIZE bytes (budget $BUDGET)"
if [ "$SIZE" -gt "$BUDGET" ]; then
  echo "check_web: wasm over budget" >&2
  exit 1
fi

step "JS and CSS size budget (brotli total <= $JS_BUDGET bytes)"
JS_SIZE=0
while IFS= read -r f; do
  JS_SIZE=$((JS_SIZE + $(wc -c <"$f" | tr -d ' ')))
done < <(find "$BUILD_DIR" \( -name '*.js.br' -o -name '*.css.br' \))
echo "$BUILD_DIR: JS and CSS $JS_SIZE bytes (budget $JS_BUDGET)"
if [ "$JS_SIZE" -eq 0 ] || [ "$JS_SIZE" -gt "$JS_BUDGET" ]; then
  echo "check_web: JS and CSS over budget (or none found)" >&2
  exit 1
fi

step "pnpm check"
(cd web && pnpm install --frozen-lockfile >/dev/null && pnpm check)

echo; echo "check_web: all checks passed"

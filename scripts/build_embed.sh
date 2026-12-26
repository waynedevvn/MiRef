#!/usr/bin/env bash
# Build the page another app of ours puts in a same-origin frame (web/embed.html, web/src/embed.ts) into
# dist/embed/<build>/: the web core with embed mode, hashed names, only the panels' languages it is asked for.
#   scripts/build_embed.sh [--no-wasm]      --no-wasm: reuse web/src/wasm from the last build
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# shellcheck source=web_env.sh
source scripts/web_env.sh
if [ "${1:-}" != "--no-wasm" ]; then
  # The standard library is built with the crates and a panic stops at once, without its message and file names
  # (needs the rust-src component; RUSTC_BOOTSTRAP lets the pinned stable compiler do it). About 10% smaller.
  CARGO_PROFILE_RELEASE_OPT_LEVEL=z CARGO_PROFILE_RELEASE_LTO=true CARGO_PROFILE_RELEASE_STRIP=false \
  RUSTC_BOOTSTRAP=1 RUSTFLAGS="-Zunstable-options -Cpanic=immediate-abort -Zlocation-detail=none" CARGO_TARGET_DIR="$ROOT/target/embed-std" \
    wasm-pack build crates/miref-web --target web --release --out-dir "$ROOT/web/src/wasm" -- --features external-locales,embed -Zbuild-std=std,panic_abort
  for f in web/src/wasm/*_bg.wasm; do wasm-opt -Oz --all-features "$f" -o "$f.opt" && mv "$f.opt" "$f"; done
fi
WORK="$ROOT/web/.build-embed"
rm -rf "$WORK"; trap 'rm -rf "$WORK"' EXIT
(cd web && pnpm install --frozen-lockfile >/dev/null && MIREF_EMBED=1 pnpm exec vite build --base ./ --outDir "$WORK" --emptyOutDir)
# the page's own files only: no emoji font (9 MB; the browser's shows), no website callback pages
rm -f "$WORK"/fonts/NotoColorEmoji*
cp LICENSE* "$WORK"/ 2>/dev/null || true
# The core and its loader start downloading with the page, not after its script has run; build.json lists what a page
# may fetch ahead of the first opening.
node - "$WORK" <<'JS'
const fs = require('fs'), path = require('path'), dir = process.argv[2];
const files = fs.readdirSync(path.join(dir, 'assets')), html = path.join(dir, 'embed.html');
const wasm = files.find((f) => /^miref_web_bg-.*\.wasm$/.test(f));
const page = fs.readFileSync(html, 'utf8'), entry = /src="\.\/assets\/([^"]+)"/.exec(page)[1], code = fs.readFileSync(path.join(dir, 'assets', entry), 'utf8');
const loader = files.filter((f) => /^miref_web-.*\.js$/.test(f)).find((f) => code.includes(f));
if (!wasm || !loader) throw new Error('build_embed: the core is not in the build');
fs.writeFileSync(html, page.replace('</title>', `</title>
    <link rel="preload" as="fetch" type="application/wasm" crossorigin href="./assets/${wasm}">
    <link rel="modulepreload" crossorigin href="./assets/${loader}">`));
// Everything the page asks for before its first paint; a file left out costs a slow line a round trip each. One language is
// fetched when the page asks for it (`locales`), the development stand-in and the other catalogs never.
const locale = /^(de|es|fr|ja|ko|pt-BR|vi|zh-CN|zh-TW)-[\w-]+\.js$/, first = files.filter((f) => /\.(js|css|wasm)$/.test(f) && !locale.test(f) && !/^(mock|localeCatalogs|kyomi)[-_]/.test(f));
if (![entry, loader, wasm].every((f) => first.includes(f))) throw new Error('build_embed: ahead.json misses a file');
fs.writeFileSync(path.join(dir, 'ahead.json'), JSON.stringify({ files: first.map((f) => 'assets/' + f),
  locales: Object.fromEntries(files.filter((f) => locale.test(f)).map((f) => [locale.exec(f)[1], 'assets/' + f])) }));
JS
BUILD="$(cd "$WORK" && find . -type f | LC_ALL=C sort | xargs shasum -a 256 | shasum -a 256 | cut -c1-12)"
OUT="$ROOT/dist/embed/$BUILD"
rm -rf "$OUT"; mkdir -p "$(dirname "$OUT")"; cp -R "$WORK" "$OUT"
printf '{"build":"%s","commit":"%s"}\n' "$BUILD" "$(git rev-parse HEAD)" > "$OUT/build.json"
du -sh "$OUT"; echo "embed build $BUILD -> dist/embed/$BUILD"

#!/usr/bin/env bash
# Build the web viewer into dist/web/<build>/ (hashed names, .br/.gz next to each file, manifest.json, size table).
# The wasm step is skipped while crates/miref-web does not exist.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# shellcheck source=web_env.sh
source scripts/web_env.sh

# Official builds may authenticate to n0's paid shared relay map. The value is
# compile-time-only and is deliberately absent unless the release environment supplies it.
if [ -n "${MIREF_N0_API_KEY:-}" ]; then
  export MIREF_N0_API_KEY
fi
# Public OAuth client identifier for the browser application.
# Falls back to $MIREF_SECRETS/google_web_client_id.txt (one line) when the variable is unset.
if [ -z "${MIREF_WEB_OAUTH_CLIENT_ID:-}" ] && [ -n "${MIREF_SECRETS:-}" ] && [ -r "$MIREF_SECRETS/google_web_client_id.txt" ]; then
  MIREF_WEB_OAUTH_CLIENT_ID="$(tr -d '[:space:]' < "$MIREF_SECRETS/google_web_client_id.txt")"
fi
export MIREF_WEB_OAUTH_CLIENT_ID="${MIREF_WEB_OAUTH_CLIENT_ID:-}"

WORK="$ROOT/web/.build"
rm -rf "$WORK"; mkdir -p "$WORK"
trap 'rm -rf "$WORK"' EXIT
# Size gate (plan W6): the build fails when the wasm is over this many brotli bytes (3.2 MB).
WASM_BR_LIMIT="${WASM_BR_LIMIT:-3600000}"  # ~3.43 MiB (was 3.2 MiB per docs/specs/2026-11-24-sdf-text.md; raised 01/12 for fidelity + PureRef paste, 03/12 for PureRef parity v2)
# Size gate (plan E17): all JS and CSS of the build (app, decode and media workers) together, brotli (0.455 MB; raised 26/12 for Kyomi pictures).
JS_BR_LIMIT="${JS_BR_LIMIT:-455000}"

if [ -d crates/miref-web ]; then
  # Size-tuned release for the web: opt-level z, fat LTO, keep symbols for wasm-bindgen.
  CARGO_PROFILE_RELEASE_OPT_LEVEL=z CARGO_PROFILE_RELEASE_LTO=true CARGO_PROFILE_RELEASE_STRIP=false \
    wasm-pack build crates/miref-web --target web --release --out-dir "$ROOT/web/src/wasm" -- --features external-locales
  for f in web/src/wasm/*_bg.wasm; do
    wasm-opt -Os --all-features "$f" -o "$f.opt" && mv "$f.opt" "$f"
  done
  scripts/build_kyomi.sh
else
  echo "build_web: crates/miref-web does not exist yet, skipping the wasm step (the mock app is used)."
fi

(cd web && pnpm install --frozen-lockfile >/dev/null && VITE_NO_MOCK=1 pnpm exec vite build --base ./ --outDir "$WORK/vite" --emptyOutDir)

# Static assets: icons and fonts shared with the desktop shell.
mkdir -p "$WORK/vite/icons" "$WORK/vite/fonts"
cp spikes/gpui-native/assets/icons/* "$WORK/vite/icons/"
cp spikes/gpui-native/assets/fonts/*.ttf "$WORK/vite/fonts/"

# Hash file names (index.html, icons and fonts keep theirs: the panels and the font loader ask for them by name, and
# the build folder is already named by content), compress, write the manifest, gate the wasm size, then the /b/ page.
node - "$WORK/vite" "$ROOT/dist/web" "$ROOT/website/b" "$WASM_BR_LIMIT" "$ROOT/web/src/wasm" "$JS_BR_LIMIT" <<'JS'
const fs = require('fs'), path = require('path'), crypto = require('crypto'), zlib = require('zlib');
const [src, outRoot, pageDir, brLimit, wasmDir, jsLimit] = process.argv.slice(2);
const walk = d => fs.readdirSync(d, { withFileTypes: true }).flatMap(e => e.isDirectory() ? walk(path.join(d, e.name)) : [path.join(d, e.name)]);
const files = walk(src).sort();
const all = crypto.createHash('sha256');
const entries = files.map(f => { const b = fs.readFileSync(f); all.update(path.relative(src, f)).update(b); return { f, b }; });
const build = all.digest('hex').slice(0, 12);
const out = path.join(outRoot, build);
fs.rmSync(out, { recursive: true, force: true });
const manifest = {}, rows = [];
const hashed = new Set(); // vite names are already content-hashed under assets/
for (const { f, b } of entries) {
  const rel = path.relative(src, f);
  let name = rel;
  const keep = ['assets', 'icons', 'fonts'].some(d => rel.startsWith(d + path.sep));
  if (rel !== 'index.html' && !keep) {
    const h = crypto.createHash('sha256').update(b).digest('hex').slice(0, 8);
    const p = path.parse(rel);
    name = path.join(p.dir, `${p.name}.${h}${p.ext}`);
  }
  const dst = path.join(out, name);
  fs.mkdirSync(path.dirname(dst), { recursive: true });
  fs.writeFileSync(dst, b);
  const gz = zlib.gzipSync(b, { level: 9 });
  const br = zlib.brotliCompressSync(b, { params: { [zlib.constants.BROTLI_PARAM_QUALITY]: 11 } });
  fs.writeFileSync(dst + '.gz', gz);
  fs.writeFileSync(dst + '.br', br);
  manifest[rel] = name;
  rows.push([name, b.length, gz.length, br.length]);
}
fs.writeFileSync(path.join(out, 'manifest.json'), JSON.stringify({ build, files: manifest }, null, 2));
// b/index.html names the build: the entry module and its CSS from Vite's index.html, under /web/<build>/.
const viteHtml = fs.readFileSync(path.join(src, 'index.html'), 'utf8');
const entry = (viteHtml.match(/<script[^>]+type="module"[^>]+src="\.\/([^"]+)"/) || [])[1];
const css = (viteHtml.match(/<link[^>]+rel="stylesheet"[^>]+href="\.\/([^"]+)"/) || [])[1] || '';
if (!entry) throw new Error('build_web: no entry script in the Vite index.html');
// Bytes of the core once unpacked: the page shows how much of it is here.
const size = Math.max(0, ...rows.filter(([n]) => n.endsWith('.wasm')).map(([, raw]) => raw));
const page = fs.readFileSync(path.join(pageDir, 'index.html'), 'utf8');
const slot = '<meta name="miref-web" content="" data-build="dev" data-entry="" data-css="" data-size="">';
if (!page.includes(slot)) throw new Error('build_web: website/b/index.html lost its miref-web meta');
const pageOut = path.join(outRoot, 'b');
fs.rmSync(pageOut, { recursive: true, force: true });
fs.mkdirSync(pageOut, { recursive: true });
fs.writeFileSync(path.join(pageOut, 'index.html'),
  page.replace(slot, `<meta name="miref-web" content="/web/${build}/" data-build="${build}" data-entry="${entry}" data-css="${css}" data-size="${size}">`));
fs.copyFileSync(path.join(pageDir, 'boot.js'), path.join(pageOut, 'boot.js'));
const authOut = path.join(outRoot, 'auth');
fs.mkdirSync(authOut, { recursive: true });
for (const name of ['callback.html', 'callback.js']) {
  fs.copyFileSync(path.join(pageDir, '../auth', name), path.join(authOut, name));
}
const now = new Date(); fs.utimesSync(out, now, now); // the build folder stays the newest entry in dist/web
const pad = (s, n) => String(s).padStart(n);
console.log(`\nbuild ${build} -> ${path.relative(process.cwd(), out)}`);
console.log('file'.padEnd(48) + pad('raw', 12) + pad('gzip', 12) + pad('brotli', 12));
let t = [0, 0, 0];
for (const [n, r, g, b] of rows) { console.log(n.padEnd(48) + pad(r, 12) + pad(g, 12) + pad(b, 12)); t[0] += r; t[1] += g; t[2] += b; }
console.log('total'.padEnd(48) + pad(t[0], 12) + pad(t[1], 12) + pad(t[2], 12));
// Gate every wasm: the bundled ones and the wasm-pack output (not bundled until the shell imports it).
const limit = Number(brLimit);
const wasmRows = rows.filter(([n]) => n.endsWith('.wasm')).map(([n, , , b]) => [n, b]);
if (fs.existsSync(wasmDir)) {
  for (const f of fs.readdirSync(wasmDir).filter(f => f.endsWith('.wasm'))) {
    const b = fs.readFileSync(path.join(wasmDir, f));
    const br = zlib.brotliCompressSync(b, { params: { [zlib.constants.BROTLI_PARAM_QUALITY]: 11 } });
    wasmRows.push([path.join('web/src/wasm', f), br.length]);
  }
}
for (const [n, b] of wasmRows) {
  if (b > limit) {
    console.error(`build_web: ${n} is ${b} bytes brotli, over the ${limit} byte limit (WASM_BR_LIMIT)`);
    process.exitCode = 1;
  } else {
    console.log(`size gate: ${n} ${b} <= ${limit} bytes brotli`);
  }
}
const code = rows.filter(([n]) => /\.(m?js|css)$/.test(n));
const codeBr = code.reduce((t, [, , , b]) => t + b, 0);
if (code.length && !code.some(([n]) => /worker/i.test(n) && n.endsWith('.js'))) {
  console.error('build_web: no worker chunk in the build (the media and decode workers must be bundled)');
  process.exitCode = 1;
}
if (codeBr > Number(jsLimit)) {
  console.error(`build_web: JS and CSS are ${codeBr} bytes brotli, over the ${jsLimit} byte limit (JS_BR_LIMIT)`);
  process.exitCode = 1;
} else {
  console.log(`size gate: JS and CSS (${code.length} files) ${codeBr} <= ${jsLimit} bytes brotli`);
}
console.log(`page  ${path.relative(process.cwd(), pageOut)}/index.html names build ${build}`);
JS

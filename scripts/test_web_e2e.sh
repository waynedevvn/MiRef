#!/usr/bin/env bash
# W12 + E19: end-to-end suite of the web viewer and editor (web/tests/e2e: viewer, edit, mesh, keeper and phone-layout
# specs) against a real `miref-host` (view and edit links) and `miref-keeper` through a local `iroh-relay --dev`. Everything runs in the
# foreground.
#
# Two levels:
#   default  the fast suite, the integrator gate: every e2e test once on chromium, plus the tests tagged for a device
#            project on webkit, iPhone 15, iPad (gen 7) and Pixel 7 (touch, layout, text input, Safari specifics; the
#            tags and why are in web/tests/e2e/playwright.config.ts). No measurements (`@perf`).
#   FULL=1   everything: the fast suite, then the e2e `@perf` tests on ONE worker (MIREF_E2E_PERF=1: five-photo drop
#            long tasks), then the harness suites (web/tests/{text,input,media,ui,platform,overlay,canvas}: mocks in a
#            vite dev server), then their `@perf` tests alone (frame-time, main-thread budgets). Use before a release
#            or after a renderer change.
# There is no "every test on every project" mode any more (the old MIREF_E2E_MATRIX=1): device-only tests are
# scheduled by tag and have no in-body skips, so they would fail on the other projects.
#
# What it serves: a vite build of web/ made with a DEBUG wasm that has the `dev-links` feature (localhost links are
# dev links; a release wasm from scripts/build_web.sh rejects them by design, and `dev-links` cannot be built in
# release). So this is NOT `dist/web` from build_web.sh, and the byte numbers in the report are debug-build numbers.
# The wasm is written to web/src/wasm (the same place build_web.sh writes the release one).
#
# Usage: bash scripts/test_web_e2e.sh [playwright args…]
# Env:   FULL=1            everything (see above)
#        RUNS=3            run the suite this many times in a row; stops at the first failing run (default 1)
#        SKIP_WASM=1       reuse web/src/wasm as it is (must already be a debug dev-links build)
#        CARGO_TARGET_DIR  where miref-host, miref-keeper and iroh-relay live (default target/)
#        MIREF_E2E_REPORT_DIR  report folder (default a new $CARGO_TARGET_DIR/web-e2e/<time>-<pid>; the newest 5 are
#                          kept), so two runs on one machine never share one
#        MIREF_E2E_PORT / MIREF_E2E_RELAY_PORT  page port and first relay port (default: free ports picked per run;
#                          one relay per Playwright worker: BASE, BASE+1, …)
#        MIREF_E2E_WORKERS e2e Playwright workers (default: 60 % of the CPU cores, 9 on 14: each test drives a browser,
#                          a host and a relay; more was only flakier on a loaded Mac)
#        MIREF_PW_WORKERS  workers of the FULL harness suites (default: CPU cores - 2)
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
T="${CARGO_TARGET_DIR:-$ROOT/target}"
export CARGO_TARGET_DIR="$T"
if [ -n "${MIREF_E2E_REPORT_DIR:-}" ]; then
  REPORT="$MIREF_E2E_REPORT_DIR"
else
  REPORT="$T/web-e2e/$(date +%Y%m%d-%H%M%S)-$$"
  # Old layout (files straight in web-e2e) and all but the newest few run folders go.
  mkdir -p "$T/web-e2e"
  find "$T/web-e2e" -maxdepth 1 -type f \( -name 'run-*' -o -name 'metrics-*' -o -name 'report.md' \) -delete
  # No earlier run folders: `ls` fails, and with pipefail that ended the script silently (22/11).
  { ls -1dt "$T/web-e2e"/*/ 2>/dev/null || true; } | tail -n +5 | while IFS= read -r d; do rm -rf "$d"; done
fi
RUNS="${RUNS:-1}"
# shellcheck source=web_env.sh
source "$ROOT/scripts/web_env.sh"

WORK="$(mktemp -d)"
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT

say() { printf '\n== %s\n' "$*"; }

# 1. iroh-relay 1.5.0 (the iroh version of the wasm build) with the server feature.
RELAY_BIN="${IROH_RELAY:-$T/tools/bin/iroh-relay}"
if [ ! -x "$RELAY_BIN" ]; then
  say "installing iroh-relay 1.5.0 into $T/tools"
  cargo install iroh-relay --version 1.5.0 --features server --locked --root "$T/tools"
  RELAY_BIN="$T/tools/bin/iroh-relay"
fi

# 2. miref-host and miref-keeper (debug; the keeper for keeper.spec.ts).
say "building miref-host and miref-keeper"
(cd "$ROOT" && cargo build -q -p miref-host -p miref-keeper)

# 3. Debug wasm with dev links.
if [ "${SKIP_WASM:-0}" = 1 ] && [ -f "$ROOT/web/src/wasm/miref_web_bg.wasm" ]; then
  say "reusing web/src/wasm (SKIP_WASM=1)"
else
  say "building the debug wasm (dev-links)"
  (cd "$ROOT" && wasm-pack build crates/miref-web --target web --dev --out-dir "$ROOT/web/src/wasm" -- --features dev-links)
  "$ROOT/scripts/build_kyomi.sh"
fi

# 4. The e2e bundle (app + a test handle, see web/tests/e2e/vite.config.ts) in a temp folder.
cd "$ROOT/web"
[ -d node_modules ] || pnpm install --frozen-lockfile
say "vite build (e2e entry)"
VITE_CONFIG_NATIVE_IGNORE_WARNING=true pnpm exec vite build --config tests/e2e/vite.config.ts --outDir "$WORK/dist" \
  --emptyOutDir --logLevel warn

# 5. Playwright, RUNS times.
rm -rf "$REPORT"
mkdir -p "$REPORT"
export IROH_RELAY="$RELAY_BIN" MIREF_HOST_BIN="$T/debug/miref-host" MIREF_KEEPER_BIN="$T/debug/miref-keeper"
export MIREF_E2E_DIST="$WORK/dist"
export VITE_CONFIG_NATIVE_IGNORE_WARNING=true
unset MIREF_E2E_PERF # the perf pass sets it itself (FULL=1)
# Wall time and counts of a run from its JSON report.
summary() {
  node -e '
    const r = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).stats;
    console.log(`test_web_e2e: ${process.argv[2]}: ${(r.duration / 1000).toFixed(0)} s wall, ${r.expected} passed, ` +
      `${r.unexpected} failed, ${r.flaky} flaky, ${r.skipped} skipped`);' "$1" "$2" || true
}
status=0
for run in $(seq "$RUNS"); do
  say "run $run of $RUNS"
  export MIREF_E2E_OUT="$REPORT/run-$run" MIREF_E2E_JSON="$REPORT/run-$run.json" MIREF_E2E_METRICS="$REPORT/metrics-$run.jsonl"
  if ! pnpm exec playwright test -c tests/e2e/playwright.config.ts "$@"; then
    status=1
    summary "$REPORT/run-$run.json" "e2e run $run" | tee -a "$REPORT/summary.txt"
    echo "test_web_e2e: run $run failed (details: $REPORT/run-$run.json, $REPORT/run-$run/)" >&2
    break
  fi
  summary "$REPORT/run-$run.json" "e2e run $run" | tee -a "$REPORT/summary.txt"
  rm -rf "$REPORT/run-$run" # nothing to keep from a green run
done

# FULL=1 (with no Playwright args): the harness suites (mocks in a vite dev server, no relay or host), each with its
# own free port and output folder, one suite after another (each runs its tests in parallel); then their `@perf` tests one at a time (MIREF_PW_PERF=1), so no other
# test steals their CPU.
harness_suite() { # <suite> <label>
  export MIREF_PW_OUT="$REPORT/$2" MIREF_PW_JSON="$REPORT/$2.json"
  if ! pnpm exec playwright test -c "tests/$1/playwright.config.ts"; then
    status=1
    echo "test_web_e2e: $2 failed (details: $REPORT/$2.json, $REPORT/$2/)" >&2
  fi
  summary "$REPORT/$2.json" "$2" | tee -a "$REPORT/summary.txt"
}
if [ "${FULL:-0}" = 1 ] && [ "$status" = 0 ] && [ $# = 0 ]; then
  say "e2e @perf, one worker"
  if ! MIREF_E2E_PERF=1 MIREF_E2E_OUT="$REPORT/run-perf" MIREF_E2E_JSON="$REPORT/run-perf.json" \
    MIREF_E2E_METRICS="$REPORT/metrics-perf.jsonl" pnpm exec playwright test -c tests/e2e/playwright.config.ts; then
    status=1
    echo "test_web_e2e: e2e @perf failed (details: $REPORT/run-perf.json, $REPORT/run-perf/)" >&2
  fi
  summary "$REPORT/run-perf.json" "e2e @perf" | tee -a "$REPORT/summary.txt"
  for suite in text input media ui platform overlay canvas; do
    say "harness suite: $suite"
    harness_suite "$suite" "harness-$suite"
  done
  for suite in input media overlay canvas; do
    say "harness suite: $suite, @perf alone"
    MIREF_PW_PERF=1 harness_suite "$suite" "perf-$suite"
  done
fi

# 6. Report: first-load bytes and time to first board paint per project (spec section 8), from every run.
node - "$REPORT" <<'EOF' | tee "$REPORT/report.md"
const fs = require('fs');
const dir = process.argv[2];
const rows = fs.readdirSync(dir).filter((f) => /^metrics-\d+\.jsonl$/.test(f))
  .flatMap((f) => fs.readFileSync(`${dir}/${f}`, 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l)));
const mb = (n) => (n / 1048576).toFixed(2);
const out = ['# Web viewer e2e: first load (debug wasm with dev-links, served uncompressed by vite preview)', '',
  '| project | runs | first paint ms (min / max) | wasm+JS+CSS raw MB | brotli q9 MB | fonts before paint |',
  '|---|---|---|---|---|---|'];
const by = new Map();
for (const r of rows) by.set(r.project, [...(by.get(r.project) ?? []), r]);
for (const [p, rs] of by) {
  const ms = rs.map((r) => r.paintMs);
  out.push(`| ${p} | ${rs.length} | ${Math.min(...ms)} / ${Math.max(...ms)} | ${mb(rs[0].rawBytes)} | ${mb(rs[0].brotliBytes)} | ${rs[0].fontsBeforePaint} |`);
}
// Timings from the test annotations (`*-ms`): host move -> viewer, relay restart -> live again, and the editing ones
// (pointer up -> host has the change, relay back -> host has the offline edit, five-photo drop: to host, long tasks).
const notes = new Map();
const walk = (suite) => {
  for (const s of suite.suites ?? []) walk(s);
  for (const spec of suite.specs ?? []) for (const t of spec.tests) for (const r of t.results) for (const a of t.annotations ?? r.annotations ?? []) {
    if (!/-ms$/.test(a.type)) continue;
    const key = `${t.projectName}|${a.type}`;
    notes.set(key, [...(notes.get(key) ?? []), Number(a.description)]);
  }
};
for (const f of fs.readdirSync(dir).filter((f) => /^run-(\d+|perf)\.json$/.test(f))) walk(JSON.parse(fs.readFileSync(`${dir}/${f}`, 'utf8')));
if (notes.size) {
  out.push('', '| project | measure | ms (min / max) |', '|---|---|---|');
  for (const [k, v] of [...notes].sort()) {
    const [p, type] = k.split('|');
    out.push(`| ${p} | ${type.replace(/-ms$/, '')} | ${Math.min(...v)} / ${Math.max(...v)} |`);
  }
}
out.push('', 'Editing budgets (step 2 spec 8): a peer sees a committed change <= 2 s (pointer-up-to-host); main thread',
  'blocked by adding one 12 MP photo <= 20 ms desktop / 60 ms phone (five-photo-drop-longest-task: longest long task while',
  'five 1600x1200 PNGs are dropped at once; Chromium projects only, WebKit has no longtask entries). Debug wasm: the',
  'release build is faster.');
out.push('', 'Budget (spec 8): first load compressed <= 3.5 MB, interactive <= 2 s on desktop. The release wasm is far',
  'smaller than this debug one; measure it with scripts/build_web.sh. Paint time is from navigation start to the',
  "viewer's first board paint on a local relay and host.");
console.log(out.join('\n'));
EOF
exit "$status"

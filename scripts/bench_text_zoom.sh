#!/usr/bin/env bash
# Text zoom bench: scripts/bench_text_zoom.sh [--raster-only] BOARD [SECONDS]
# Runs the release desktop binary per MIREF_TEXT mode, parses MIREF_FRAME lines, prints a table.
# Field mode is checked against the A1 limits unless --raster-only or MIREF_BENCH_CHECK=0. Builds nothing.
set -euo pipefail
modes="raster field"
if [ "${1:-}" = "--raster-only" ]; then modes="raster"; shift; fi
[ "${MIREF_BENCH_CHECK:-1}" = "0" ] && modes="raster"
board=${1:?usage: scripts/bench_text_zoom.sh [--raster-only] BOARD [SECONDS]}
secs=${2:-40}
root=$(cd "$(dirname "$0")/.." && pwd)
bin=${MIREF_BIN:-"$root/spikes/gpui-native/target/release/miref-gpui"}
[ -x "$bin" ] || bin="${CARGO_TARGET_DIR:-}/release/miref-gpui"
[ -x "$bin" ] || { echo "release binary missing (build spikes/gpui-native first; set MIREF_BIN)" >&2; exit 2; }
case "$board" in /*) ;; *) board="$root/$board" ;; esac
[ -f "$board" ] || { echo "board not found: $board" >&2; exit 2; }
exec python3 - "$bin" "$board" "$secs" $modes <<'PY'
import os, re, subprocess, sys, tempfile, shutil, time, threading
bin_, board, secs = sys.argv[1], sys.argv[2], int(sys.argv[3])
modes = sys.argv[4:]
text_only = os.path.basename(board) == "note-styles.pur"
SKIP = 8.0
PHASES = ["c.work", "c.rebuild", "c.text_raster", "c.glyph_gen", "c.glyph_upload", "c.upload"]
FRAME_RE = re.compile(r"^MIREF_FRAME\s+(\S+)\s+n=(\d+)\s+\([^)]*\)\s+p50=\s*(\S+)\s+p95=\s*(\S+)")
def run(mode):
    home = tempfile.mkdtemp(prefix="miref-bench-")
    env = dict(os.environ, MIREF_TEXT=mode, MIREF_HOME=home, MIREF_FRAME_LOG="1",
               MIREF_AUTO_NAV="1", MIREF_AUTO_NAV_SECS=str(secs))
    p = subprocess.Popen([bin_, "--pur", board], env=env, stdout=subprocess.DEVNULL,
                         stderr=subprocess.PIPE, text=True)
    watchdog = threading.Timer(secs + 20, p.kill)
    watchdog.start()
    t0 = time.time(); rows = []
    try:
        for line in p.stderr:
            m = FRAME_RE.match(line)
            if m and time.time() - t0 >= SKIP:
                try: rows.append((m.group(1), int(m.group(2)), float(m.group(3)), float(m.group(4))))
                except ValueError: pass
        p.wait()
    finally:
        watchdog.cancel()
        shutil.rmtree(home, ignore_errors=True)
    r = {}
    for ph in PHASES:
        s = [x for x in rows if x[0] == ph]
        r[ph] = (max([x[2] for x in s], default=None), max([x[3] for x in s], default=None),
                 sum(x[1] for x in s))
    return r
res = {m: run(m) for m in modes}
fmt = lambda v: "-" if v is None else "%.2f" % v
print("%-7s %-15s %9s %9s %8s" % ("mode", "phase", "worst p50", "worst p95", "samples"))
for m, r in res.items():
    for ph in PHASES:
        a, b, n = r[ph]
        print("%-7s %-15s %9s %9s %8d" % (m, ph, fmt(a), fmt(b), n))
fails = []
if "field" in res:
    r = res["field"]
    w = r["c.work"]
    if w[1] is None or w[1] >= 8: fails.append("c.work p95 %s >= 8 ms" % fmt(w[1]))
    if w[0] is None or w[0] >= 4: fails.append("c.work p50 %s >= 4 ms" % fmt(w[0]))
    for ph in ["c.text_raster", "c.glyph_gen", "c.glyph_upload"] + (["c.rebuild", "c.upload"] if text_only else []):
        if r[ph][2] > 0: fails.append("%s has %d samples" % (ph, r[ph][2]))
for f in fails: print("FAIL:", f, file=sys.stderr)
sys.exit(1 if fails else 0)
PY

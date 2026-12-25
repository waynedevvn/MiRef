#!/usr/bin/env bash
set -euo pipefail

out=${1:?usage: scripts/screens.sh OUT_DIR [demo ...]}
shift
mkdir -p "$out"
root=$(cd "$(dirname "$0")/.." && pwd)
demo_dir="$root/docs/design/final"
bin=${MIREF_BIN:-"$root/spikes/gpui-native/target/release/miref-gpui"}
chrome="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
names=(01-home 02-home-empty 03-settings 04-shortcuts 05-about 10-board 11-board-working
  12-focus-mode 13-overlay-mode 14-slideshow 15-selection-image 16-selection-text 17-properties
  18-context-menu 19-main-menu 20-table 21-markup 21-markup-options 21-markup-line 21-markup-shapes 21-comments
  22-markup-draw 22-markup-select-menu 22-markup-draw-menu 22-markup-crop
  22-layers 23-markup-adjust 23-media-player 24-crop-rotate 25-arrange 26-empty-board 27-busy-update 30-versions
  31-share-signed-out 32-share-owner 33-share-guest-waiting 34-access-alerts 35-lan 36-import-media
  37-import-pur 38-toasts 43-share-guest-opening 44-loading-pictures)
if (($#)); then names=("$@"); fi

pid=""
log=$(mktemp /tmp/miref-screen.XXXXXX.log)
stop_app() {
  if [[ -n "${pid:-}" ]]; then
    kill "$pid" 2>/dev/null || true
    for _ in {1..20}; do
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.05
    done
    kill -9 "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    pid=""
  fi
}
cleanup() {
  stop_app
  rm -f "$log"
}
trap cleanup EXIT INT TERM

window_id() {
  local want=$1
  swift -e 'import CoreGraphics; import Foundation
guard let target = Int(CommandLine.arguments.dropFirst().first ?? "") else { exit(0) }
let options: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
let list = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String:Any]] ?? []
for w in list {
  guard (w[kCGWindowOwnerPID as String] as? Int) == target else { continue }
  let layer = w[kCGWindowLayer as String] as? Int ?? -1
  guard layer == 0 || layer == 3 else { continue }
  if let bounds = w[kCGWindowBounds as String] as? [String:Any],
     let bw = bounds["Width"] as? Double, let bh = bounds["Height"] as? Double,
     bw > 0, bh > 0,
     let n = w[kCGWindowNumber as String] as? NSNumber {
    print(n); break
  }
}' "$want"
}

for name in "${names[@]}"; do
  app="$out/app-$name.png"
  demo="$out/demo-$name.png"
  : > "$log"
  MIREF_SCREEN="$name" MIREF_QUIET=1 "$bin" >"$log" 2>&1 & pid=$!
  id=""
  for _ in {1..100}; do
    kill -0 "$pid" 2>/dev/null || { echo "app exited early: $name" >&2; cat "$log" >&2; exit 1; }
    id=$(window_id "$pid" || true)
    [[ -n "$id" ]] && break
    sleep 0.1
  done
  [[ -n "$id" ]] || { stop_app; echo "window not found: $name" >&2; exit 1; }
  ready=0
  for _ in {1..100}; do
    if grep -q '^MIREF_SCREEN_READY$' "$log"; then ready=1; break; fi
    kill -0 "$pid" 2>/dev/null || { echo "app exited before ready: $name" >&2; cat "$log" >&2; exit 1; }
    sleep 0.1
  done
  if (( ! ready )); then
    stop_app
    echo "screen not ready: $name" >&2; exit 1
  fi
  # Images decode in the background after the state is set.
  sleep "${MIREF_SCREEN_SETTLE:-2}"
  screencapture -o -l "$id" "$app"
  sips --resampleWidth 1440 "$app" --out "$app" >/dev/null
  stop_app
  if [[ "${MIREF_SCREEN_NO_DEMO:-0}" != "1" && -f "$demo_dir/$name.html" ]]; then
    echo "MIREF_SCREEN $name READY app=$app demo=$demo"
    "$chrome" --headless=new --disable-gpu --hide-scrollbars --force-device-scale-factor=1 \
      --window-size=1440,900 --screenshot="$demo" "file://$demo_dir/$name.html" >/dev/null
  else
    echo "MIREF_SCREEN $name READY app=$app"
  fi
done
